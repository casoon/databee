//! Catalog introspection over `sqlx` and `information_schema`, in one read-only transaction.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use databee_adapter::{
    AdapterError, CatalogRef, CatalogRefs, ExternalForeignKey, IntrospectOptions, Introspection,
    SchemaIntrospector,
};
use databee_model::{
    Check, Diagnostic, Entity, EntityKind, Expr, Extensions, Field, ForeignKey, Id, IdGen, Index,
    IndexPart, Key, LogicalType, Meta, Namespace, Project, RefAction, Severity, SystemIdGen,
};
use serde_json::{Map, Value, json};
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions, MySqlRow};
use sqlx::{AssertSqlSafe, MySqlPool, Row};

use crate::defaults::default_sql;
use crate::types::{is_character_type, map_type};
use crate::{Flavor, extensions};

pub const GAP_RULE: &str = "DB-INT-001";

/// Schemas that belong to the server.
const SYSTEM_SCHEMAS: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

pub struct MysqlIntrospector {
    pool: MySqlPool,
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

impl MysqlIntrospector {
    pub fn new(pool: MySqlPool) -> Self {
        MysqlIntrospector { pool }
    }

    /// Connects with `url` (`mysql://` or `mariadb://`); `password` (if given) replaces any
    /// password in the URL. Error messages never contain `password`.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        Ok(MysqlIntrospector {
            pool: connect_pool(url, password, 2).await?,
        })
    }

    /// Server version string, e.g. `8.4.3` or `11.4.14-MariaDB-ubu2404`.
    pub async fn server_version(&self) -> Result<String, AdapterError> {
        sqlx::query_scalar("SELECT VERSION()")
            .fetch_one(&self.pool)
            .await
            .map_err(query_err)
    }
}

pub(crate) async fn connect_pool(
    url: &str,
    password: Option<&str>,
    connections: u32,
) -> Result<MySqlPool, AdapterError> {
    let scrub = |msg: String| match password {
        Some(p) if !p.is_empty() => msg.replace(p, "***"),
        _ => msg,
    };
    let mut options: MySqlConnectOptions = url
        .parse()
        .map_err(|e: sqlx::Error| AdapterError::Connection(scrub(e.to_string())))?;
    if let Some(p) = password {
        options = options.password(p);
    }
    MySqlPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(15))
        .connect_with(options)
        .await
        .map_err(|e| AdapterError::Connection(scrub(e.to_string())))
}

impl SchemaIntrospector for MysqlIntrospector {
    fn introspect(
        &self,
        opts: &IntrospectOptions,
    ) -> impl Future<Output = Result<Introspection, AdapterError>> + Send {
        let namespaces = opts.namespaces.clone();
        async move { run(&self.pool, namespaces).await }
    }
}

fn text(row: &MySqlRow, i: usize) -> Result<Option<String>, AdapterError> {
    row.try_get::<Option<String>, _>(i).map_err(query_err)
}

fn req(row: &MySqlRow, i: usize) -> Result<String, AdapterError> {
    Ok(text(row, i)?.unwrap_or_default())
}

/// An integer column; the server types a `CAST … AS SIGNED` of NULL as unsigned.
fn int_opt(row: &MySqlRow, i: usize) -> Result<Option<i64>, AdapterError> {
    match row.try_get::<Option<i64>, _>(i) {
        Ok(v) => Ok(v),
        Err(_) => Ok(row
            .try_get::<Option<u64>, _>(i)
            .map_err(query_err)?
            .and_then(|v| i64::try_from(v).ok())),
    }
}

fn int(row: &MySqlRow, i: usize) -> Result<i64, AdapterError> {
    Ok(int_opt(row, i)?.unwrap_or(0))
}

fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

fn in_list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| literal(n))
        .collect::<Vec<_>>()
        .join(", ")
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

fn expr(source: String) -> Expr {
    Expr {
        canonical: Some(source.clone()),
        source,
    }
}

/// Removes one pair of parentheses that encloses the whole text.
fn strip_outer_parens(text: &str) -> &str {
    let t = text.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return t;
    }
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in t.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && i != t.len() - 1 {
                    return t;
                }
            }
            _ => {}
        }
    }
    t[1..t.len() - 1].trim()
}

struct Ctx {
    ids: SystemIdGen,
    refs: CatalogRefs,
    diagnostics: Vec<Diagnostic>,
    external: Vec<ExternalForeignKey>,
}

impl Ctx {
    fn gap(&mut self, ns: Id, kind: &str, qualified: &str) {
        let mut d = Diagnostic::new(
            GAP_RULE,
            Severity::Warning,
            format!("{kind} {qualified} is not captured"),
        );
        d.target = Some(ns);
        self.diagnostics.push(d);
    }
}

struct IndexRow {
    column: Option<String>,
    expression: Option<String>,
    descending: bool,
    prefix: Option<i64>,
}

struct IndexGroup {
    non_unique: bool,
    method: String,
    comment: String,
    visible: bool,
    parts: Vec<IndexRow>,
}

async fn run(pool: &MySqlPool, filter: Option<Vec<String>>) -> Result<Introspection, AdapterError> {
    let mut tx = pool
        .begin_with("START TRANSACTION READ ONLY")
        .await
        .map_err(query_err)?;
    let mut ctx = Ctx {
        ids: SystemIdGen,
        refs: CatalogRefs::new(),
        diagnostics: Vec::new(),
        external: Vec::new(),
    };

    // Server.
    let server = sqlx::query(
        "SELECT VERSION(), @@global.sql_mode, @@global.time_zone, @@system_time_zone, \
                @@character_set_server, @@collation_server, @@lower_case_table_names, DATABASE()",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(query_err)?;
    let version = req(&server, 0)?;
    let flavor = if version.to_ascii_lowercase().contains("mariadb") {
        Flavor::Mariadb
    } else {
        Flavor::Mysql
    };
    let default_db = text(&server, 7)?;
    let mut info = Map::new();
    info.insert("flavor".into(), json!(flavor.as_str()));
    info.insert("version".into(), json!(version));
    info.insert("sql_mode".into(), json!(req(&server, 1)?));
    info.insert("time_zone".into(), json!(req(&server, 2)?));
    info.insert("system_time_zone".into(), json!(req(&server, 3)?));
    info.insert("character_set_server".into(), json!(req(&server, 4)?));
    info.insert("collation_server".into(), json!(req(&server, 5)?));
    info.insert("lower_case_table_names".into(), json!(int(&server, 6)?));

    let mut project = Project::new(default_db.clone().unwrap_or_else(|| "mysql".to_owned()));
    project.dialect = databee_model::Dialect::Mysql;
    project.extensions = extensions(info);

    // Namespaces: the selected ones, else the database of the connection, else all.
    let wanted: Option<Vec<String>> = match (&filter, &default_db) {
        (Some(f), _) => Some(f.clone()),
        (None, Some(db)) => Some(vec![db.clone()]),
        (None, None) => None,
    };
    let rows = sqlx::query(
        "SELECT SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME \
         FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut ns_by_name: BTreeMap<String, Id> = BTreeMap::new();
    for row in &rows {
        let name = req(row, 0)?;
        let selected = match &wanted {
            Some(w) => w.contains(&name),
            None => !SYSTEM_SCHEMAS.contains(&name.to_ascii_lowercase().as_str()),
        };
        if !selected {
            continue;
        }
        let mut data = Map::new();
        data.insert("charset".into(), json!(req(row, 1)?));
        data.insert("collation".into(), json!(req(row, 2)?));
        let id = ctx.ids.next_id();
        ctx.refs.insert(
            id,
            CatalogRef {
                oid: 0,
                qualified_name: name.clone(),
                attnum: None,
            },
        );
        project.namespaces.push(Namespace {
            id,
            name: name.clone(),
            comment: None,
            extensions: extensions(data),
        });
        ns_by_name.insert(name, id);
    }
    if let Some(w) = &wanted
        && let Some(missing) = w.iter().find(|n| !ns_by_name.contains_key(*n))
    {
        return Err(AdapterError::Query(format!(
            "database `{missing}` does not exist or is not readable"
        )));
    }
    let schemas: Vec<String> = ns_by_name.keys().cloned().collect();
    let schema_list = in_list(&schemas);
    if schemas.is_empty() {
        tx.rollback().await.map_err(query_err)?;
        return Ok(Introspection {
            project,
            diagnostics: ctx.diagnostics,
            catalog_refs: ctx.refs,
            external_foreign_keys: ctx.external,
        });
    }

    // Tables.
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT t.TABLE_SCHEMA, t.TABLE_NAME, t.TABLE_TYPE, t.ENGINE, t.TABLE_COLLATION, \
                c.CHARACTER_SET_NAME, t.CREATE_OPTIONS, t.TABLE_COMMENT \
         FROM information_schema.TABLES t \
         LEFT JOIN information_schema.COLLATIONS c ON c.COLLATION_NAME = t.TABLE_COLLATION \
         WHERE t.TABLE_SCHEMA IN ({schema_list}) ORDER BY t.TABLE_SCHEMA, t.TABLE_NAME"
    )))
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut entities: BTreeMap<(String, String), Entity> = BTreeMap::new();
    for row in &rows {
        let schema = req(row, 0)?;
        let name = req(row, 1)?;
        let kind = req(row, 2)?;
        let qualified = format!("{schema}.{name}");
        let ns_id = ns_by_name[&schema];
        let options = req(row, 6)?;
        match kind.as_str() {
            "BASE TABLE" if options.to_ascii_lowercase().contains("partitioned") => {
                ctx.gap(ns_id, "partitioned table", &qualified);
                continue;
            }
            "BASE TABLE" => {}
            "VIEW" => {
                ctx.gap(ns_id, "view", &qualified);
                continue;
            }
            "SEQUENCE" => {
                ctx.gap(ns_id, "sequence", &qualified);
                continue;
            }
            "SYSTEM VERSIONED" => {
                ctx.gap(ns_id, "system-versioned table", &qualified);
                continue;
            }
            _ => continue,
        }
        let mut data = Map::new();
        if let Some(engine) = text(row, 3)? {
            data.insert("engine".into(), json!(engine));
        }
        if let Some(cs) = text(row, 5)? {
            data.insert("charset".into(), json!(cs));
        }
        if let Some(co) = text(row, 4)? {
            data.insert("collation".into(), json!(co));
        }
        if let Some(rf) = options.split_whitespace().find_map(|o| {
            o.to_ascii_lowercase()
                .strip_prefix("row_format=")
                .map(str::to_owned)
        }) {
            data.insert("row_format".into(), json!(rf.to_ascii_uppercase()));
        }
        let id = ctx.ids.next_id();
        ctx.refs.insert(
            id,
            CatalogRef {
                oid: 0,
                qualified_name: qualified,
                attnum: None,
            },
        );
        entities.insert(
            (schema, name.clone()),
            Entity {
                id,
                namespace: ns_id,
                name,
                kind: EntityKind::Table,
                comment: text(row, 7)?.filter(|c| !c.is_empty()),
                fields: vec![],
                primary_key: None,
                unique_keys: vec![],
                foreign_keys: vec![],
                checks: vec![],
                indexes: vec![],
                meta: Meta::default(),
                extensions: extensions(data),
            },
        );
    }

    // Columns.
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, COLUMN_DEFAULT, IS_NULLABLE, DATA_TYPE, \
                COLUMN_TYPE, CHARACTER_SET_NAME, COLLATION_NAME, EXTRA, GENERATION_EXPRESSION, \
                COLUMN_COMMENT \
         FROM information_schema.COLUMNS WHERE TABLE_SCHEMA IN ({schema_list}) \
         ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION"
    )))
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut field_ids: BTreeMap<(String, String, String), Id> = BTreeMap::new();
    for row in &rows {
        let schema = req(row, 0)?;
        let table = req(row, 1)?;
        let Some(entity) = entities.get_mut(&(schema.clone(), table.clone())) else {
            continue;
        };
        let name = req(row, 2)?;
        let data_type = req(row, 5)?.to_ascii_lowercase();
        let column_type = req(row, 6)?;
        let extra = req(row, 9)?;
        let extra_lower = extra.to_ascii_lowercase();
        let mapped = map_type(&column_type);
        let mut data = mapped.extension;
        if is_character_type(&column_type) {
            if let Some(cs) = text(row, 7)? {
                data.insert("charset".into(), json!(cs));
            }
            if let Some(co) = text(row, 8)? {
                data.insert("collation".into(), json!(co));
            }
        }
        if extra_lower.contains("auto_increment") {
            data.insert("auto_increment".into(), json!(true));
        }
        if let Some(pos) = extra_lower.find("on update ") {
            data.insert(
                "on_update".into(),
                json!(extra[pos + "on update ".len()..].trim()),
            );
        }
        if extra_lower.contains("invisible") {
            data.insert("invisible".into(), json!(true));
        }
        let mut default = None;
        if extra_lower.contains("generated") && !extra_lower.contains("default_generated") {
            if let Some(g) = text(row, 10)?.filter(|g| !g.is_empty()) {
                let g = match flavor {
                    Flavor::Mysql => crate::defaults::unescape_mysql8_expr(&g),
                    Flavor::Mariadb => g,
                };
                data.insert("generated".into(), json!(strip_outer_parens(&g)));
                let stored = extra_lower.contains("stored") || extra_lower.contains("persistent");
                data.insert(
                    "storage".into(),
                    json!(if stored { "stored" } else { "virtual" }),
                );
            }
        } else {
            let raw = text(row, 3)?;
            default = default_sql(flavor, &data_type, raw.as_deref(), &extra);
        }
        let qualified = format!("{schema}.{table}.{name}");
        let id = ctx.ids.next_id();
        ctx.refs.insert(
            id,
            CatalogRef {
                oid: 0,
                qualified_name: qualified,
                attnum: None,
            },
        );
        field_ids.insert((schema, table, name.clone()), id);
        entity.fields.push(Field {
            optional: false,
            sensitive: false,
            id,
            name,
            ty: mapped.ty,
            nullable: req(row, 4)? == "YES",
            default: default.map(expr),
            comment: text(row, 11)?.filter(|c| !c.is_empty()),
            children: vec![],
            meta: Meta::default(),
            extensions: extensions(data),
        });
    }

    // Indexes, grouped by table and name.
    let visible_sql = match flavor {
        Flavor::Mysql => "IS_VISIBLE, EXPRESSION",
        Flavor::Mariadb => "IF(IGNORED = 'YES', 'NO', 'YES'), NULL",
    };
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, CAST(SEQ_IN_INDEX AS SIGNED), COLUMN_NAME, \
                COLLATION, CAST(SUB_PART AS SIGNED), CAST(NON_UNIQUE AS SIGNED), INDEX_TYPE, \
                INDEX_COMMENT, {visible_sql} \
         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA IN ({schema_list}) \
         ORDER BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX"
    )))
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut groups: BTreeMap<(String, String, String), IndexGroup> = BTreeMap::new();
    for row in &rows {
        let key = (req(row, 0)?, req(row, 1)?, req(row, 2)?);
        let method = req(row, 8)?.to_ascii_uppercase();
        let sub_part =
            int_opt(row, 6)?.filter(|_| !matches!(method.as_str(), "SPATIAL" | "FULLTEXT"));
        let group = groups.entry(key).or_insert_with(|| IndexGroup {
            non_unique: false,
            method: method.clone(),
            comment: String::new(),
            visible: true,
            parts: Vec::new(),
        });
        group.non_unique = int(row, 7)? != 0;
        group.comment = req(row, 9).unwrap_or_default();
        group.visible = text(row, 10)?.as_deref() != Some("NO");
        group.parts.push(IndexRow {
            column: text(row, 4)?,
            expression: text(row, 11)?,
            descending: text(row, 5)?.as_deref() == Some("D"),
            prefix: sub_part,
        });
    }
    for ((schema, table, name), group) in groups {
        let Some(entity) = entities.get_mut(&(schema.clone(), table.clone())) else {
            continue;
        };
        let qualified = format!("{schema}.{table}.{name}");
        let mut parts = Vec::new();
        let mut options = Vec::new();
        let mut plain = true;
        for p in &group.parts {
            match (&p.column, &p.expression) {
                (Some(c), _) => match field_ids.get(&(schema.clone(), table.clone(), c.clone())) {
                    Some(id) => parts.push(IndexPart::Field(*id)),
                    None => continue,
                },
                (None, Some(e)) => parts.push(IndexPart::Expr(expr(e.clone()))),
                (None, None) => continue,
            }
            let mut o = Map::new();
            if let Some(n) = p.prefix {
                o.insert("prefix".into(), json!(n));
                plain = false;
            }
            if p.descending {
                o.insert("desc".into(), json!(true));
                plain = false;
            }
            if p.expression.is_some() && p.column.is_none() {
                plain = false;
            }
            options.push(Value::Object(o));
        }
        let mut data = Map::new();
        if !group.comment.is_empty() {
            data.insert("comment".into(), json!(group.comment));
        }
        if !group.visible {
            data.insert("visible".into(), json!(false));
        }
        let id = ctx.ids.next_id();
        ctx.refs.insert(
            id,
            CatalogRef {
                oid: 0,
                qualified_name: qualified.clone(),
                attnum: None,
            },
        );
        let fields: Vec<Id> = parts
            .iter()
            .filter_map(|p| match p {
                IndexPart::Field(id) => Some(*id),
                IndexPart::Expr(_) => None,
            })
            .collect();
        if name == "PRIMARY" {
            if group.parts.iter().any(|p| p.prefix.is_some()) {
                ctx.gap(entity.namespace, "primary key prefix length", &qualified);
            }
            entity.primary_key = Some(Key {
                id,
                name: None,
                name_generated: false,
                fields,
                extensions: Extensions::default(),
            });
        } else if !group.non_unique && plain && !parts.is_empty() {
            if group.method == "HASH" {
                data.insert("method".into(), json!("HASH"));
            }
            entity.unique_keys.push(Key {
                id,
                name: Some(name),
                name_generated: false,
                fields,
                extensions: extensions(data),
            });
        } else {
            data.insert("method".into(), json!(group.method));
            if options
                .iter()
                .any(|o| o.as_object().is_some_and(|m| !m.is_empty()))
            {
                data.insert("parts".into(), Value::Array(options));
            }
            entity.indexes.push(Index {
                id,
                name,
                name_generated: false,
                unique: !group.non_unique,
                parts,
                predicate: None,
                extensions: extensions(data),
            });
        }
    }

    // Foreign keys.
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT k.CONSTRAINT_NAME, k.TABLE_SCHEMA, k.TABLE_NAME, k.COLUMN_NAME, \
                CAST(k.ORDINAL_POSITION AS SIGNED), k.REFERENCED_TABLE_SCHEMA, \
                k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE \
         FROM information_schema.KEY_COLUMN_USAGE k \
         JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
           ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
          AND r.TABLE_NAME = k.TABLE_NAME \
         WHERE k.TABLE_SCHEMA IN ({schema_list}) AND k.REFERENCED_TABLE_NAME IS NOT NULL \
         ORDER BY k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
    )))
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    struct FkRow {
        columns: Vec<String>,
        target_schema: String,
        target_table: String,
        target_columns: Vec<String>,
        update: String,
        delete: String,
    }
    let mut fks: BTreeMap<(String, String, String), FkRow> = BTreeMap::new();
    for row in &rows {
        let key = (req(row, 1)?, req(row, 2)?, req(row, 0)?);
        let fk = fks.entry(key).or_insert_with(|| FkRow {
            columns: vec![],
            target_schema: String::new(),
            target_table: String::new(),
            target_columns: vec![],
            update: String::new(),
            delete: String::new(),
        });
        fk.columns.push(req(row, 3)?);
        fk.target_schema = req(row, 5)?;
        fk.target_table = req(row, 6)?;
        fk.target_columns.push(req(row, 7)?);
        fk.update = req(row, 8)?;
        fk.delete = req(row, 9)?;
    }
    for ((schema, table, name), fk) in fks {
        let owner = entities.get(&(schema.clone(), table.clone())).map(|e| e.id);
        let Some(owner) = owner else { continue };
        let qualified = format!("{schema}.{table}.{name}");
        let fields: Vec<Id> = fk
            .columns
            .iter()
            .map(|c| field_ids[&(schema.clone(), table.clone(), c.clone())])
            .collect();
        let target = entities.get(&(fk.target_schema.clone(), fk.target_table.clone()));
        let mut model = ForeignKey {
            meta: Default::default(),
            id: ctx.ids.next_id(),
            name,
            name_generated: false,
            fields,
            target_entity: owner,
            target_fields: vec![],
            on_delete: ref_action(&fk.delete),
            on_update: ref_action(&fk.update),
            extensions: Extensions::default(),
        };
        ctx.refs.insert(
            model.id,
            CatalogRef {
                oid: 0,
                qualified_name: qualified,
                attnum: None,
            },
        );
        match target {
            Some(t) => {
                model.target_entity = t.id;
                model.target_fields = fk
                    .target_columns
                    .iter()
                    .map(|c| {
                        field_ids[&(fk.target_schema.clone(), fk.target_table.clone(), c.clone())]
                    })
                    .collect();
                entities
                    .get_mut(&(schema, table))
                    .expect("owner exists")
                    .foreign_keys
                    .push(model);
            }
            None => ctx.external.push(ExternalForeignKey {
                owner,
                foreign_key: model,
                target_namespace: fk.target_schema,
                target_entity: fk.target_table,
                target_fields: fk.target_columns,
            }),
        }
    }

    // Checks.
    let check_sql = match flavor {
        Flavor::Mysql => format!(
            "SELECT tc.TABLE_SCHEMA, tc.TABLE_NAME, cc.CONSTRAINT_NAME, cc.CHECK_CLAUSE, \
                    tc.ENFORCED, 'Table' \
             FROM information_schema.CHECK_CONSTRAINTS cc \
             JOIN information_schema.TABLE_CONSTRAINTS tc \
               ON tc.CONSTRAINT_SCHEMA = cc.CONSTRAINT_SCHEMA \
              AND tc.CONSTRAINT_NAME = cc.CONSTRAINT_NAME AND tc.CONSTRAINT_TYPE = 'CHECK' \
             WHERE tc.TABLE_SCHEMA IN ({schema_list}) \
             ORDER BY tc.TABLE_SCHEMA, tc.TABLE_NAME, cc.CONSTRAINT_NAME"
        ),
        Flavor::Mariadb => format!(
            "SELECT CONSTRAINT_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, CHECK_CLAUSE, 'YES', `LEVEL` \
             FROM information_schema.CHECK_CONSTRAINTS \
             WHERE CONSTRAINT_SCHEMA IN ({schema_list}) \
             ORDER BY CONSTRAINT_SCHEMA, TABLE_NAME, CONSTRAINT_NAME"
        ),
    };
    let rows = sqlx::query(AssertSqlSafe(check_sql))
        .fetch_all(&mut *tx)
        .await
        .map_err(query_err)?;
    for row in &rows {
        let schema = req(row, 0)?;
        let table = req(row, 1)?;
        let name = req(row, 2)?;
        let clause = match flavor {
            Flavor::Mysql => crate::defaults::unescape_mysql8_expr(&req(row, 3)?),
            Flavor::Mariadb => req(row, 3)?,
        };
        let clause = strip_outer_parens(&clause).to_owned();
        let Some(entity) = entities.get_mut(&(schema.clone(), table.clone())) else {
            continue;
        };
        // MariaDB stores `json` as longtext with a check named like the column.
        if flavor == Flavor::Mariadb
            && req(row, 5)? == "Column"
            && clause == format!("json_valid(`{name}`)")
            && let Some(f) = entity.fields.iter_mut().find(|f| f.name == name)
        {
            f.ty = LogicalType::Json;
            f.extensions = Extensions::default();
            continue;
        }
        let mut data = Map::new();
        if req(row, 4)? == "NO" {
            data.insert("enforced".into(), json!(false));
        }
        let qualified = format!("{schema}.{table}.{name}");
        let generated = name.starts_with(&format!("{table}_chk_"))
            && name[table.len() + 5..].chars().all(|c| c.is_ascii_digit());
        entity.checks.push(Check {
            id: ctx_id(&mut ctx, qualified),
            name,
            name_generated: generated,
            expr: expr(clause),
            extensions: extensions(data),
        });
    }

    // Gaps: objects the model does not capture.
    let gap_queries = [
        (
            "function",
            format!(
                "SELECT ROUTINE_SCHEMA, ROUTINE_NAME FROM information_schema.ROUTINES \
                 WHERE ROUTINE_SCHEMA IN ({schema_list}) AND ROUTINE_TYPE = 'FUNCTION'"
            ),
        ),
        (
            "procedure",
            format!(
                "SELECT ROUTINE_SCHEMA, ROUTINE_NAME FROM information_schema.ROUTINES \
                 WHERE ROUTINE_SCHEMA IN ({schema_list}) AND ROUTINE_TYPE = 'PROCEDURE'"
            ),
        ),
        (
            "trigger",
            format!(
                "SELECT TRIGGER_SCHEMA, CONCAT(EVENT_OBJECT_TABLE, '.', TRIGGER_NAME) \
                 FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA IN ({schema_list})"
            ),
        ),
        (
            "event",
            format!(
                "SELECT EVENT_SCHEMA, EVENT_NAME FROM information_schema.EVENTS \
                 WHERE EVENT_SCHEMA IN ({schema_list})"
            ),
        ),
    ];
    for (kind, sql) in gap_queries {
        let rows = sqlx::query(AssertSqlSafe(sql))
            .fetch_all(&mut *tx)
            .await
            .map_err(query_err)?;
        for row in &rows {
            let schema = req(row, 0)?;
            ctx.gap(
                ns_by_name[&schema],
                kind,
                &format!("{schema}.{}", req(row, 1)?),
            );
        }
    }
    tx.rollback().await.map_err(query_err)?;

    let used: BTreeSet<Id> = entities.values().map(|e| e.id).collect();
    debug_assert_eq!(used.len(), entities.len());
    project.entities = entities.into_values().collect();
    project.canonicalize();
    Ok(Introspection {
        project,
        diagnostics: ctx.diagnostics,
        catalog_refs: ctx.refs,
        external_foreign_keys: ctx.external,
    })
}

fn ctx_id(ctx: &mut Ctx, qualified_name: String) -> Id {
    let id = ctx.ids.next_id();
    ctx.refs.insert(
        id,
        CatalogRef {
            oid: 0,
            qualified_name,
            attnum: None,
        },
    );
    id
}

#[cfg(test)]
mod tests {
    use super::strip_outer_parens;

    #[test]
    fn outer_parentheses_are_removed_once() {
        assert_eq!(strip_outer_parens("(`a` > 0)"), "`a` > 0");
        assert_eq!(strip_outer_parens("(a) + (b)"), "(a) + (b)");
        assert_eq!(strip_outer_parens("((a) + (b))"), "(a) + (b)");
        assert_eq!(strip_outer_parens("a > 0"), "a > 0");
        assert_eq!(strip_outer_parens("(')')"), "')'");
    }
}
