//! MySQL and MariaDB DDL from a project. Pure: no driver, no database.
//!
//! Order: databases (only with more than one namespace), tables with primary key, unique
//! and check constraints, indexes, foreign keys. Indexes come before foreign keys because a
//! pulled model has the index MySQL created for a foreign key under the constraint's name;
//! created the other way round, the server would create it first and the statement would
//! fail. With one namespace the names are not qualified, so the script runs against any
//! database. Each stage is sorted by (namespace, name).

use std::collections::BTreeMap;

use databee_adapter::{DdlArtifact, Statement};
use databee_model::{
    Diagnostic, Entity, EntityKind, Expr, Field, Id, IndexPart, LogicalType, Project, RefAction,
    Severity, TypeKind,
};
use serde_json::Value;

use crate::defaults::{is_zero_date, quote_literal};
use crate::types::default_type_sql;
use crate::{Flavor, mysql};

pub const TYPE_RULE: &str = "DB-DDL-001";
pub const UNREPRESENTABLE_RULE: &str = "DB-DDL-002";
pub const INDEX_RULE: &str = "DB-DDL-004";
/// A zero-date default needs a `sql_mode` without `NO_ZERO_DATE`.
pub const ZERO_DATE_RULE: &str = "DB-DDL-005";

pub(crate) fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn expr(e: &Expr) -> &str {
    e.canonical.as_deref().unwrap_or(&e.source)
}

fn str_of<'a>(ext: &'a databee_model::Extensions, key: &str) -> Option<&'a str> {
    mysql(ext)?.get(key)?.as_str()
}

fn action(a: RefAction) -> Option<&'static str> {
    match a {
        RefAction::NoAction => None,
        RefAction::Restrict => Some("RESTRICT"),
        RefAction::Cascade => Some("CASCADE"),
        RefAction::SetNull => Some("SET NULL"),
        RefAction::SetDefault => Some("SET DEFAULT"),
    }
}

struct Ctx<'a> {
    flavor: Flavor,
    qualify: bool,
    namespaces: BTreeMap<Id, &'a str>,
    enums: BTreeMap<Id, String>,
    fields: BTreeMap<Id, &'a str>,
    entities: BTreeMap<Id, &'a Entity>,
}

impl<'a> Ctx<'a> {
    fn new(p: &'a Project) -> Self {
        fn collect<'a>(out: &mut BTreeMap<Id, &'a str>, fs: &'a [Field]) {
            for f in fs {
                out.insert(f.id, &f.name);
                collect(out, &f.children);
            }
        }
        let mut fields = BTreeMap::new();
        for e in &p.entities {
            collect(&mut fields, &e.fields);
        }
        let enums = p
            .types
            .iter()
            .filter_map(|t| match &t.kind {
                TypeKind::Enum { values } => {
                    let list: Vec<String> = values.iter().map(|v| quote_literal(v)).collect();
                    Some((t.id, format!("enum({})", list.join(","))))
                }
                TypeKind::Domain { .. } => None,
            })
            .collect();
        Ctx {
            flavor: Flavor::of(p),
            qualify: p.namespaces.len() > 1,
            namespaces: p
                .namespaces
                .iter()
                .map(|n| (n.id, n.name.as_str()))
                .collect(),
            enums,
            fields,
            entities: p.entities.iter().map(|e| (e.id, e)).collect(),
        }
    }

    fn ns(&self, id: Id) -> &'a str {
        self.namespaces[&id]
    }

    fn table(&self, e: &Entity) -> String {
        if self.qualify {
            format!("{}.{}", quote(self.ns(e.namespace)), quote(&e.name))
        } else {
            quote(&e.name)
        }
    }

    fn columns(&self, ids: &[Id]) -> String {
        let names: Vec<String> = ids.iter().map(|i| quote(self.fields[i])).collect();
        names.join(", ")
    }

    fn type_sql(&self, f: &Field) -> Result<String, (&'static str, String)> {
        if let Some(t) = str_of(&f.extensions, "type") {
            return Ok(t.to_owned());
        }
        if let LogicalType::Enum { type_id } = &f.ty {
            return Ok(self.enums[type_id].clone());
        }
        match default_type_sql(&f.ty) {
            Some(t) => Ok(t),
            None => Err(match &f.ty {
                LogicalType::Native => (
                    TYPE_RULE,
                    "native type without a `type` in the mysql extension".to_owned(),
                ),
                _ => (
                    UNREPRESENTABLE_RULE,
                    "not representable in MySQL".to_owned(),
                ),
            }),
        }
    }

    /// The column definition; `table_charset` and `table_collation` are those of the table.
    fn column_sql(
        &self,
        f: &Field,
        table: (Option<&str>, Option<&str>),
        out: &mut Vec<Diagnostic>,
    ) -> String {
        let ty = match self.type_sql(f) {
            Ok(t) => t,
            Err((rule, msg)) => {
                out.push(
                    Diagnostic::error(rule, format!("column {}: {msg}", f.name)).with_target(f.id),
                );
                String::new()
            }
        };
        let mut sql = format!("{} {ty}", quote(&f.name));
        let charset = str_of(&f.extensions, "charset");
        let collation = str_of(&f.extensions, "collation");
        if charset.is_some() && (charset != table.0 || collation != table.1) {
            if let Some(cs) = charset {
                sql.push_str(&format!(" CHARACTER SET {cs}"));
            }
            if let Some(co) = collation {
                sql.push_str(&format!(" COLLATE {co}"));
            }
        }
        let generated = str_of(&f.extensions, "generated");
        if let Some(g) = generated {
            let storage = if str_of(&f.extensions, "storage") == Some("stored") {
                "STORED"
            } else {
                "VIRTUAL"
            };
            sql.push_str(&format!(" GENERATED ALWAYS AS ({g}) {storage}"));
        }
        if !f.nullable {
            sql.push_str(" NOT NULL");
        } else if matches!(f.ty, LogicalType::Timestamp { tz: true }) && generated.is_none() {
            sql.push_str(" NULL");
        }
        if generated.is_none() {
            if let Some(d) = &f.default {
                let text = expr(d);
                if is_zero_date(text) {
                    out.push(
                        Diagnostic::new(
                            ZERO_DATE_RULE,
                            Severity::Warning,
                            format!(
                                "column {}: the default {text} needs a sql_mode without NO_ZERO_DATE",
                                f.name
                            ),
                        )
                        .with_target(f.id),
                    );
                }
                sql.push_str(&format!(" DEFAULT {text}"));
            }
            if mysql(&f.extensions)
                .and_then(|d| d.get("auto_increment"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                sql.push_str(" AUTO_INCREMENT");
            }
            if let Some(u) = str_of(&f.extensions, "on_update") {
                sql.push_str(&format!(" ON UPDATE {u}"));
            }
        }
        if let Some(c) = &f.comment {
            sql.push_str(&format!(" COMMENT {}", quote_literal(c)));
        }
        sql
    }

    fn key_options(ext: &databee_model::Extensions) -> String {
        let mut sql = String::new();
        if str_of(ext, "method") == Some("HASH") {
            sql.push_str(" USING HASH");
        }
        if let Some(c) = str_of(ext, "comment") {
            sql.push_str(&format!(" COMMENT {}", quote_literal(c)));
        }
        if mysql(ext)
            .and_then(|d| d.get("visible"))
            .and_then(Value::as_bool)
            == Some(false)
        {
            sql.push_str(" INVISIBLE");
        }
        sql
    }

    fn table_sql(&self, e: &Entity, out: &mut Vec<Diagnostic>) -> String {
        let charset = str_of(&e.extensions, "charset");
        let collation = str_of(&e.extensions, "collation");
        let mut lines: Vec<String> = e
            .fields
            .iter()
            .map(|f| self.column_sql(f, (charset, collation), out))
            .collect();
        if let Some(pk) = &e.primary_key {
            lines.push(format!("PRIMARY KEY ({})", self.columns(&pk.fields)));
        }
        let mut uniques: Vec<_> = e.unique_keys.iter().collect();
        uniques.sort_by(|a, b| a.name.cmp(&b.name));
        for k in uniques {
            let name = k.name.as_deref().map(quote).unwrap_or_default();
            lines.push(format!(
                "UNIQUE KEY {name} ({}){}",
                self.columns(&k.fields),
                Self::key_options(&k.extensions)
            ));
        }
        let mut checks: Vec<_> = e.checks.iter().collect();
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        for c in checks {
            let enforced = mysql(&c.extensions)
                .and_then(|d| d.get("enforced"))
                .and_then(Value::as_bool)
                == Some(false);
            lines.push(format!(
                "CONSTRAINT {} CHECK ({}){}",
                quote(&c.name),
                expr(&c.expr),
                if enforced { " NOT ENFORCED" } else { "" }
            ));
        }
        let mut sql = format!(
            "CREATE TABLE {} (\n    {}\n)",
            self.table(e),
            lines.join(",\n    ")
        );
        if let Some(engine) = str_of(&e.extensions, "engine") {
            sql.push_str(&format!(" ENGINE={engine}"));
        }
        if let Some(cs) = charset {
            sql.push_str(&format!(" DEFAULT CHARSET={cs}"));
        }
        if let Some(co) = collation {
            sql.push_str(&format!(" COLLATE={co}"));
        }
        if let Some(r) = str_of(&e.extensions, "row_format") {
            sql.push_str(&format!(" ROW_FORMAT={r}"));
        }
        if let Some(c) = &e.comment {
            sql.push_str(&format!(" COMMENT={}", quote_literal(c)));
        }
        sql
    }

    fn index_sql(&self, e: &Entity, i: &databee_model::Index) -> Result<String, Box<Diagnostic>> {
        if i.parts.is_empty() {
            return Err(Box::new(
                Diagnostic::error(INDEX_RULE, format!("index {} has no parts", i.name))
                    .with_target(i.id),
            ));
        }
        if i.predicate.is_some() {
            return Err(Box::new(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!(
                        "index {}: partial indexes are not supported by MySQL",
                        i.name
                    ),
                )
                .with_target(i.id),
            ));
        }
        let options: Vec<Value> = mysql(&i.extensions)
            .and_then(|d| d.get("parts"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut parts = Vec::new();
        for (n, p) in i.parts.iter().enumerate() {
            let opt = options.get(n);
            let mut text = match p {
                IndexPart::Field(id) => quote(self.fields[id]),
                IndexPart::Expr(x) => {
                    if self.flavor == Flavor::Mariadb {
                        return Err(Box::new(
                            Diagnostic::error(
                                UNREPRESENTABLE_RULE,
                                format!("index {}: MariaDB has no expression indexes", i.name),
                            )
                            .with_target(i.id),
                        ));
                    }
                    format!("({})", expr(x))
                }
            };
            if let Some(len) = opt.and_then(|o| o.get("prefix")).and_then(Value::as_u64) {
                text.push_str(&format!("({len})"));
            }
            if opt.and_then(|o| o.get("desc")).and_then(Value::as_bool) == Some(true) {
                text.push_str(" DESC");
            }
            parts.push(text);
        }
        let method = str_of(&i.extensions, "method");
        let kind = match method {
            Some("FULLTEXT") => "FULLTEXT ",
            Some("SPATIAL") => "SPATIAL ",
            _ if i.unique => "UNIQUE ",
            _ => "",
        };
        let using = match method {
            Some(m @ ("BTREE" | "HASH")) => format!(" USING {m}"),
            _ => String::new(),
        };
        let mut sql = format!(
            "CREATE {kind}INDEX {}{using} ON {} ({})",
            quote(&i.name),
            self.table(e),
            parts.join(", ")
        );
        if let Some(c) = str_of(&i.extensions, "comment") {
            sql.push_str(&format!(" COMMENT {}", quote_literal(c)));
        }
        if mysql(&i.extensions)
            .and_then(|d| d.get("visible"))
            .and_then(Value::as_bool)
            == Some(false)
        {
            sql.push_str(" INVISIBLE");
        }
        Ok(sql)
    }

    fn fk_sql(&self, e: &Entity, fk: &databee_model::ForeignKey) -> String {
        let target = self.entities[&fk.target_entity];
        let mut sql = format!(
            "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
            self.table(e),
            quote(&fk.name),
            self.columns(&fk.fields),
            self.table(target),
            self.columns(&fk.target_fields)
        );
        if let Some(a) = action(fk.on_delete) {
            sql.push_str(&format!(" ON DELETE {a}"));
        }
        if let Some(a) = action(fk.on_update) {
            sql.push_str(&format!(" ON UPDATE {a}"));
        }
        sql
    }
}

/// Emits the DDL script for `project`. Errors (types that cannot be expressed, indexes
/// without parts) fail the whole emission; warnings travel with the artifact.
pub fn emit_ddl(project: &Project) -> Result<DdlArtifact, Vec<Diagnostic>> {
    let ctx = Ctx::new(project);
    let mut diagnostics = Vec::new();
    let mut statements = Vec::new();
    let mut push = |sql: String, object: Id| {
        statements.push(Statement {
            sql,
            object: Some(object),
        });
    };

    if ctx.qualify {
        let mut namespaces: Vec<_> = project.namespaces.iter().collect();
        namespaces.sort_by(|a, b| a.name.cmp(&b.name));
        for ns in namespaces {
            let mut sql = format!("CREATE DATABASE IF NOT EXISTS {}", quote(&ns.name));
            if let Some(cs) = str_of(&ns.extensions, "charset") {
                sql.push_str(&format!(" DEFAULT CHARACTER SET {cs}"));
            }
            if let Some(co) = str_of(&ns.extensions, "collation") {
                sql.push_str(&format!(" COLLATE {co}"));
            }
            push(sql, ns.id);
        }
    }

    for t in &project.types {
        if let TypeKind::Domain { .. } = &t.kind {
            diagnostics.push(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!("domain {} is not representable in MySQL", t.name),
                )
                .with_target(t.id),
            );
        }
    }

    let mut entities: Vec<_> = project.entities.iter().collect();
    entities.sort_by_key(|e| (ctx.ns(e.namespace), e.name.as_str()));
    let tables: Vec<&Entity> = entities
        .iter()
        .copied()
        .filter(|e| {
            if e.kind == EntityKind::Table {
                true
            } else {
                diagnostics.push(
                    Diagnostic::error(
                        UNREPRESENTABLE_RULE,
                        format!("collection {} is not representable in MySQL", e.name),
                    )
                    .with_target(e.id),
                );
                false
            }
        })
        .collect();
    for e in &tables {
        push(ctx.table_sql(e, &mut diagnostics), e.id);
    }
    for e in &tables {
        let mut indexes: Vec<_> = e.indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            match ctx.index_sql(e, i) {
                Ok(sql) => push(sql, i.id),
                Err(d) => diagnostics.push(*d),
            }
        }
    }
    for e in &tables {
        let mut fks: Vec<_> = e.foreign_keys.iter().filter(|k| !k.is_inferred()).collect();
        fks.sort_by(|a, b| a.name.cmp(&b.name));
        for fk in fks {
            push(ctx.fk_sql(e, fk), fk.id);
        }
    }

    if diagnostics.iter().any(Diagnostic::is_error) {
        return Err(diagnostics);
    }
    Ok(DdlArtifact {
        statements,
        diagnostics,
    })
}
