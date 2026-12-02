//! SQLite DDL from a project. Pure: no driver, no database.
//!
//! Order: tables (primary key, unique, check and foreign key constraints inside the
//! statement, because SQLite cannot add them later), then indexes, each sorted by name.
//! SQLite has one namespace, so names are not qualified and the namespace is not created.

use std::collections::BTreeMap;

use databee_adapter::{DdlArtifact, Statement};
use databee_model::{
    Diagnostic, Entity, EntityKind, Expr, Field, Id, IndexPart, LogicalType, Project, RefAction,
    Severity, TypeKind,
};
use serde_json::Value;

use crate::sqlite;
use crate::types::default_type_sql;

pub const TYPE_RULE: &str = "DB-DDL-001";
pub const UNREPRESENTABLE_RULE: &str = "DB-DDL-002";
pub const INDEX_RULE: &str = "DB-DDL-004";
/// Something the model has, SQLite cannot store (comments); it is left out.
pub const DROPPED_RULE: &str = "DB-DDL-008";
/// An enum becomes plain `TEXT`; the values are not checked.
pub const ENUM_RULE: &str = "DB-DDL-009";

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn expr(e: &Expr) -> &str {
    e.canonical.as_deref().unwrap_or(&e.source)
}

fn str_of<'a>(ext: &'a databee_model::Extensions, key: &str) -> Option<&'a str> {
    sqlite(ext)?.get(key)?.as_str()
}

fn flag(ext: &databee_model::Extensions, key: &str) -> bool {
    sqlite(ext)
        .and_then(|d| d.get(key))
        .and_then(Value::as_bool)
        == Some(true)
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
    fields: BTreeMap<Id, &'a str>,
    entities: BTreeMap<Id, &'a Entity>,
    enums: std::collections::BTreeSet<Id>,
}

impl Ctx<'_> {
    fn columns(&self, ids: &[Id]) -> String {
        let names: Vec<String> = ids.iter().map(|i| quote(self.fields[i])).collect();
        names.join(", ")
    }

    fn column_sql(&self, e: &Entity, f: &Field, out: &mut Vec<Diagnostic>) -> String {
        let strict = flag(&e.extensions, "strict");
        let mut sql = quote(&f.name);
        let declared = match str_of(&f.extensions, "type") {
            Some(t) => Some(t.to_owned()),
            None => default_type_sql(&f.ty, strict),
        };
        match declared {
            Some(t) if t.is_empty() => {}
            Some(t) => sql.push_str(&format!(" {t}")),
            None => out.push(
                Diagnostic::error(
                    if matches!(f.ty, LogicalType::Native) {
                        TYPE_RULE
                    } else {
                        UNREPRESENTABLE_RULE
                    },
                    format!("column {}.{}: not representable in SQLite", e.name, f.name),
                )
                .with_target(f.id),
            ),
        }
        if let LogicalType::Enum { type_id } = &f.ty
            && self.enums.contains(type_id)
        {
            out.push(
                Diagnostic::new(
                    ENUM_RULE,
                    Severity::Warning,
                    format!(
                        "column {}.{}: the enum becomes TEXT, its values are not checked",
                        e.name, f.name
                    ),
                )
                .with_target(f.id),
            );
        }
        if let Some(c) = str_of(&f.extensions, "collation") {
            sql.push_str(&format!(" COLLATE {c}"));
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
        }
        if generated.is_none()
            && let Some(d) = &f.default
        {
            sql.push_str(&format!(" DEFAULT {}", expr(d)));
        }
        if flag(&f.extensions, "autoincrement") {
            sql.push_str(" PRIMARY KEY AUTOINCREMENT");
        }
        sql
    }

    fn table_sql(&self, e: &Entity, out: &mut Vec<Diagnostic>) -> String {
        let mut lines: Vec<String> = e
            .fields
            .iter()
            .map(|f| self.column_sql(e, f, out))
            .collect();
        let inline_pk = e
            .fields
            .iter()
            .any(|f| flag(&f.extensions, "autoincrement"));
        if let (Some(pk), false) = (&e.primary_key, inline_pk) {
            lines.push(format!("PRIMARY KEY ({})", self.columns(&pk.fields)));
        }
        let constraint = |name: &Option<String>, generated: bool| match name {
            Some(n) if !generated => format!("CONSTRAINT {} ", quote(n)),
            _ => String::new(),
        };
        let mut uniques: Vec<_> = e.unique_keys.iter().collect();
        uniques.sort_by(|a, b| a.name.cmp(&b.name));
        for k in uniques {
            lines.push(format!(
                "{}UNIQUE ({})",
                constraint(&k.name, k.name_generated),
                self.columns(&k.fields)
            ));
        }
        let mut checks: Vec<_> = e.checks.iter().collect();
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        for c in checks {
            let named = constraint(&Some(c.name.clone()), c.name_generated);
            lines.push(format!("{named}CHECK ({})", expr(&c.expr)));
        }
        let mut fks: Vec<_> = e.foreign_keys.iter().filter(|k| !k.is_inferred()).collect();
        fks.sort_by(|a, b| a.name.cmp(&b.name));
        for fk in fks {
            let target = self.entities[&fk.target_entity];
            let mut line = format!(
                "{}FOREIGN KEY ({}) REFERENCES {} ({})",
                constraint(&Some(fk.name.clone()), fk.name_generated),
                self.columns(&fk.fields),
                quote(&target.name),
                self.columns(&fk.target_fields)
            );
            if let Some(a) = action(fk.on_delete) {
                line.push_str(&format!(" ON DELETE {a}"));
            }
            if let Some(a) = action(fk.on_update) {
                line.push_str(&format!(" ON UPDATE {a}"));
            }
            lines.push(line);
        }
        let mut sql = format!(
            "CREATE TABLE {} (\n    {}\n)",
            quote(&e.name),
            lines.join(",\n    ")
        );
        let mut options = Vec::new();
        if flag(&e.extensions, "without_rowid") {
            options.push("WITHOUT ROWID");
        }
        if flag(&e.extensions, "strict") {
            options.push("STRICT");
        }
        if !options.is_empty() {
            sql.push(' ');
            sql.push_str(&options.join(", "));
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
        let options: Vec<Value> = sqlite(&i.extensions)
            .and_then(|d| d.get("parts"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let parts: Vec<String> = i
            .parts
            .iter()
            .enumerate()
            .map(|(n, p)| {
                let mut text = match p {
                    IndexPart::Field(id) => quote(self.fields[id]),
                    IndexPart::Expr(x) => format!("({})", expr(x)),
                };
                let opt = options.get(n);
                if let Some(c) = opt.and_then(|o| o.get("collation")).and_then(Value::as_str) {
                    text.push_str(&format!(" COLLATE {c}"));
                }
                if opt.and_then(|o| o.get("desc")).and_then(Value::as_bool) == Some(true) {
                    text.push_str(" DESC");
                }
                text
            })
            .collect();
        let mut sql = format!(
            "CREATE {}INDEX {} ON {} ({})",
            if i.unique { "UNIQUE " } else { "" },
            quote(&i.name),
            quote(&e.name),
            parts.join(", ")
        );
        if let Some(p) = &i.predicate {
            sql.push_str(&format!(" WHERE {}", expr(p)));
        }
        Ok(sql)
    }
}

/// Emits the DDL script for `project`. Errors (types that cannot be expressed, indexes
/// without parts, more than one namespace) fail the whole emission; warnings travel with it.
pub fn emit_ddl(project: &Project) -> Result<DdlArtifact, Vec<Diagnostic>> {
    fn collect<'a>(out: &mut BTreeMap<Id, &'a str>, fs: &'a [Field]) {
        for f in fs {
            out.insert(f.id, &f.name);
            collect(out, &f.children);
        }
    }
    let mut fields = BTreeMap::new();
    for e in &project.entities {
        collect(&mut fields, &e.fields);
    }
    let ctx = Ctx {
        fields,
        entities: project.entities.iter().map(|e| (e.id, e)).collect(),
        enums: project
            .types
            .iter()
            .filter(|t| matches!(t.kind, TypeKind::Enum { .. }))
            .map(|t| t.id)
            .collect(),
    };
    let mut diagnostics = Vec::new();
    let mut statements = Vec::new();
    if project.namespaces.len() > 1 {
        diagnostics.push(Diagnostic::error(
            UNREPRESENTABLE_RULE,
            format!(
                "SQLite has one namespace, the project has {}",
                project.namespaces.len()
            ),
        ));
    }
    for t in &project.types {
        if let TypeKind::Domain { .. } = &t.kind {
            diagnostics.push(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!("domain {} is not representable in SQLite", t.name),
                )
                .with_target(t.id),
            );
        }
    }
    let mut entities: Vec<&Entity> = project.entities.iter().collect();
    entities.sort_by(|a, b| a.name.cmp(&b.name));
    let mut tables = Vec::new();
    for e in entities {
        if e.kind != EntityKind::Table {
            diagnostics.push(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!("collection {} is not representable in SQLite", e.name),
                )
                .with_target(e.id),
            );
            continue;
        }
        if e.comment.is_some() || e.fields.iter().any(|f| f.comment.is_some()) {
            diagnostics.push(
                Diagnostic::new(
                    DROPPED_RULE,
                    Severity::Info,
                    format!(
                        "table {}: SQLite has no comments, they are not emitted",
                        e.name
                    ),
                )
                .with_target(e.id),
            );
        }
        tables.push(e);
    }
    for e in &tables {
        statements.push(Statement {
            sql: ctx.table_sql(e, &mut diagnostics),
            object: Some(e.id),
        });
    }
    for e in &tables {
        let mut indexes: Vec<_> = e.indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            match ctx.index_sql(e, i) {
                Ok(sql) => statements.push(Statement {
                    sql,
                    object: Some(i.id),
                }),
                Err(d) => diagnostics.push(*d),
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
