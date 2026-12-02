//! SQL Server DDL (T-SQL) from a project. Pure: no driver, no database.
//!
//! Order: schemas (not `dbo`), tables with primary key, unique, check and default
//! constraints, indexes, foreign keys, descriptions (`MS_Description`). Every statement is
//! complete in itself, without `GO`, so a driver can run them one by one; a schema is created
//! through `EXEC(N'CREATE SCHEMA …')` because `CREATE SCHEMA` must be alone in its batch,
//! which makes the same script run as one batch as well. Names are always qualified with
//! the schema. Each stage is sorted by (schema, name).

use std::collections::BTreeMap;

use databee_adapter::{DdlArtifact, Statement};
use databee_model::{
    Diagnostic, Entity, EntityKind, Field, Id, IndexPart, LogicalType, Project, RefAction,
    Severity, TypeKind,
};
use serde_json::Value;

use crate::expr::default_sql;
use crate::mssql;
use crate::types::default_type_sql;

pub const TYPE_RULE: &str = "DB-DDL-001";
pub const UNREPRESENTABLE_RULE: &str = "DB-DDL-002";
pub const INDEX_RULE: &str = "DB-DDL-004";
/// `RESTRICT` does not exist in SQL Server; the constraint is created as `NO ACTION`.
pub const RESTRICT_RULE: &str = "DB-DDL-015";

pub(crate) fn quote(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// A Unicode string literal.
pub(crate) fn literal(text: &str) -> String {
    format!("N'{}'", text.replace('\'', "''"))
}

fn expr(e: &databee_model::Expr) -> &str {
    e.canonical.as_deref().unwrap_or(&e.source)
}

fn str_of<'a>(ext: &'a databee_model::Extensions, key: &str) -> Option<&'a str> {
    mssql(ext)?.get(key)?.as_str()
}

fn flag(ext: &databee_model::Extensions, key: &str) -> Option<bool> {
    mssql(ext)?.get(key)?.as_bool()
}

fn action(a: RefAction) -> Option<&'static str> {
    match a {
        RefAction::NoAction | RefAction::Restrict => None,
        RefAction::Cascade => Some("CASCADE"),
        RefAction::SetNull => Some("SET NULL"),
        RefAction::SetDefault => Some("SET DEFAULT"),
    }
}

fn clustered(c: bool) -> &'static str {
    if c { "CLUSTERED" } else { "NONCLUSTERED" }
}

struct Ctx<'a> {
    namespaces: BTreeMap<Id, &'a str>,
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
        Ctx {
            namespaces: p
                .namespaces
                .iter()
                .map(|n| (n.id, n.name.as_str()))
                .collect(),
            fields,
            entities: p.entities.iter().map(|e| (e.id, e)).collect(),
        }
    }

    fn ns(&self, id: Id) -> &'a str {
        self.namespaces[&id]
    }

    fn table(&self, e: &Entity) -> String {
        format!("{}.{}", quote(self.ns(e.namespace)), quote(&e.name))
    }

    fn columns(&self, ids: &[Id]) -> String {
        let names: Vec<String> = ids.iter().map(|i| quote(self.fields[i])).collect();
        names.join(", ")
    }

    fn type_sql(&self, f: &Field) -> Result<String, (&'static str, String)> {
        if let Some(t) = str_of(&f.extensions, "type") {
            return Ok(t.to_owned());
        }
        match default_type_sql(&f.ty) {
            Some(t) => Ok(t),
            None => Err(match &f.ty {
                LogicalType::Native => (
                    TYPE_RULE,
                    "native type without a `type` in the mssql extension".to_owned(),
                ),
                _ => (
                    UNREPRESENTABLE_RULE,
                    "not representable in SQL Server".to_owned(),
                ),
            }),
        }
    }

    fn column_sql(&self, f: &Field, out: &mut Vec<Diagnostic>) -> String {
        if let Some(g) = str_of(&f.extensions, "generated") {
            let mut sql = format!("{} AS ({g})", quote(&f.name));
            let persisted = str_of(&f.extensions, "storage") == Some("stored");
            if persisted {
                sql.push_str(" PERSISTED");
                if !f.nullable {
                    sql.push_str(" NOT NULL");
                }
            }
            return sql;
        }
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
        if let Some(c) = str_of(&f.extensions, "collation") {
            sql.push_str(&format!(" COLLATE {c}"));
        }
        if let Some(id) = mssql(&f.extensions).and_then(|d| d.get("identity")) {
            let seed = id.get("seed").and_then(Value::as_i64).unwrap_or(1);
            let step = id.get("increment").and_then(Value::as_i64).unwrap_or(1);
            sql.push_str(&format!(" IDENTITY({seed},{step})"));
        }
        sql.push_str(if f.nullable { " NULL" } else { " NOT NULL" });
        if let Some(d) = &f.default {
            if let Some(name) = str_of(&f.extensions, "default_name") {
                sql.push_str(&format!(" CONSTRAINT {}", quote(name)));
            }
            sql.push_str(&format!(" DEFAULT {}", default_sql(expr(d))));
        }
        sql
    }

    fn table_sql(&self, e: &Entity, out: &mut Vec<Diagnostic>) -> String {
        let mut lines: Vec<String> = e.fields.iter().map(|f| self.column_sql(f, out)).collect();
        if let Some(pk) = &e.primary_key {
            let name = pk
                .name
                .as_deref()
                .map(|n| format!("CONSTRAINT {} ", quote(n)))
                .unwrap_or_default();
            lines.push(format!(
                "{name}PRIMARY KEY {} ({})",
                clustered(flag(&pk.extensions, "clustered").unwrap_or(true)),
                self.columns(&pk.fields)
            ));
        }
        let mut uniques: Vec<_> = e.unique_keys.iter().collect();
        uniques.sort_by(|a, b| a.name.cmp(&b.name));
        for k in uniques {
            let name = k
                .name
                .as_deref()
                .map(|n| format!("CONSTRAINT {} ", quote(n)))
                .unwrap_or_default();
            lines.push(format!(
                "{name}UNIQUE {} ({})",
                clustered(flag(&k.extensions, "clustered").unwrap_or(false)),
                self.columns(&k.fields)
            ));
        }
        let mut checks: Vec<_> = e.checks.iter().collect();
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        for c in checks {
            lines.push(format!(
                "CONSTRAINT {} CHECK ({})",
                quote(&c.name),
                expr(&c.expr)
            ));
        }
        format!(
            "CREATE TABLE {} (\n    {}\n)",
            self.table(e),
            lines.join(",\n    ")
        )
    }

    fn index_sql(&self, e: &Entity, i: &databee_model::Index) -> Result<String, Box<Diagnostic>> {
        if i.parts.is_empty() {
            return Err(Box::new(
                Diagnostic::error(INDEX_RULE, format!("index {} has no parts", i.name))
                    .with_target(i.id),
            ));
        }
        let options: Vec<Value> = mssql(&i.extensions)
            .and_then(|d| d.get("parts"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut parts = Vec::new();
        for (n, p) in i.parts.iter().enumerate() {
            let mut text = match p {
                IndexPart::Field(id) => quote(self.fields[id]),
                IndexPart::Expr(_) => {
                    return Err(Box::new(
                        Diagnostic::error(
                            UNREPRESENTABLE_RULE,
                            format!(
                                "index {}: SQL Server has no expression indexes; index a computed column",
                                i.name
                            ),
                        )
                        .with_target(i.id),
                    ));
                }
            };
            if options
                .get(n)
                .and_then(|o| o.get("desc"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                text.push_str(" DESC");
            }
            parts.push(text);
        }
        let mut sql = format!(
            "CREATE {}{} INDEX {} ON {} ({})",
            if i.unique { "UNIQUE " } else { "" },
            clustered(flag(&i.extensions, "clustered").unwrap_or(false)),
            quote(&i.name),
            self.table(e),
            parts.join(", ")
        );
        let include: Vec<String> = mssql(&i.extensions)
            .and_then(|d| d.get("include"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(quote).collect())
            .unwrap_or_default();
        if !include.is_empty() {
            sql.push_str(&format!(" INCLUDE ({})", include.join(", ")));
        }
        if let Some(p) = &i.predicate {
            sql.push_str(&format!(" WHERE {}", expr(p)));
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

/// `EXEC sp_addextendedproperty` for the description of a schema, table or column.
fn description(text: &str, schema: &str, table: Option<&str>, column: Option<&str>) -> String {
    let mut sql = format!(
        "EXEC sp_addextendedproperty @name = N'MS_Description', @value = {}, \
         @level0type = N'SCHEMA', @level0name = {}",
        literal(text),
        literal(schema)
    );
    if let Some(t) = table {
        sql.push_str(&format!(
            ", @level1type = N'TABLE', @level1name = {}",
            literal(t)
        ));
        if let Some(c) = column {
            sql.push_str(&format!(
                ", @level2type = N'COLUMN', @level2name = {}",
                literal(c)
            ));
        }
    }
    sql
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

    let mut namespaces: Vec<_> = project.namespaces.iter().collect();
    namespaces.sort_by(|a, b| a.name.cmp(&b.name));
    for ns in &namespaces {
        if !ns.name.eq_ignore_ascii_case("dbo") {
            push(
                format!(
                    "EXEC(N'CREATE SCHEMA {}')",
                    quote(&ns.name).replace('\'', "''")
                ),
                ns.id,
            );
        }
    }

    for t in &project.types {
        let what = match &t.kind {
            TypeKind::Domain { .. } => "domain",
            TypeKind::Enum { .. } => "enum type",
        };
        diagnostics.push(
            Diagnostic::error(
                UNREPRESENTABLE_RULE,
                format!("{what} {} is not representable in SQL Server", t.name),
            )
            .with_target(t.id),
        );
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
                        format!("collection {} is not representable in SQL Server", e.name),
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
            if fk.on_delete == RefAction::Restrict || fk.on_update == RefAction::Restrict {
                diagnostics.push(
                    Diagnostic::new(
                        RESTRICT_RULE,
                        Severity::Warning,
                        format!(
                            "foreign key {}: RESTRICT does not exist in SQL Server; created as NO ACTION",
                            fk.name
                        ),
                    )
                    .with_target(fk.id),
                );
            }
            push(ctx.fk_sql(e, fk), fk.id);
        }
    }
    for ns in &namespaces {
        if let Some(c) = &ns.comment {
            push(description(c, &ns.name, None, None), ns.id);
        }
    }
    for e in &tables {
        let schema = ctx.ns(e.namespace);
        if let Some(c) = &e.comment {
            push(description(c, schema, Some(&e.name), None), e.id);
        }
        for f in &e.fields {
            if let Some(c) = &f.comment {
                push(description(c, schema, Some(&e.name), Some(&f.name)), f.id);
            }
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
