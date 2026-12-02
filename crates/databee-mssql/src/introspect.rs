//! Catalog introspection over `mssql-rs` and the `sys.*` catalog views of one database.

use std::collections::BTreeMap;
use std::future::Future;

use databee_adapter::{
    AdapterError, CatalogRef, CatalogRefs, ExternalForeignKey, IntrospectOptions, Introspection,
    SchemaIntrospector,
};
use databee_model::{
    Check, Diagnostic, Entity, EntityKind, Expr, Extensions, Field, ForeignKey, Id, IdGen, Index,
    IndexPart, Key, Meta, Namespace, Project, RefAction, Severity, SystemIdGen,
};
use mssql_rs::{AuthMethod, Client, Config, EncryptionLevel, FromSql, Row};
use serde_json::{Map, Value, json};

use crate::expr::strip_outer_parens;
use crate::extensions;
use crate::types::{is_character_type, map_type};
use crate::url::{Encrypt, Target, parse_url};

pub const GAP_RULE: &str = "DB-INT-001";

pub struct MssqlIntrospector {
    target: Target,
}

pub(crate) fn query_err(e: impl std::fmt::Display) -> AdapterError {
    AdapterError::Query(e.to_string())
}

/// Opens a connection. Error messages never contain the password.
pub(crate) async fn connect_client(target: &Target) -> Result<Client, AdapterError> {
    let mut cfg = Config::new();
    cfg.host(target.host.clone())
        .port(target.port)
        .authentication(AuthMethod::sql_server(
            target.user.clone(),
            target.password.clone(),
        ))
        .encryption(match target.encrypt {
            Encrypt::Off => EncryptionLevel::Off,
            Encrypt::On => EncryptionLevel::On,
            Encrypt::Strict => EncryptionLevel::Strict,
        })
        .application_name("databee");
    if let Some(db) = &target.database {
        cfg.database(db.clone());
    }
    if target.trust_certificate {
        cfg.trust_cert();
    }
    Client::connect(&cfg).await.map_err(|e| {
        let msg = e.to_string();
        let msg = if target.password.is_empty() {
            msg
        } else {
            msg.replace(&target.password, "***")
        };
        AdapterError::Connection(msg)
    })
}

pub(crate) async fn rows(client: &mut Client, sql: String) -> Result<Vec<Row>, AdapterError> {
    Ok(client
        .simple_query(sql)
        .await
        .map_err(query_err)?
        .into_first_result())
}

fn get<'a, T: FromSql<'a>>(row: &'a Row, i: usize) -> Result<Option<T>, AdapterError> {
    match row.try_get::<Option<T>, _>(i).map_err(query_err)? {
        Some(v) => Ok(v),
        None => Err(AdapterError::Query(format!(
            "column {i} of a catalog query has an unexpected type"
        ))),
    }
}

fn text(row: &Row, i: usize) -> Result<Option<String>, AdapterError> {
    get::<String>(row, i)
}

fn req(row: &Row, i: usize) -> Result<String, AdapterError> {
    Ok(text(row, i)?.unwrap_or_default())
}

fn int_opt(row: &Row, i: usize) -> Result<Option<i64>, AdapterError> {
    get::<i64>(row, i)
}

fn int(row: &Row, i: usize) -> Result<i64, AdapterError> {
    Ok(int_opt(row, i)?.unwrap_or(0))
}

fn literal(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

fn in_list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| literal(n))
        .collect::<Vec<_>>()
        .join(", ")
}

fn ref_action(code: i64) -> RefAction {
    match code {
        1 => RefAction::Cascade,
        2 => RefAction::SetNull,
        3 => RefAction::SetDefault,
        _ => RefAction::NoAction,
    }
}

fn expr(source: String) -> Expr {
    Expr {
        canonical: Some(source.clone()),
        source,
    }
}

impl MssqlIntrospector {
    /// Connects with `url` (`mssql://` or `sqlserver://`); `password` (if given) replaces any
    /// password in the URL. Error messages never contain the password.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let target = parse_url(url, password)?;
        drop(connect_client(&target).await?);
        Ok(MssqlIntrospector { target })
    }

    /// Server version string, e.g. `16.0.4325.4`.
    pub async fn server_version(&self) -> Result<String, AdapterError> {
        let mut client = connect_client(&self.target).await?;
        let r = rows(
            &mut client,
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128))".to_owned(),
        )
        .await?;
        req(&r[0], 0)
    }
}

impl SchemaIntrospector for MssqlIntrospector {
    fn introspect(
        &self,
        opts: &IntrospectOptions,
    ) -> impl Future<Output = Result<Introspection, AdapterError>> + Send {
        let namespaces = opts.namespaces.clone();
        async move {
            let mut client = connect_client(&self.target).await?;
            run(&mut client, namespaces).await
        }
    }
}

struct Ctx {
    ids: SystemIdGen,
    refs: CatalogRefs,
    diagnostics: Vec<Diagnostic>,
    external: Vec<ExternalForeignKey>,
    /// `(kind, qualified name)` of the objects the model does not capture; kept in the project
    /// extension so that a transformation can report them.
    gaps: Vec<(String, String)>,
}

impl Ctx {
    fn gap(&mut self, ns: Option<Id>, kind: &str, qualified: &str) {
        self.gaps.push((kind.to_owned(), qualified.to_owned()));
        let mut d = Diagnostic::new(
            GAP_RULE,
            Severity::Warning,
            format!("{kind} {qualified} is not captured"),
        );
        d.target = ns;
        self.diagnostics.push(d);
    }

    fn id(&mut self, qualified_name: String) -> Id {
        let id = self.ids.next_id();
        self.refs.insert(
            id,
            CatalogRef {
                oid: 0,
                qualified_name,
                attnum: None,
            },
        );
        id
    }
}

struct IndexPartRow {
    column: String,
    descending: bool,
}

struct IndexGroup {
    kind: i64,
    unique: bool,
    primary: bool,
    unique_constraint: bool,
    system_named: bool,
    filter: Option<String>,
    keys: Vec<IndexPartRow>,
    include: Vec<String>,
}

async fn run(
    client: &mut Client,
    filter: Option<Vec<String>>,
) -> Result<Introspection, AdapterError> {
    let mut ctx = Ctx {
        ids: SystemIdGen,
        refs: CatalogRefs::new(),
        diagnostics: Vec::new(),
        external: Vec::new(),
        gaps: Vec::new(),
    };

    // Database.
    let server = rows(
        client,
        "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), \
                CAST(d.collation_name AS nvarchar(128)), DB_NAME(), \
                CAST(d.compatibility_level AS bigint) \
         FROM sys.databases d WHERE d.database_id = DB_ID()"
            .to_owned(),
    )
    .await?;
    let server = server
        .first()
        .ok_or_else(|| AdapterError::Query("the database is not listed in sys.databases".into()))?;
    let db_name = req(server, 2)?;
    let mut info = Map::new();
    info.insert("version".into(), json!(req(server, 0)?));
    info.insert("collation".into(), json!(req(server, 1)?));
    info.insert("compatibility_level".into(), json!(int(server, 3)?));
    let db_collation = req(server, 1)?;

    let mut project = Project::new(db_name);
    project.dialect = databee_model::Dialect::Mssql;
    project.extensions = extensions(info);

    // Schemas.
    let schema_rows = rows(
        client,
        "SELECT s.name, CAST(ep.value AS nvarchar(max)) FROM sys.schemas s \
         LEFT JOIN sys.extended_properties ep ON ep.class = 3 AND ep.major_id = s.schema_id \
              AND ep.minor_id = 0 AND ep.name = N'MS_Description' \
         WHERE s.name NOT IN (N'sys', N'INFORMATION_SCHEMA', N'guest') \
           AND s.name NOT LIKE N'db[_]%' \
         ORDER BY s.name"
            .to_owned(),
    )
    .await?;
    let mut ns_by_name: BTreeMap<String, Id> = BTreeMap::new();
    for row in &schema_rows {
        let name = req(row, 0)?;
        if let Some(w) = &filter
            && !w.contains(&name)
        {
            continue;
        }
        let id = ctx.id(name.clone());
        project.namespaces.push(Namespace {
            id,
            name: name.clone(),
            comment: text(row, 1)?.filter(|c| !c.is_empty()),
            extensions: Extensions::default(),
        });
        ns_by_name.insert(name, id);
    }
    if let Some(w) = &filter
        && let Some(missing) = w.iter().find(|n| !ns_by_name.contains_key(*n))
    {
        return Err(AdapterError::Query(format!(
            "schema `{missing}` does not exist or is not readable"
        )));
    }
    let schemas: Vec<String> = ns_by_name.keys().cloned().collect();
    let schema_list = in_list(&schemas);
    if schemas.is_empty() {
        return Ok(Introspection {
            project,
            diagnostics: ctx.diagnostics,
            catalog_refs: ctx.refs,
            external_foreign_keys: ctx.external,
        });
    }

    // Tables.
    let table_rows = rows(
        client,
        format!(
            "SELECT s.name, t.name, \
                CASE WHEN t.is_memory_optimized = 1 THEN N'memory-optimized table' \
                     WHEN t.temporal_type = 2 THEN N'system-versioned table' \
                     WHEN t.temporal_type = 1 THEN N'history table' \
                     WHEN t.is_node = 1 OR t.is_edge = 1 THEN N'graph table' \
                     WHEN t.is_external = 1 THEN N'external table' \
                     WHEN t.is_filetable = 1 THEN N'file table' \
                     WHEN EXISTS (SELECT 1 FROM sys.indexes i \
                                  JOIN sys.data_spaces ds ON ds.data_space_id = i.data_space_id \
                                  WHERE i.object_id = t.object_id AND ds.type = 'PS') \
                          THEN N'partitioned table' END, \
                CAST(ep.value AS nvarchar(max)) \
             FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id \
             LEFT JOIN sys.extended_properties ep ON ep.class = 1 AND ep.major_id = t.object_id \
                  AND ep.minor_id = 0 AND ep.name = N'MS_Description' \
             WHERE t.is_ms_shipped = 0 AND s.name IN ({schema_list}) \
             ORDER BY s.name, t.name"
        ),
    )
    .await?;
    let mut entities: BTreeMap<(String, String), Entity> = BTreeMap::new();
    for row in &table_rows {
        let schema = req(row, 0)?;
        let name = req(row, 1)?;
        let qualified = format!("{schema}.{name}");
        let ns_id = ns_by_name[&schema];
        if let Some(kind) = text(row, 2)? {
            ctx.gap(Some(ns_id), &kind, &qualified);
            continue;
        }
        let id = ctx.id(qualified);
        entities.insert(
            (schema, name.clone()),
            Entity {
                id,
                namespace: ns_id,
                name,
                kind: EntityKind::Table,
                comment: text(row, 3)?.filter(|c| !c.is_empty()),
                fields: vec![],
                primary_key: None,
                unique_keys: vec![],
                foreign_keys: vec![],
                checks: vec![],
                indexes: vec![],
                meta: Meta::default(),
                extensions: Extensions::default(),
            },
        );
    }

    // Columns.
    let column_rows = rows(
        client,
        format!(
            "SELECT s.name, t.name, c.name, \
                CASE WHEN ty.is_user_defined = 1 AND ty.is_assembly_type = 0 THEN bt.name \
                     ELSE ty.name END, \
                CAST(c.max_length AS bigint), CAST(c.precision AS bigint), \
                CAST(c.scale AS bigint), CAST(c.is_nullable AS bigint), c.collation_name, \
                CAST(c.is_identity AS bigint), CAST(ic.seed_value AS bigint), \
                CAST(ic.increment_value AS bigint), cc.definition, \
                CAST(cc.is_persisted AS bigint), dc.name, dc.definition, \
                CAST(dc.is_system_named AS bigint), CAST(ep.value AS nvarchar(max)) \
             FROM sys.columns c \
             JOIN sys.tables t ON t.object_id = c.object_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id \
             JOIN sys.types ty ON ty.user_type_id = c.user_type_id \
             LEFT JOIN sys.types bt ON bt.user_type_id = c.system_type_id \
             LEFT JOIN sys.identity_columns ic \
                  ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
             LEFT JOIN sys.computed_columns cc \
                  ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
             LEFT JOIN sys.default_constraints dc \
                  ON dc.parent_object_id = c.object_id AND dc.parent_column_id = c.column_id \
             LEFT JOIN sys.extended_properties ep ON ep.class = 1 AND ep.major_id = c.object_id \
                  AND ep.minor_id = c.column_id AND ep.name = N'MS_Description' \
             WHERE t.is_ms_shipped = 0 AND s.name IN ({schema_list}) \
             ORDER BY s.name, t.name, c.column_id"
        ),
    )
    .await?;
    let mut field_ids: BTreeMap<(String, String, String), Id> = BTreeMap::new();
    for row in &column_rows {
        let schema = req(row, 0)?;
        let table = req(row, 1)?;
        let Some(entity) = entities.get_mut(&(schema.clone(), table.clone())) else {
            continue;
        };
        let name = req(row, 2)?;
        let type_name = req(row, 3)?;
        let mapped = map_type(&type_name, int(row, 4)?, int(row, 5)?, int(row, 6)?);
        let mut data = mapped.extension;
        if is_character_type(&type_name.to_ascii_lowercase())
            && let Some(co) = text(row, 8)?.filter(|c| *c != db_collation)
        {
            data.insert("collation".into(), json!(co));
        }
        if int(row, 9)? != 0 {
            data.insert(
                "identity".into(),
                json!({"seed": int(row, 10)?, "increment": int(row, 11)?}),
            );
        }
        let mut default = None;
        if let Some(def) = text(row, 12)? {
            data.insert("generated".into(), json!(strip_outer_parens(&def)));
            data.insert(
                "storage".into(),
                json!(if int(row, 13)? != 0 {
                    "stored"
                } else {
                    "virtual"
                }),
            );
        } else if let Some(def) = text(row, 15)? {
            if int(row, 16)? == 0 {
                data.insert("default_name".into(), json!(req(row, 14)?));
            }
            default = Some(expr(def));
        }
        let id = ctx.id(format!("{schema}.{table}.{name}"));
        field_ids.insert((schema, table, name.clone()), id);
        entity.fields.push(Field {
            optional: false,
            sensitive: false,
            id,
            name,
            ty: mapped.ty,
            nullable: int(row, 7)? != 0,
            default,
            comment: text(row, 17)?.filter(|c| !c.is_empty()),
            children: vec![],
            meta: Meta::default(),
            extensions: extensions(data),
        });
    }

    // Indexes and key constraints, grouped by table and index.
    let index_rows = rows(
        client,
        format!(
            "SELECT s.name, t.name, i.name, CAST(i.index_id AS bigint), CAST(i.type AS bigint), \
                CAST(i.is_unique AS bigint), CAST(i.is_primary_key AS bigint), \
                CAST(i.is_unique_constraint AS bigint), i.filter_definition, c.name, \
                CAST(ic.is_descending_key AS bigint), CAST(ic.is_included_column AS bigint), \
                CAST(ISNULL(kc.is_system_named, 0) AS bigint) \
             FROM sys.indexes i \
             JOIN sys.tables t ON t.object_id = i.object_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id \
             LEFT JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
             LEFT JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             LEFT JOIN sys.key_constraints kc \
                  ON kc.parent_object_id = i.object_id AND kc.unique_index_id = i.index_id \
             WHERE t.is_ms_shipped = 0 AND i.index_id > 0 AND i.is_hypothetical = 0 \
               AND s.name IN ({schema_list}) \
             ORDER BY s.name, t.name, i.index_id, ic.is_included_column, ic.key_ordinal, \
                      ic.index_column_id"
        ),
    )
    .await?;
    let mut groups: BTreeMap<(String, String, i64, String), IndexGroup> = BTreeMap::new();
    for row in &index_rows {
        let key = (req(row, 0)?, req(row, 1)?, int(row, 3)?, req(row, 2)?);
        let group = groups.entry(key).or_insert_with(|| IndexGroup {
            kind: 0,
            unique: false,
            primary: false,
            unique_constraint: false,
            system_named: false,
            filter: None,
            keys: Vec::new(),
            include: Vec::new(),
        });
        group.kind = int(row, 4).unwrap_or(0);
        group.unique = int(row, 5)? != 0;
        group.primary = int(row, 6)? != 0;
        group.unique_constraint = int(row, 7)? != 0;
        group.filter = text(row, 8)?;
        group.system_named = int(row, 12)? != 0;
        if let Some(column) = text(row, 9)? {
            if int(row, 11)? != 0 {
                group.include.push(column);
            } else {
                group.keys.push(IndexPartRow {
                    column,
                    descending: int(row, 10)? != 0,
                });
            }
        }
    }
    for ((schema, table, _, name), group) in groups {
        let Some(entity) = entities.get_mut(&(schema.clone(), table.clone())) else {
            continue;
        };
        let qualified = format!("{schema}.{table}.{name}");
        let kind = match group.kind {
            1 | 2 => None,
            3 => Some("XML index"),
            4 => Some("spatial index"),
            5 | 6 => Some("columnstore index"),
            _ => Some("index of an unsupported kind"),
        };
        if let Some(kind) = kind {
            ctx.gap(Some(entity.namespace), kind, &qualified);
            continue;
        }
        let clustered = group.kind == 1;
        let mut parts = Vec::new();
        let mut options = Vec::new();
        let mut any_desc = false;
        for p in &group.keys {
            let Some(id) = field_ids.get(&(schema.clone(), table.clone(), p.column.clone())) else {
                continue;
            };
            parts.push(IndexPart::Field(*id));
            any_desc |= p.descending;
            options.push(if p.descending {
                json!({"desc": true})
            } else {
                json!({})
            });
        }
        let fields: Vec<Id> = parts
            .iter()
            .filter_map(|p| match p {
                IndexPart::Field(id) => Some(*id),
                IndexPart::Expr(_) => None,
            })
            .collect();
        let id = ctx.id(qualified.clone());
        let mut data = Map::new();
        if group.primary {
            if any_desc {
                ctx.gap(Some(entity.namespace), "primary key part order", &qualified);
            }
            if !clustered {
                data.insert("clustered".into(), json!(false));
            }
            entity.primary_key = Some(Key {
                id,
                name: Some(name),
                name_generated: group.system_named,
                fields,
                extensions: extensions(data),
            });
        } else if group.unique_constraint && !any_desc {
            if clustered {
                data.insert("clustered".into(), json!(true));
            }
            entity.unique_keys.push(Key {
                id,
                name: Some(name),
                name_generated: group.system_named,
                fields,
                extensions: extensions(data),
            });
        } else {
            if clustered {
                data.insert("clustered".into(), json!(true));
            }
            if !group.include.is_empty() {
                data.insert("include".into(), json!(group.include));
            }
            if any_desc {
                data.insert("parts".into(), Value::Array(options));
            }
            entity.indexes.push(Index {
                id,
                name,
                name_generated: false,
                unique: group.unique,
                parts,
                predicate: group
                    .filter
                    .as_deref()
                    .map(|f| expr(strip_outer_parens(f).to_owned())),
                extensions: extensions(data),
            });
        }
    }

    // Foreign keys.
    let fk_rows = rows(
        client,
        format!(
            "SELECT s.name, t.name, fk.name, rs.name, rt.name, pc.name, rc.name, \
                CAST(fk.delete_referential_action AS bigint), \
                CAST(fk.update_referential_action AS bigint), CAST(fk.is_system_named AS bigint) \
             FROM sys.foreign_keys fk \
             JOIN sys.tables t ON t.object_id = fk.parent_object_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id \
             JOIN sys.tables rt ON rt.object_id = fk.referenced_object_id \
             JOIN sys.schemas rs ON rs.schema_id = rt.schema_id \
             JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
             JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id \
                  AND pc.column_id = fkc.parent_column_id \
             JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id \
                  AND rc.column_id = fkc.referenced_column_id \
             WHERE t.is_ms_shipped = 0 AND s.name IN ({schema_list}) \
             ORDER BY s.name, t.name, fk.name, fkc.constraint_column_id"
        ),
    )
    .await?;
    struct FkRow {
        columns: Vec<String>,
        target_schema: String,
        target_table: String,
        target_columns: Vec<String>,
        delete: i64,
        update: i64,
        system_named: bool,
    }
    let mut fks: BTreeMap<(String, String, String), FkRow> = BTreeMap::new();
    for row in &fk_rows {
        let key = (req(row, 0)?, req(row, 1)?, req(row, 2)?);
        let fk = fks.entry(key).or_insert_with(|| FkRow {
            columns: vec![],
            target_schema: String::new(),
            target_table: String::new(),
            target_columns: vec![],
            delete: 0,
            update: 0,
            system_named: false,
        });
        fk.columns.push(req(row, 5)?);
        fk.target_schema = req(row, 3)?;
        fk.target_table = req(row, 4)?;
        fk.target_columns.push(req(row, 6)?);
        fk.delete = int(row, 7)?;
        fk.update = int(row, 8)?;
        fk.system_named = int(row, 9)? != 0;
    }
    for ((schema, table, name), fk) in fks {
        let Some(owner) = entities.get(&(schema.clone(), table.clone())).map(|e| e.id) else {
            continue;
        };
        let fields: Vec<Id> = fk
            .columns
            .iter()
            .map(|c| field_ids[&(schema.clone(), table.clone(), c.clone())])
            .collect();
        let fk_id = ctx.id(format!("{schema}.{table}.{name}"));
        let mut model = ForeignKey {
            meta: Default::default(),
            id: fk_id,
            name,
            name_generated: fk.system_named,
            fields,
            target_entity: owner,
            target_fields: vec![],
            on_delete: ref_action(fk.delete),
            on_update: ref_action(fk.update),
            extensions: Extensions::default(),
        };
        match entities.get(&(fk.target_schema.clone(), fk.target_table.clone())) {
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
    let check_rows = rows(
        client,
        format!(
            "SELECT s.name, t.name, cc.name, cc.definition, CAST(cc.is_system_named AS bigint) \
             FROM sys.check_constraints cc \
             JOIN sys.tables t ON t.object_id = cc.parent_object_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id \
             WHERE t.is_ms_shipped = 0 AND s.name IN ({schema_list}) \
             ORDER BY s.name, t.name, cc.name"
        ),
    )
    .await?;
    for row in &check_rows {
        let schema = req(row, 0)?;
        let table = req(row, 1)?;
        let name = req(row, 2)?;
        let Some(entity) = entities.get_mut(&(schema.clone(), table.clone())) else {
            continue;
        };
        let clause = strip_outer_parens(&req(row, 3)?).to_owned();
        entity.checks.push(Check {
            id: ctx.id(format!("{schema}.{table}.{name}")),
            name,
            name_generated: int(row, 4)? != 0,
            expr: expr(clause),
            extensions: Extensions::default(),
        });
    }

    // Gaps: objects the model does not capture.
    let schema_gaps = [
        (
            "view",
            "SELECT s.name, v.name FROM sys.views v JOIN sys.schemas s ON s.schema_id = v.schema_id \
             WHERE v.is_ms_shipped = 0",
        ),
        (
            "sequence",
            "SELECT s.name, q.name FROM sys.sequences q JOIN sys.schemas s ON s.schema_id = q.schema_id WHERE 1 = 1",
        ),
        (
            "procedure",
            "SELECT s.name, o.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE o.is_ms_shipped = 0 AND o.type IN ('P', 'PC', 'RF', 'X')",
        ),
        (
            "function",
            "SELECT s.name, o.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE o.is_ms_shipped = 0 AND o.type IN ('FN', 'IF', 'TF', 'FS', 'FT', 'AF')",
        ),
        (
            "trigger",
            "SELECT s.name, t.name + N'.' + tr.name FROM sys.triggers tr \
             JOIN sys.objects t ON t.object_id = tr.parent_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id \
             WHERE tr.is_ms_shipped = 0 AND tr.parent_class = 1",
        ),
        (
            "synonym",
            "SELECT s.name, y.name FROM sys.synonyms y JOIN sys.schemas s ON s.schema_id = y.schema_id WHERE 1 = 1",
        ),
        (
            "user-defined type",
            "SELECT s.name, ty.name FROM sys.types ty JOIN sys.schemas s ON s.schema_id = ty.schema_id \
             WHERE ty.is_user_defined = 1",
        ),
        (
            "full-text index",
            "SELECT s.name, t.name FROM sys.fulltext_indexes fi \
             JOIN sys.tables t ON t.object_id = fi.object_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE 1 = 1",
        ),
        (
            "security policy",
            "SELECT s.name, p.name FROM sys.security_policies p JOIN sys.schemas s ON s.schema_id = p.schema_id WHERE 1 = 1",
        ),
    ];
    for (kind, select) in schema_gaps {
        let found = rows(
            client,
            format!("{select} AND s.name IN ({schema_list}) ORDER BY 1, 2"),
        )
        .await?;
        for row in &found {
            let schema = req(row, 0)?;
            ctx.gap(
                ns_by_name.get(&schema).copied(),
                kind,
                &format!("{schema}.{}", req(row, 1)?),
            );
        }
    }
    let database_gaps = [
        (
            "partition scheme",
            "SELECT name FROM sys.partition_schemes ORDER BY name",
        ),
        (
            "assembly",
            "SELECT name FROM sys.assemblies WHERE is_user_defined = 1 ORDER BY name",
        ),
        (
            "full-text catalog",
            "SELECT name FROM sys.fulltext_catalogs ORDER BY name",
        ),
        (
            "database trigger",
            "SELECT name FROM sys.triggers WHERE parent_class = 0 AND is_ms_shipped = 0 ORDER BY name",
        ),
        (
            "database role",
            "SELECT name FROM sys.database_principals \
             WHERE type IN ('R', 'A') AND is_fixed_role = 0 AND principal_id > 4 ORDER BY name",
        ),
        (
            "database user",
            "SELECT name FROM sys.database_principals \
             WHERE type IN ('S', 'U', 'G', 'E', 'X', 'C', 'K') AND principal_id > 4 ORDER BY name",
        ),
        (
            "grants of principal",
            "SELECT pr.name FROM sys.database_permissions p \
             JOIN sys.database_principals pr ON pr.principal_id = p.grantee_principal_id \
             WHERE pr.principal_id > 4 AND pr.is_fixed_role = 0 GROUP BY pr.name ORDER BY pr.name",
        ),
    ];
    for (kind, sql) in database_gaps {
        for row in &rows(client, sql.to_owned()).await? {
            ctx.gap(None, kind, &req(row, 0)?);
        }
    }

    if !ctx.gaps.is_empty() {
        ctx.gaps.sort();
        ctx.gaps.dedup();
        let mut data = crate::mssql(&project.extensions)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        data.insert(
            "gaps".into(),
            Value::Array(
                ctx.gaps
                    .iter()
                    .map(|(kind, name)| json!({"kind": kind, "name": name}))
                    .collect(),
            ),
        );
        project.extensions = extensions(data);
    }
    project.entities = entities.into_values().collect();
    project.canonicalize();
    Ok(Introspection {
        project,
        diagnostics: ctx.diagnostics,
        catalog_refs: ctx.refs,
        external_foreign_keys: ctx.external,
    })
}
