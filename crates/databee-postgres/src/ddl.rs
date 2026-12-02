//! PostgreSQL DDL from a project. Pure: no driver, no database.
//!
//! Order: schemas, enum types, sequences owned by a column, tables (with primary
//! key, unique and check constraints, each followed by `ALTER SEQUENCE … OWNED BY`
//! for its owned sequences), foreign keys, indexes, comments. Each stage is sorted by
//! (namespace name, object name), so the script is deterministic. The project
//! must be valid (all IDs resolve); run the validator first.

use std::collections::BTreeMap;

use databee_model::{
    Diagnostic, Entity, EntityKind, Expr, Extensions, Field, Id, IndexPart, LogicalType, Project,
    RefAction, Severity, TypeKind,
};
use serde_json::Value;

use crate::sequence;

pub const TYPE_RULE: &str = "DB-DDL-001";
pub const UNREPRESENTABLE_RULE: &str = "DB-DDL-002";
pub const EXTENSION_RULE: &str = "DB-DDL-003";
pub const INDEX_RULE: &str = "DB-DDL-004";

pub use databee_adapter::{DdlArtifact, Statement};

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub(crate) fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub(crate) fn expr(e: &Expr) -> &str {
    e.canonical.as_deref().unwrap_or(&e.source)
}

pub(crate) fn pg(ext: &Extensions) -> Option<&Value> {
    ext.0.get("postgres").map(|e| &e.data)
}

fn pg_str<'a>(ext: &'a Extensions, key: &str) -> Option<&'a str> {
    pg(ext)?.get(key)?.as_str()
}

pub(crate) fn deferrable(ext: &Extensions) -> &'static str {
    let Some(data) = pg(ext) else { return "" };
    if data.get("deferrable").and_then(Value::as_bool) != Some(true) {
        return "";
    }
    if data.get("initially_deferred").and_then(Value::as_bool) == Some(true) {
        " DEFERRABLE INITIALLY DEFERRED"
    } else {
        " DEFERRABLE INITIALLY IMMEDIATE"
    }
}

pub(crate) fn action(a: RefAction) -> Option<&'static str> {
    match a {
        RefAction::NoAction => None,
        RefAction::Restrict => Some("RESTRICT"),
        RefAction::Cascade => Some("CASCADE"),
        RefAction::SetNull => Some("SET NULL"),
        RefAction::SetDefault => Some("SET DEFAULT"),
    }
}

/// Types PostgreSQL ships with; anything else (as printed by `format_type`)
/// may come from an extension.
fn is_builtin(formatted: &str) -> bool {
    let mut t = formatted;
    while let Some(inner) = t.strip_suffix("[]") {
        t = inner;
    }
    let base = t.split('(').next().unwrap_or(t).trim();
    if base.starts_with("interval") {
        return true;
    }
    const BUILTIN: &[&str] = &[
        "numeric",
        "name",
        "money",
        "inet",
        "cidr",
        "macaddr",
        "macaddr8",
        "bit",
        "bit varying",
        "tsvector",
        "tsquery",
        "point",
        "line",
        "lseg",
        "box",
        "path",
        "polygon",
        "circle",
        "xml",
        "oid",
        "pg_lsn",
        "pg_snapshot",
        "txid_snapshot",
        "int2vector",
        "oidvector",
        "regclass",
        "regtype",
        "regproc",
        "regprocedure",
        "regoper",
        "regoperator",
        "regconfig",
        "regdictionary",
        "regnamespace",
        "regrole",
        "regcollation",
        "\"char\"",
        "xid",
        "xid8",
        "cid",
        "tid",
        "jsonpath",
        "int4range",
        "int8range",
        "numrange",
        "tsrange",
        "tstzrange",
        "daterange",
        "character",
        "character varying",
        "json",
        "text",
        "bytea",
        "boolean",
    ];
    BUILTIN.contains(&base) || (base.ends_with("multirange") && !base.contains('.'))
}

pub(crate) type TypeError = (&'static str, String);

pub(crate) struct Ctx<'a> {
    pub(crate) namespaces: BTreeMap<Id, &'a str>,
    pub(crate) enums: BTreeMap<Id, String>,
    pub(crate) fields: BTreeMap<Id, &'a str>,
    pub(crate) entities: BTreeMap<Id, &'a Entity>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(p: &'a Project) -> Self {
        fn fields<'a>(out: &mut BTreeMap<Id, &'a str>, fs: &'a [Field]) {
            for f in fs {
                out.insert(f.id, &f.name);
                fields(out, &f.children);
            }
        }
        let namespaces: BTreeMap<Id, &str> = p
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.as_str()))
            .collect();
        let enums = p
            .types
            .iter()
            .map(|t| {
                (
                    t.id,
                    format!("{}.{}", quote(namespaces[&t.namespace]), quote(&t.name)),
                )
            })
            .collect();
        let mut field_names = BTreeMap::new();
        for e in &p.entities {
            fields(&mut field_names, &e.fields);
        }
        Ctx {
            namespaces,
            enums,
            fields: field_names,
            entities: p.entities.iter().map(|e| (e.id, e)).collect(),
        }
    }

    pub(crate) fn ns(&self, id: Id) -> &'a str {
        self.namespaces[&id]
    }

    pub(crate) fn table(&self, e: &Entity) -> String {
        format!("{}.{}", quote(self.ns(e.namespace)), quote(&e.name))
    }

    pub(crate) fn columns(&self, ids: &[Id]) -> String {
        let names: Vec<String> = ids.iter().map(|i| quote(self.fields[i])).collect();
        names.join(", ")
    }

    /// The SQL type; `foreign` collects Native types that are not built in.
    pub(crate) fn type_sql(
        &self,
        ty: &LogicalType,
        ext: Option<&Value>,
        foreign: &mut Vec<String>,
    ) -> Result<String, TypeError> {
        let ext_type = ext.and_then(|e| e.get("type")).and_then(Value::as_str);
        if let Some(t) = ext_type {
            if matches!(ty, LogicalType::Native) && !is_builtin(t) {
                foreign.push(t.to_owned());
            }
            return Ok(t.to_owned());
        }
        let precision = ext
            .and_then(|e| e.get("precision"))
            .and_then(Value::as_u64)
            .map(|p| format!("({p})"))
            .unwrap_or_default();
        Ok(match ty {
            LogicalType::Bool => "boolean".into(),
            LogicalType::Int { bits } => match u8::from(*bits) {
                16 => "smallint",
                32 => "integer",
                _ => "bigint",
            }
            .into(),
            LogicalType::Decimal { precision, scale } => format!("numeric({precision},{scale})"),
            LogicalType::Float { bits } => if *bits <= 32 {
                "real"
            } else {
                "double precision"
            }
            .into(),
            LogicalType::Text { max_len: None } => "text".into(),
            LogicalType::Text { max_len: Some(n) } => format!("character varying({n})"),
            LogicalType::Bytes => "bytea".into(),
            LogicalType::Uuid => "uuid".into(),
            LogicalType::Date => "date".into(),
            LogicalType::Time { tz } => {
                format!(
                    "time{precision} {} time zone",
                    if *tz { "with" } else { "without" }
                )
            }
            LogicalType::Timestamp { tz } => {
                format!(
                    "timestamp{precision} {} time zone",
                    if *tz { "with" } else { "without" }
                )
            }
            LogicalType::Interval => "interval".into(),
            LogicalType::Json => "jsonb".into(),
            LogicalType::Array { item } => {
                let inner = self.type_sql(item, ext.and_then(|e| e.get("item")), foreign)?;
                format!("{inner}[]")
            }
            LogicalType::Enum { type_id } => self.enums[type_id].clone(),
            LogicalType::Native => {
                return Err((
                    TYPE_RULE,
                    "native type without a `type` in the postgres extension".into(),
                ));
            }
            LogicalType::Object | LogicalType::Union { .. } => {
                return Err((
                    UNREPRESENTABLE_RULE,
                    "not representable in PostgreSQL".into(),
                ));
            }
        })
    }

    pub(crate) fn column_sql(&self, f: &Field, out: &mut Vec<Diagnostic>) -> String {
        let mut foreign = Vec::new();
        let ty = match self.type_sql(&f.ty, pg(&f.extensions), &mut foreign) {
            Ok(t) => t,
            Err((rule, msg)) => {
                out.push(
                    Diagnostic::error(rule, format!("column {}: {msg}", f.name)).with_target(f.id),
                );
                String::new()
            }
        };
        for t in foreign {
            out.push(
                Diagnostic::new(
                    EXTENSION_RULE,
                    Severity::Warning,
                    format!("column {}: type {t} may require an extension", f.name),
                )
                .with_target(f.id),
            );
        }
        let mut sql = format!("{} {ty}", quote(&f.name));
        if let Some(c) = pg_str(&f.extensions, "collation") {
            sql.push_str(&format!(" COLLATE {}", quote(c)));
        }
        match pg_str(&f.extensions, "identity") {
            Some("always") => sql.push_str(" GENERATED ALWAYS AS IDENTITY"),
            Some("by_default") => sql.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
            _ => {}
        }
        if pg_str(&f.extensions, "identity").is_some() {
            // Start and step of the counter (written by a transformation; the introspection
            // reads them as a sequence).
            let number = |key: &str| {
                pg(&f.extensions)
                    .and_then(|d| d.get(key))
                    .and_then(Value::as_i64)
            };
            let mut options = Vec::new();
            if let Some(start) = number("identity_start") {
                options.push(format!("START WITH {start}"));
            }
            if let Some(step) = number("identity_increment") {
                options.push(format!("INCREMENT BY {step}"));
            }
            if !options.is_empty() {
                sql.push_str(&format!(" ({})", options.join(" ")));
            }
        }
        if let Some(g) = pg_str(&f.extensions, "generated") {
            sql.push_str(&format!(" GENERATED ALWAYS AS ({g}) STORED"));
        }
        if let Some(d) = &f.default {
            sql.push_str(&format!(" DEFAULT {}", expr(d)));
        }
        if !f.nullable {
            sql.push_str(" NOT NULL");
        }
        sql
    }

    /// `CREATE SEQUENCE` for every sequence owned by a column of `entities` (tables only),
    /// sorted by sequence name, with the owning field.
    pub(crate) fn sequences_sql(&self, entities: &[&Entity]) -> Vec<(String, Id)> {
        let mut found: Vec<(String, String, Id)> = entities
            .iter()
            .filter(|e| e.kind == EntityKind::Table)
            .flat_map(|e| e.fields.iter())
            .filter_map(|f| {
                let seq = sequence::owned(f)?;
                Some((
                    sequence::owned_sequence_name(f).unwrap_or_default(),
                    sequence::create_sql(seq),
                    f.id,
                ))
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, sql, id)| (sql, id)).collect()
    }

    /// `ALTER SEQUENCE … OWNED BY` for the owned sequences of `e`, in column order.
    pub(crate) fn owned_by_sql(&self, e: &Entity) -> Vec<(String, Id)> {
        let table = self.table(e);
        e.fields
            .iter()
            .filter_map(|f| Some((sequence::owned_by_sql(sequence::owned(f)?, &table, f), f.id)))
            .collect()
    }

    pub(crate) fn fk_sql(&self, e: &Entity, fk: &databee_model::ForeignKey) -> String {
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
        sql.push_str(deferrable(&fk.extensions));
        sql
    }

    /// `CREATE INDEX` from the index parts; `Err` if there are none and no stored definition.
    pub(crate) fn index_sql(
        &self,
        e: &Entity,
        i: &databee_model::Index,
        concurrently: bool,
    ) -> Result<String, Box<Diagnostic>> {
        let concurrently_kw = if concurrently { "CONCURRENTLY " } else { "" };
        if i.parts.is_empty() {
            return match pg_str(&i.extensions, "definition") {
                Some(definition) if concurrently => {
                    Ok(definition.replacen("INDEX ", "INDEX CONCURRENTLY ", 1))
                }
                Some(definition) => Ok(definition.to_owned()),
                None => Err(Box::new(
                    Diagnostic::error(INDEX_RULE, format!("index {} has no parts", i.name))
                        .with_target(i.id),
                )),
            };
        }
        let directions = pg(&i.extensions)
            .and_then(|d| d.get("parts"))
            .and_then(Value::as_array);
        let parts: Vec<String> = i
            .parts
            .iter()
            .enumerate()
            .map(|(n, p)| {
                let desc = directions
                    .and_then(|d| d.get(n))
                    .and_then(|p| p.get("desc"))
                    .and_then(Value::as_bool)
                    == Some(true);
                let part = match p {
                    IndexPart::Field(id) => quote(self.fields[id]),
                    IndexPart::Expr(x) => format!("({})", expr(x)),
                };
                if desc { format!("{part} DESC") } else { part }
            })
            .collect();
        let mut sql = format!(
            "CREATE {}INDEX {concurrently_kw}{} ON {}",
            if i.unique { "UNIQUE " } else { "" },
            quote(&i.name),
            self.table(e)
        );
        if let Some(method) = pg_str(&i.extensions, "method") {
            sql.push_str(&format!(" USING {method}"));
        }
        sql.push_str(&format!(" ({})", parts.join(", ")));
        let include: Vec<&str> = pg(&i.extensions)
            .and_then(|d| d.get("include"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !include.is_empty() {
            sql.push_str(&format!(" INCLUDE ({})", include.join(", ")));
        }
        if let Some(p) = &i.predicate {
            sql.push_str(&format!(" WHERE {}", expr(p)));
        }
        Ok(sql)
    }

    pub(crate) fn table_sql(&self, e: &Entity, out: &mut Vec<Diagnostic>) -> String {
        let mut lines: Vec<String> = e.fields.iter().map(|f| self.column_sql(f, out)).collect();
        let constraint = |name: Option<&str>| match name {
            Some(n) => format!("CONSTRAINT {} ", quote(n)),
            None => String::new(),
        };
        if let Some(pk) = &e.primary_key {
            lines.push(format!(
                "{}PRIMARY KEY ({}){}",
                constraint(pk.name.as_deref()),
                self.columns(&pk.fields),
                deferrable(&pk.extensions)
            ));
        }
        let mut uniques: Vec<_> = e.unique_keys.iter().collect();
        uniques.sort_by(|a, b| a.name.cmp(&b.name));
        for k in uniques {
            lines.push(format!(
                "{}UNIQUE ({}){}",
                constraint(k.name.as_deref()),
                self.columns(&k.fields),
                deferrable(&k.extensions)
            ));
        }
        let mut checks: Vec<_> = e.checks.iter().collect();
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        for c in checks {
            lines.push(format!(
                "CONSTRAINT {} CHECK ({}){}",
                quote(&c.name),
                expr(&c.expr),
                deferrable(&c.extensions)
            ));
        }
        format!(
            "CREATE TABLE {} (\n    {}\n)",
            self.table(e),
            lines.join(",\n    ")
        )
    }
}

pub(crate) fn comment(kind: &str, target: &str, text: &str) -> String {
    format!("COMMENT ON {kind} {target} IS {}", literal(text))
}

/// Emits the DDL script for `project`. Errors (types that cannot be expressed,
/// indexes without parts) fail the whole emission; warnings travel with the artifact.
pub fn emit_ddl(project: &Project) -> Result<DdlArtifact, Vec<Diagnostic>> {
    let ctx = Ctx::new(project);
    let mut diagnostics = Vec::new();
    let mut statements = Vec::new();
    // Extensions and collations the project needs (`extensions` and `collations` in the
    // project extension); they come first because column types and collations use them.
    let project_ext = pg(&project.extensions);
    for name in project_ext
        .and_then(|d| d.get("extensions"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        statements.push(Statement {
            sql: format!("CREATE EXTENSION IF NOT EXISTS {}", quote(name)),
            object: None,
        });
    }
    for c in project_ext
        .and_then(|d| d.get("collations"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let (Some(name), Some(locale)) = (
            c.get("name").and_then(Value::as_str),
            c.get("locale").and_then(Value::as_str),
        ) {
            statements.push(Statement {
                sql: format!(
                    "CREATE COLLATION IF NOT EXISTS {} (provider = icu, locale = {}, deterministic = false)",
                    quote(name),
                    literal(locale)
                ),
                object: None,
            });
        }
    }

    let mut push = |sql: String, object: Id| {
        statements.push(Statement {
            sql,
            object: Some(object),
        });
    };

    let mut namespaces: Vec<_> = project.namespaces.iter().collect();
    namespaces.sort_by(|a, b| a.name.cmp(&b.name));
    for ns in namespaces.iter().filter(|n| n.name != "public") {
        push(
            format!("CREATE SCHEMA IF NOT EXISTS {}", quote(&ns.name)),
            ns.id,
        );
    }

    let mut types: Vec<_> = project.types.iter().collect();
    types.sort_by_key(|t| (ctx.ns(t.namespace), t.name.as_str()));
    for t in types {
        match &t.kind {
            TypeKind::Enum { values } => {
                let values: Vec<String> = values.iter().map(|v| literal(v)).collect();
                push(
                    format!(
                        "CREATE TYPE {} AS ENUM ({})",
                        ctx.enums[&t.id],
                        values.join(", ")
                    ),
                    t.id,
                );
            }
            TypeKind::Domain { .. } => diagnostics.push(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!("domain {} is not supported by the DDL emitter", t.name),
                )
                .with_target(t.id),
            ),
        }
    }

    let mut entities: Vec<_> = project.entities.iter().collect();
    entities.sort_by_key(|e| (ctx.ns(e.namespace), e.name.as_str()));
    for (sql, field) in ctx.sequences_sql(&entities) {
        push(sql, field);
    }
    for e in &entities {
        if e.kind != EntityKind::Table {
            diagnostics.push(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!("collection {} is not representable in PostgreSQL", e.name),
                )
                .with_target(e.id),
            );
            continue;
        }
        push(ctx.table_sql(e, &mut diagnostics), e.id);
        for (sql, field) in ctx.owned_by_sql(e) {
            push(sql, field);
        }
    }

    for e in &entities {
        let mut fks: Vec<_> = e.foreign_keys.iter().filter(|k| !k.is_inferred()).collect();
        fks.sort_by(|a, b| a.name.cmp(&b.name));
        for fk in fks {
            push(ctx.fk_sql(e, fk), fk.id);
        }
    }

    for e in &entities {
        let mut indexes: Vec<_> = e.indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            match ctx.index_sql(e, i, false) {
                Ok(sql) => push(sql, i.id),
                Err(d) => diagnostics.push(*d),
            }
        }
    }

    for ns in &namespaces {
        if let Some(c) = &ns.comment {
            push(comment("SCHEMA", &quote(&ns.name), c), ns.id);
        }
    }
    for e in &entities {
        if e.kind != EntityKind::Table {
            continue;
        }
        let table = ctx.table(e);
        if let Some(c) = &e.comment {
            push(comment("TABLE", &table, c), e.id);
        }
        for f in &e.fields {
            if let Some(c) = &f.comment {
                push(
                    comment("COLUMN", &format!("{table}.{}", quote(&f.name)), c),
                    f.id,
                );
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

/// Statements for a subset of the project's tables, grouped by stage so that
/// an ALTER plan can interleave them with its own steps.
#[derive(Default)]
pub(crate) struct Stages {
    pub sequences: Vec<Statement>,
    pub tables: Vec<Statement>,
    pub foreign_keys: Vec<Statement>,
    pub indexes: Vec<Statement>,
    pub comments: Vec<Statement>,
}

/// Tables in `only` with their foreign keys, indexes and comments, in the order of `emit_ddl`.
pub(crate) fn emit_stages(
    project: &Project,
    only: &std::collections::BTreeSet<Id>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Stages {
    let ctx = Ctx::new(project);
    let mut entities: Vec<_> = project
        .entities
        .iter()
        .filter(|e| only.contains(&e.id))
        .collect();
    entities.sort_by_key(|e| (ctx.ns(e.namespace), e.name.as_str()));
    let mut out = Stages::default();
    let stmt = |list: &mut Vec<Statement>, sql: String, object: Id| {
        list.push(Statement {
            sql,
            object: Some(object),
        });
    };
    for (sql, field) in ctx.sequences_sql(&entities) {
        stmt(&mut out.sequences, sql, field);
    }
    for e in &entities {
        if e.kind != EntityKind::Table {
            diagnostics.push(
                Diagnostic::error(
                    UNREPRESENTABLE_RULE,
                    format!("collection {} is not representable in PostgreSQL", e.name),
                )
                .with_target(e.id),
            );
            continue;
        }
        let sql = ctx.table_sql(e, diagnostics);
        stmt(&mut out.tables, sql, e.id);
        for (sql, field) in ctx.owned_by_sql(e) {
            stmt(&mut out.tables, sql, field);
        }
    }
    for e in entities.iter().filter(|e| e.kind == EntityKind::Table) {
        let mut fks: Vec<_> = e.foreign_keys.iter().filter(|k| !k.is_inferred()).collect();
        fks.sort_by(|a, b| a.name.cmp(&b.name));
        for fk in fks {
            stmt(&mut out.foreign_keys, ctx.fk_sql(e, fk), fk.id);
        }
        let mut indexes: Vec<_> = e.indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            match ctx.index_sql(e, i, false) {
                Ok(sql) => stmt(&mut out.indexes, sql, i.id),
                Err(d) => diagnostics.push(*d),
            }
        }
        let table = ctx.table(e);
        if let Some(c) = &e.comment {
            stmt(&mut out.comments, comment("TABLE", &table, c), e.id);
        }
        for f in &e.fields {
            if let Some(c) = &f.comment {
                stmt(
                    &mut out.comments,
                    comment("COLUMN", &format!("{table}.{}", quote(&f.name)), c),
                    f.id,
                );
            }
        }
    }
    out
}
