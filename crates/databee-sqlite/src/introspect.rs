//! Catalog introspection over `sqlx`, `sqlite_schema` and the `pragma_*` functions, in one
//! read transaction. Constraint names, checks, `AUTOINCREMENT`, collations, generated
//! expressions and index expressions come from the parsed SQL of the schema.

use std::collections::BTreeMap;
use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use databee_adapter::{
    AdapterError, CatalogRefs, IntrospectOptions, Introspection, SchemaIntrospector,
};
use databee_model::{
    Check, Diagnostic, Entity, EntityKind, Expr, Extensions, Field, ForeignKey, Id, IdGen, Index,
    IndexPart, Key, Meta, Namespace, Project, RefAction, Severity, SystemIdGen,
};
use serde_json::{Map, Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, SqlitePool};

use crate::sql::{TableConstraint, TableSql, parse_index, parse_table};
use crate::types::map_type;
use crate::{NAMESPACE, extensions};

pub const GAP_RULE: &str = "DB-INT-001";
const UNRESOLVED_RULE: &str = "DB-INT-002";

pub struct SqliteIntrospector {
    pool: SqlitePool,
    name: String,
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

/// The file stem of a `sqlite:` URL, used as the project name.
fn project_name(url: &str) -> String {
    let path = url
        .trim_start_matches("sqlite:")
        .trim_start_matches("//")
        .split('?')
        .next()
        .unwrap_or("");
    let stem = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem.is_empty() || stem == ":memory:" {
        "sqlite".to_owned()
    } else {
        stem
    }
}

pub(crate) async fn connect_pool(url: &str) -> Result<SqlitePool, AdapterError> {
    let options = SqliteConnectOptions::from_str(url)
        .map_err(|e| AdapterError::Connection(e.to_string()))?
        .read_only(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(15))
        .connect_with(options)
        .await
        .map_err(|e| AdapterError::Connection(e.to_string()))
}

impl SqliteIntrospector {
    pub fn new(pool: SqlitePool, name: impl Into<String>) -> Self {
        SqliteIntrospector {
            pool,
            name: name.into(),
        }
    }

    /// Opens the database of `url` (`sqlite:path/to.db`) read-only. SQLite has no passwords.
    pub async fn connect(url: &str) -> Result<Self, AdapterError> {
        Ok(SqliteIntrospector {
            pool: connect_pool(url).await?,
            name: project_name(url),
        })
    }

    pub async fn server_version(&self) -> Result<String, AdapterError> {
        sqlx::query_scalar("SELECT sqlite_version()")
            .fetch_one(&self.pool)
            .await
            .map_err(query_err)
    }
}

impl SchemaIntrospector for SqliteIntrospector {
    fn introspect(
        &self,
        opts: &IntrospectOptions,
    ) -> impl Future<Output = Result<Introspection, AdapterError>> + Send {
        let filter = opts.namespaces.clone();
        async move { run(&self.pool, &self.name, filter).await }
    }
}

fn text(row: &SqliteRow, i: usize) -> Result<Option<String>, AdapterError> {
    row.try_get::<Option<String>, _>(i).map_err(query_err)
}

fn req(row: &SqliteRow, i: usize) -> Result<String, AdapterError> {
    Ok(text(row, i)?.unwrap_or_default())
}

fn int(row: &SqliteRow, i: usize) -> Result<i64, AdapterError> {
    Ok(row
        .try_get::<Option<i64>, _>(i)
        .map_err(query_err)?
        .unwrap_or(0))
}

fn expr(source: String) -> Expr {
    Expr {
        canonical: Some(source.clone()),
        source,
    }
}

fn is_plain_default(t: &str) -> bool {
    let t = t.trim();
    let upper = t.to_ascii_uppercase();
    upper == "NULL"
        || upper == "TRUE"
        || upper == "FALSE"
        || upper.starts_with("CURRENT_")
        || t.parse::<f64>().is_ok()
        || (t.len() >= 2 && t.starts_with('\'') && t.ends_with('\''))
        || upper.starts_with("X'")
}

/// `pragma_table_xinfo` prints an expression default without its parentheses.
fn default_sql(raw: &str) -> String {
    if is_plain_default(raw) {
        raw.to_owned()
    } else {
        format!("({raw})")
    }
}

fn ref_action(rule: &str) -> RefAction {
    match rule {
        "RESTRICT" => RefAction::Restrict,
        "CASCADE" => RefAction::Cascade,
        "SET NULL" => RefAction::SetNull,
        "SET DEFAULT" => RefAction::SetDefault,
        _ => RefAction::NoAction,
    }
}

struct Table {
    entity: Entity,
    sql: TableSql,
    strict: bool,
    fields: BTreeMap<String, Id>,
}

async fn run(
    pool: &SqlitePool,
    name: &str,
    filter: Option<Vec<String>>,
) -> Result<Introspection, AdapterError> {
    if let Some(f) = &filter
        && let Some(other) = f.iter().find(|n| *n != NAMESPACE)
    {
        return Err(AdapterError::Query(format!(
            "namespace `{other}` does not exist; a SQLite database has only `{NAMESPACE}`"
        )));
    }
    let mut tx = pool.begin().await.map_err(query_err)?;
    let mut ids = SystemIdGen;
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    let mut project = Project::new(name);
    project.dialect = databee_model::Dialect::Sqlite;
    let mut info = Map::new();
    let version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(&mut *tx)
        .await
        .map_err(query_err)?;
    info.insert("version".into(), json!(version));
    let encoding: String = sqlx::query_scalar("PRAGMA encoding")
        .fetch_one(&mut *tx)
        .await
        .map_err(query_err)?;
    info.insert("encoding".into(), json!(encoding));
    project.extensions = extensions(info);
    let ns_id = ids.next_id();
    project.namespaces.push(Namespace {
        id: ns_id,
        name: NAMESPACE.to_owned(),
        comment: None,
        extensions: Extensions::default(),
    });
    let gap = |kind: &str, qualified: &str| {
        let mut d = Diagnostic::new(
            GAP_RULE,
            Severity::Warning,
            format!("{kind} {qualified} is not captured"),
        );
        d.target = Some(ns_id);
        d
    };

    // Schema objects and their SQL.
    let rows = sqlx::query(
        "SELECT type, name, tbl_name, sql FROM sqlite_schema \
         WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut sql_of: BTreeMap<(String, String), String> = BTreeMap::new();
    for row in &rows {
        let kind = req(row, 0)?;
        let name = req(row, 1)?;
        match kind.as_str() {
            "view" => diagnostics.push(gap("view", &format!("{NAMESPACE}.{name}"))),
            "trigger" => diagnostics.push(gap(
                "trigger",
                &format!("{NAMESPACE}.{}.{name}", req(row, 2)?),
            )),
            _ => {}
        }
        if let Some(sql) = text(row, 3)? {
            sql_of.insert((kind, name), sql);
        }
    }

    let rows = sqlx::query(
        "SELECT name, type, wr, strict FROM pragma_table_list \
         WHERE schema = 'main' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut tables: BTreeMap<String, Table> = BTreeMap::new();
    for row in &rows {
        let table = req(row, 0)?;
        match req(row, 1)?.as_str() {
            "table" => {}
            "virtual" => {
                diagnostics.push(gap("virtual table", &format!("{NAMESPACE}.{table}")));
                continue;
            }
            _ => continue,
        }
        let without_rowid = int(row, 2)? != 0;
        let strict = int(row, 3)? != 0;
        let sql = sql_of
            .get(&("table".to_owned(), table.clone()))
            .and_then(|s| parse_table(s))
            .unwrap_or_default();
        let mut data = Map::new();
        if without_rowid {
            data.insert("without_rowid".into(), json!(true));
        }
        if strict {
            data.insert("strict".into(), json!(true));
        }
        tables.insert(
            table.clone(),
            Table {
                entity: Entity {
                    id: ids.next_id(),
                    namespace: ns_id,
                    name: table,
                    kind: EntityKind::Table,
                    comment: None,
                    fields: vec![],
                    primary_key: None,
                    unique_keys: vec![],
                    foreign_keys: vec![],
                    checks: vec![],
                    indexes: vec![],
                    meta: Meta::default(),
                    extensions: extensions(data),
                },
                sql,
                strict,
                fields: BTreeMap::new(),
            },
        );
    }

    // Columns, primary keys, checks.
    for t in tables.values_mut() {
        let rows = sqlx::query(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
             FROM pragma_table_xinfo(?) ORDER BY cid",
        )
        .bind(&t.entity.name)
        .fetch_all(&mut *tx)
        .await
        .map_err(query_err)?;
        let mut pk: Vec<(i64, Id)> = Vec::new();
        for row in &rows {
            let hidden = int(row, 5)?;
            if hidden == 1 {
                continue;
            }
            let col = req(row, 0)?;
            let parsed = t.sql.columns.iter().find(|c| c.name == col);
            let mapped = map_type(&req(row, 1)?, t.strict);
            let mut data = mapped.extension;
            if let Some(p) = parsed {
                if let Some(c) = &p.collation {
                    data.insert("collation".into(), json!(c.to_ascii_uppercase()));
                }
                if p.autoincrement {
                    data.insert("autoincrement".into(), json!(true));
                }
            }
            let mut default = None;
            if hidden >= 2 {
                match parsed.and_then(|p| p.generated.clone()) {
                    Some(g) => {
                        data.insert("generated".into(), json!(g));
                        data.insert(
                            "storage".into(),
                            json!(if hidden == 3 { "stored" } else { "virtual" }),
                        );
                    }
                    None => diagnostics.push(gap(
                        "generated expression",
                        &format!("{NAMESPACE}.{}.{col}", t.entity.name),
                    )),
                }
            } else {
                default = text(row, 3)?.map(|d| default_sql(&d));
            }
            let id = ids.next_id();
            let pk_pos = int(row, 4)?;
            if pk_pos > 0 {
                pk.push((pk_pos, id));
            }
            t.fields.insert(col.clone(), id);
            t.entity.fields.push(Field {
                optional: false,
                sensitive: false,
                id,
                name: col,
                ty: mapped.ty,
                // A primary key column that is not declared NOT NULL can hold NULL in a
                // rowid table, a legacy of SQLite; the model treats it as not null.
                nullable: int(row, 2)? == 0 && pk_pos == 0,
                default: default.map(expr),
                comment: None,
                children: vec![],
                meta: Meta::default(),
                extensions: extensions(data),
            });
        }
        pk.sort();
        if !pk.is_empty() {
            t.entity.primary_key = Some(Key {
                id: ids.next_id(),
                name: None,
                name_generated: false,
                fields: pk.into_iter().map(|(_, id)| id).collect(),
                extensions: Extensions::default(),
            });
        }
        let table_checks = t.sql.constraints.iter().filter_map(|c| match c {
            TableConstraint::Check(c) => Some(c),
            _ => None,
        });
        for (n, c) in t
            .sql
            .columns
            .iter()
            .flat_map(|c| c.checks.iter())
            .chain(table_checks)
            .enumerate()
        {
            let n = n + 1;
            t.entity.checks.push(Check {
                id: ids.next_id(),
                name: c
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("{}_check_{n}", t.entity.name)),
                name_generated: c.name.is_none(),
                expr: expr(c.expr.clone()),
                extensions: Extensions::default(),
            });
        }
    }

    // Foreign keys, unique constraints, indexes.
    let primary_keys: BTreeMap<String, Vec<String>> = tables
        .iter()
        .map(|(n, t)| {
            let cols = t
                .entity
                .primary_key
                .as_ref()
                .map(|k| {
                    k.fields
                        .iter()
                        .filter_map(|id| {
                            t.fields
                                .iter()
                                .find(|(_, v)| *v == id)
                                .map(|(c, _)| c.clone())
                        })
                        .collect()
                })
                .unwrap_or_default();
            (n.clone(), cols)
        })
        .collect();
    let table_ids: BTreeMap<String, (Id, BTreeMap<String, Id>)> = tables
        .iter()
        .map(|(n, t)| (n.clone(), (t.entity.id, t.fields.clone())))
        .collect();
    for t in tables.values_mut() {
        let table = t.entity.name.clone();
        let rows = sqlx::query(
            "SELECT id, seq, \"table\", \"from\", \"to\", on_update, on_delete \
             FROM pragma_foreign_key_list(?) ORDER BY id, seq",
        )
        .bind(&table)
        .fetch_all(&mut *tx)
        .await
        .map_err(query_err)?;
        let mut groups: BTreeMap<i64, Vec<&SqliteRow>> = BTreeMap::new();
        for row in &rows {
            groups.entry(int(row, 0)?).or_default().push(row);
        }
        for group in groups.values() {
            let target = req(group[0], 2)?;
            let from: Vec<String> = group.iter().map(|r| req(r, 3)).collect::<Result<_, _>>()?;
            let to: Vec<Option<String>> =
                group.iter().map(|r| text(r, 4)).collect::<Result<_, _>>()?;
            let Some((target_id, target_fields)) = table_ids.get(&target) else {
                diagnostics.push(Diagnostic::new(
                    UNRESOLVED_RULE,
                    Severity::Warning,
                    format!(
                        "foreign key {NAMESPACE}.{table}({}) references a table that is not captured; skipped",
                        from.join(", ")
                    ),
                ));
                continue;
            };
            let to: Vec<String> = if to.iter().all(Option::is_some) {
                to.into_iter().flatten().collect()
            } else {
                primary_keys.get(&target).cloned().unwrap_or_default()
            };
            let named = t.sql.constraints.iter().find_map(|c| match c {
                TableConstraint::ForeignKey { name, columns } if *columns == from => name.clone(),
                _ => None,
            });
            let named = named.or_else(|| {
                if from.len() == 1 {
                    t.sql
                        .columns
                        .iter()
                        .find(|c| c.name == from[0])
                        .and_then(|c| c.references_name.clone())
                } else {
                    None
                }
            });
            let fields: Option<Vec<Id>> = from.iter().map(|c| t.fields.get(c).copied()).collect();
            let target_ids: Option<Vec<Id>> =
                to.iter().map(|c| target_fields.get(c).copied()).collect();
            let (Some(fields), Some(target_ids)) = (fields, target_ids) else {
                continue;
            };
            t.entity.foreign_keys.push(ForeignKey {
                meta: Default::default(),
                id: ids.next_id(),
                name_generated: named.is_none(),
                name: named.unwrap_or_else(|| format!("fk_{table}_{}", from.join("_"))),
                fields,
                target_entity: *target_id,
                target_fields: target_ids,
                on_delete: ref_action(&req(group[0], 6)?),
                on_update: ref_action(&req(group[0], 5)?),
                extensions: Extensions::default(),
            });
        }

        let rows =
            sqlx::query("SELECT name, \"unique\", origin FROM pragma_index_list(?) ORDER BY seq")
                .bind(&table)
                .fetch_all(&mut *tx)
                .await
                .map_err(query_err)?;
        for row in &rows {
            let index = req(row, 0)?;
            let unique = int(row, 1)? != 0;
            let origin = req(row, 2)?;
            if origin == "pk" {
                continue;
            }
            let parts = sqlx::query(
                "SELECT seqno, cid, name, \"desc\", coll FROM pragma_index_xinfo(?) \
                 WHERE \"key\" = 1 ORDER BY seqno",
            )
            .bind(&index)
            .fetch_all(&mut *tx)
            .await
            .map_err(query_err)?;
            if origin == "u" {
                let columns: Vec<String> =
                    parts.iter().map(|r| req(r, 2)).collect::<Result<_, _>>()?;
                let named = t.sql.constraints.iter().find_map(|c| match c {
                    TableConstraint::Unique { name, columns: cs } if *cs == columns => name.clone(),
                    _ => None,
                });
                let named = named.or_else(|| {
                    if columns.len() == 1 {
                        t.sql
                            .columns
                            .iter()
                            .find(|c| c.name == columns[0])
                            .and_then(|c| c.unique_name.clone())
                    } else {
                        None
                    }
                });
                t.entity.unique_keys.push(Key {
                    id: ids.next_id(),
                    name_generated: named.is_none(),
                    name: Some(named.unwrap_or(index)),
                    fields: columns
                        .iter()
                        .filter_map(|c| t.fields.get(c).copied())
                        .collect(),
                    extensions: Extensions::default(),
                });
                continue;
            }
            let parsed = sql_of
                .get(&("index".to_owned(), index.clone()))
                .and_then(|s| parse_index(s));
            let mut index_parts = Vec::new();
            let mut options = Vec::new();
            for r in &parts {
                let seqno = usize::try_from(int(r, 0)?).unwrap_or(0);
                let cid = int(r, 1)?;
                if cid >= 0 {
                    match t.fields.get(&req(r, 2)?) {
                        Some(id) => index_parts.push(IndexPart::Field(*id)),
                        None => continue,
                    }
                } else if cid == -2 {
                    let Some(e) = parsed.as_ref().and_then(|p| p.parts.get(seqno)) else {
                        continue;
                    };
                    index_parts.push(IndexPart::Expr(expr(e.clone())));
                } else {
                    continue;
                }
                let mut o = Map::new();
                if int(r, 3)? != 0 {
                    o.insert("desc".into(), json!(true));
                }
                let coll = req(r, 4)?;
                if !coll.is_empty() && !coll.eq_ignore_ascii_case("BINARY") {
                    o.insert("collation".into(), json!(coll.to_ascii_uppercase()));
                }
                options.push(Value::Object(o));
            }
            let mut data = Map::new();
            if options
                .iter()
                .any(|o| o.as_object().is_some_and(|m| !m.is_empty()))
            {
                data.insert("parts".into(), Value::Array(options));
            }
            t.entity.indexes.push(Index {
                id: ids.next_id(),
                name: index,
                name_generated: false,
                unique,
                parts: index_parts,
                predicate: parsed.and_then(|p| p.predicate).map(expr),
                extensions: extensions(data),
            });
        }
    }
    tx.rollback().await.map_err(query_err)?;

    project.entities = tables.into_values().map(|t| t.entity).collect();
    project.canonicalize();
    Ok(Introspection {
        project,
        diagnostics,
        catalog_refs: CatalogRefs::new(),
        external_foreign_keys: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_names() {
        assert_eq!(project_name("sqlite:/tmp/shop.db"), "shop");
        assert_eq!(project_name("sqlite://data/app.sqlite?mode=ro"), "app");
        assert_eq!(project_name("sqlite::memory:"), "sqlite");
    }

    #[test]
    fn defaults_are_parenthesized_unless_plain() {
        assert_eq!(default_sql("0"), "0");
        assert_eq!(default_sql("'x'"), "'x'");
        assert_eq!(default_sql("CURRENT_TIMESTAMP"), "CURRENT_TIMESTAMP");
        assert_eq!(default_sql("1+2"), "(1+2)");
        assert_eq!(default_sql("lower('A')"), "(lower('A'))");
    }
}
