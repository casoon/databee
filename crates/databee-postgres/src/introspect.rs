//! Catalog introspection over `sqlx`, in one `REPEATABLE READ, READ ONLY` transaction.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use databee_adapter::{
    AdapterError, CatalogRef, CatalogRefs, ExternalForeignKey, IntrospectOptions, Introspection,
    SchemaIntrospector,
};
use databee_model::{
    Check, Diagnostic, Entity, EntityKind, Expr, Extension, Extensions, Field, ForeignKey, Id,
    IdGen, Index, IndexPart, Key, Meta, Namespace, Project, RefAction, Severity, SystemIdGen,
    TypeDef, TypeKind,
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::sequence;
use crate::{EXTENSION_VERSION, map_type};

pub const GAP_RULE: &str = "DB-INT-001";

/// Excludes objects owned by an extension (`pg_depend.deptype = 'e'`).
macro_rules! not_ext {
    ($classid:literal, $alias:literal) => {
        concat!(
            " AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = '",
            $classid,
            "'::regclass AND d.objid = ",
            $alias,
            ".oid AND d.deptype = 'e')"
        )
    };
}

pub struct PgIntrospector {
    pool: PgPool,
}

impl PgIntrospector {
    pub fn new(pool: PgPool) -> Self {
        PgIntrospector { pool }
    }

    /// Connects with `url`; `password` (if given) replaces any password in the URL.
    /// Error messages never contain `password`.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let scrub = |msg: String| match password {
            Some(p) if !p.is_empty() => msg.replace(p, "***"),
            _ => msg,
        };
        let mut options: PgConnectOptions = url
            .parse()
            .map_err(|e: sqlx::Error| AdapterError::Connection(scrub(e.to_string())))?;
        if let Some(p) = password {
            options = options.password(p);
        }
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(15))
            .connect_with(options)
            .await
            .map_err(|e| AdapterError::Connection(scrub(e.to_string())))?;
        Ok(PgIntrospector { pool })
    }

    /// Server version string, e.g. `PostgreSQL 16.4 on ...`.
    pub async fn server_version(&self) -> Result<String, AdapterError> {
        sqlx::query_scalar("SELECT version()")
            .fetch_one(&self.pool)
            .await
            .map_err(query_err)
    }
}

impl SchemaIntrospector for PgIntrospector {
    fn introspect(
        &self,
        opts: &IntrospectOptions,
    ) -> impl Future<Output = Result<Introspection, AdapterError>> + Send {
        let namespaces = opts.namespaces.clone();
        async move { run(&self.pool, namespaces).await }
    }
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

fn oid(v: i64) -> u32 {
    u32::try_from(v).expect("oids are unsigned 32 bit")
}

fn expr(source: String) -> Expr {
    Expr {
        canonical: Some(source.clone()),
        source,
    }
}

fn postgres_ext(data: Map<String, Value>) -> Extensions {
    if data.is_empty() {
        return Extensions::default();
    }
    let mut map = BTreeMap::new();
    map.insert(
        "postgres".to_owned(),
        Extension {
            version: EXTENSION_VERSION,
            data: Value::Object(data),
        },
    );
    Extensions(map)
}

fn ref_action(c: &str) -> RefAction {
    match c {
        "r" => RefAction::Restrict,
        "c" => RefAction::Cascade,
        "n" => RefAction::SetNull,
        "d" => RefAction::SetDefault,
        _ => RefAction::NoAction,
    }
}

struct Ctx {
    ids: SystemIdGen,
    refs: CatalogRefs,
    diagnostics: Vec<Diagnostic>,
    external: Vec<ExternalForeignKey>,
}

impl Ctx {
    fn id(&mut self, oid_: i64, qualified_name: String) -> Id {
        let id = self.ids.next_id();
        self.refs.insert(
            id,
            CatalogRef {
                oid: oid(oid_),
                qualified_name,
                attnum: None,
            },
        );
        id
    }

    fn column_id(&mut self, table_oid: i64, attnum: i16, qualified_name: String) -> Id {
        let id = self.id(table_oid, qualified_name);
        self.refs.get_mut(&id).expect("just inserted").attnum = Some(attnum);
        id
    }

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

async fn run(pool: &PgPool, filter: Option<Vec<String>>) -> Result<Introspection, AdapterError> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .await
        .map_err(query_err)?;
    let mut ctx = Ctx {
        ids: SystemIdGen,
        refs: CatalogRefs::new(),
        diagnostics: Vec::new(),
        external: Vec::new(),
    };

    let db: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(&mut *tx)
        .await
        .map_err(query_err)?;
    let mut project = Project::new(db);

    // Namespaces.
    let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(concat!(
        "SELECT n.oid::int8, n.nspname::text, obj_description(n.oid, 'pg_namespace') \
         FROM pg_namespace n \
         WHERE n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\\_%' \
           AND ($1::text[] IS NULL OR n.nspname = ANY($1))",
        not_ext!("pg_namespace", "n"),
        " ORDER BY n.nspname"
    ))
    .bind(&filter)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    if let Some(wanted) = &filter {
        let found: BTreeSet<_> = rows.iter().map(|r| r.1.as_str()).collect();
        if let Some(missing) = wanted.iter().find(|w| !found.contains(w.as_str())) {
            return Err(AdapterError::Query(format!(
                "namespace `{missing}` does not exist or is not readable"
            )));
        }
    }
    let mut ns_by_oid: BTreeMap<i64, (Id, String)> = BTreeMap::new();
    for (ns_oid, name, comment) in rows {
        let id = ctx.id(ns_oid, name.clone());
        project.namespaces.push(Namespace {
            id,
            name: name.clone(),
            comment,
            extensions: Extensions::default(),
        });
        ns_by_oid.insert(ns_oid, (id, name));
    }
    let ns_oids: Vec<i64> = ns_by_oid.keys().copied().collect();

    // Enum types.
    let rows: Vec<(i64, i64, String, String, String)> = sqlx::query_as(concat!(
        "SELECT t.oid::int8, t.typnamespace::int8, t.typname::text, format_type(t.oid, NULL), \
                e.enumlabel::text \
         FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid \
         WHERE t.typnamespace::int8 = ANY($1)",
        not_ext!("pg_type", "t"),
        " ORDER BY t.oid, e.enumsortorder"
    ))
    .bind(&ns_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut enums_by_formatted: BTreeMap<String, Id> = BTreeMap::new();
    let mut enum_defs: BTreeMap<i64, TypeDef> = BTreeMap::new();
    for (type_oid, ns_oid, name, formatted, label) in rows {
        if let Some(def) = enum_defs.get_mut(&type_oid) {
            if let TypeKind::Enum { values } = &mut def.kind {
                values.push(label);
            }
            continue;
        }
        let (ns_id, ns_name) = &ns_by_oid[&ns_oid];
        let id = ctx.id(type_oid, format!("{ns_name}.{name}"));
        enums_by_formatted.insert(formatted, id);
        enum_defs.insert(
            type_oid,
            TypeDef {
                id,
                namespace: *ns_id,
                name,
                kind: TypeKind::Enum {
                    values: vec![label],
                },
                extensions: Extensions::default(),
            },
        );
    }
    project.types = enum_defs.into_values().collect();

    // Tables (partitioned tables and partitions are gaps).
    let rows: Vec<(i64, i64, String, String, bool, Option<String>)> = sqlx::query_as(concat!(
        "SELECT c.oid::int8, c.relnamespace::int8, c.relname::text, c.relkind::text, \
                c.relispartition, obj_description(c.oid, 'pg_class') \
         FROM pg_class c \
         WHERE c.relnamespace::int8 = ANY($1) AND c.relkind IN ('r', 'p')",
        not_ext!("pg_class", "c"),
        " ORDER BY c.relnamespace, c.relname"
    ))
    .bind(&ns_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut entities: BTreeMap<i64, Entity> = BTreeMap::new();
    for (table_oid, ns_oid, name, kind, is_partition, comment) in rows {
        let (ns_id, ns_name) = ns_by_oid[&ns_oid].clone();
        let qualified = format!("{ns_name}.{name}");
        if kind == "p" {
            ctx.gap(ns_id, "partitioned table", &qualified);
            continue;
        }
        if is_partition {
            ctx.gap(ns_id, "partition", &qualified);
            continue;
        }
        let id = ctx.id(table_oid, qualified);
        entities.insert(
            table_oid,
            Entity {
                id,
                namespace: ns_id,
                name,
                kind: EntityKind::Table,
                comment,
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
    let table_oids: Vec<i64> = entities.keys().copied().collect();

    // Columns.
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        i64,
        i16,
        String,
        String,
        bool,
        Option<String>,
        String,
        String,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT a.attrelid::int8, a.attnum, a.attname::text, \
                    format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                    pg_get_expr(d.adbin, d.adrelid), a.attidentity::text, a.attgenerated::text, \
                    col_description(a.attrelid, a.attnum) \
             FROM pg_attribute a \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE a.attrelid::int8 = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attrelid, a.attnum",
    )
    .bind(&table_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let enum_lookup = |s: &str| enums_by_formatted.get(s).copied();

    // Sequences owned by a column whose default is a `nextval` of exactly that sequence.
    #[allow(clippy::type_complexity)]
    let seq_rows: Vec<(
        i64,
        i16,
        i64,
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        bool,
    )> = sqlx::query_as(
        "SELECT a.attrelid::int8, a.attnum, c.oid::int8, n.nspname::text, c.relname::text, \
                    format_type(s.seqtypid, NULL), s.seqstart, s.seqincrement, s.seqmin, \
                    s.seqmax, s.seqcache::int8, s.seqcycle \
             FROM pg_depend d \
             JOIN pg_class c ON c.oid = d.objid AND c.relkind = 'S' \
             JOIN pg_sequence s ON s.seqrelid = c.oid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid \
             JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum \
             WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass \
               AND d.deptype = 'a' AND d.refobjsubid > 0 AND d.refobjid::int8 = ANY($1) \
               AND a.attidentity = '' AND a.attgenerated = '' \
               AND EXISTS (SELECT 1 FROM pg_depend dd \
                           WHERE dd.classid = 'pg_attrdef'::regclass AND dd.objid = ad.oid \
                             AND dd.refclassid = 'pg_class'::regclass AND dd.refobjid = c.oid) \
               AND NOT EXISTS (SELECT 1 FROM pg_depend e \
                               WHERE e.classid = 'pg_class'::regclass AND e.objid = c.oid \
                                 AND e.deptype = 'e') \
             ORDER BY a.attrelid, a.attnum, c.oid",
    )
    .bind(&table_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let mut owned_sequences: BTreeMap<(i64, i16), (i64, Value)> = BTreeMap::new();
    for (table_oid, attnum, seq_oid, schema, name, ty, start, increment, min, max, cache, cycle) in
        seq_rows
    {
        let value = sequence::to_value(&sequence::Catalog {
            schema: &schema,
            name: &name,
            ty: &ty,
            start,
            increment,
            min,
            max,
            cache,
            cycle,
        });
        owned_sequences
            .entry((table_oid, attnum))
            .or_insert((seq_oid, value));
    }
    let mut captured_sequences: BTreeSet<i64> = BTreeSet::new();

    let mut field_ids: BTreeMap<(i64, i16), Id> = BTreeMap::new();
    for (table_oid, attnum, name, formatted, not_null, default, identity, generated, comment) in
        rows
    {
        let entity = entities
            .get_mut(&table_oid)
            .expect("column of captured table");
        let qualified = format!("{}.{name}", ctx.refs[&entity.id].qualified_name);
        let id = ctx.column_id(table_oid, attnum, qualified);
        let mapped = map_type(&formatted, &enum_lookup);
        let mut data = match mapped.extension {
            Some(Value::Object(o)) => o,
            _ => Map::new(),
        };
        match identity.as_str() {
            "a" => {
                data.insert("identity".into(), json!("always"));
            }
            "d" => {
                data.insert("identity".into(), json!("by_default"));
            }
            _ => {}
        }
        if default
            .as_deref()
            .is_some_and(|d| sequence::nextval_target(d).is_some())
            && let Some((seq_oid, value)) = owned_sequences.remove(&(table_oid, attnum))
        {
            data.insert("sequence".into(), value);
            captured_sequences.insert(seq_oid);
        }
        let mut default = default;
        if !generated.is_empty()
            && let Some(g) = default.take()
        {
            data.insert("generated".into(), json!(g));
        }
        field_ids.insert((table_oid, attnum), id);
        entity.fields.push(Field {
            optional: false,
            sensitive: false,
            id,
            name,
            ty: mapped.ty,
            nullable: !not_null,
            default: default.map(expr),
            comment,
            children: vec![],
            meta: Meta::default(),
            extensions: postgres_ext(data),
        });
    }

    // Constraints.
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        i64,
        i64,
        String,
        String,
        Vec<i16>,
        i64,
        Vec<i16>,
        String,
        String,
        bool,
        bool,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT con.oid::int8, con.conrelid::int8, con.conname::text, con.contype::text, \
                    COALESCE(con.conkey, '{}'), con.confrelid::int8, COALESCE(con.confkey, '{}'), \
                    con.confupdtype::text, con.confdeltype::text, con.condeferrable, \
                    con.condeferred, \
                    CASE WHEN con.contype = 'c' THEN pg_get_expr(con.conbin, con.conrelid) END \
             FROM pg_constraint con \
             WHERE con.conrelid::int8 = ANY($1) AND con.contype IN ('p', 'u', 'f', 'c', 'x') \
             ORDER BY con.conrelid, con.contype, con.conname",
    )
    .bind(&table_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    let table_by_oid: BTreeMap<i64, Id> = entities.iter().map(|(o, e)| (*o, e.id)).collect();
    for (
        con_oid,
        table_oid,
        name,
        kind,
        key,
        ref_oid,
        ref_key,
        on_update,
        on_delete,
        deferrable,
        deferred,
        check,
    ) in rows
    {
        let entity = entities
            .get_mut(&table_oid)
            .expect("constraint of captured table");
        let qualified = format!("{}.{name}", ctx.refs[&entity.id].qualified_name);
        let mut data = Map::new();
        if deferrable {
            data.insert("deferrable".into(), json!(true));
            data.insert("initially_deferred".into(), json!(deferred));
        }
        let key_fields: Vec<Id> = key.iter().map(|n| field_ids[&(table_oid, *n)]).collect();
        match kind.as_str() {
            "p" | "u" => {
                let k = Key {
                    id: ctx.id(con_oid, qualified),
                    name: Some(name),
                    name_generated: false,
                    fields: key_fields,
                    extensions: postgres_ext(data),
                };
                if kind == "p" {
                    entity.primary_key = Some(k);
                } else {
                    entity.unique_keys.push(k);
                }
            }
            "f" => match table_by_oid.get(&ref_oid) {
                Some(target) => {
                    let target_fields = ref_key.iter().map(|n| field_ids[&(ref_oid, *n)]).collect();
                    entity.foreign_keys.push(ForeignKey {
                        meta: Default::default(),
                        id: ctx.id(con_oid, qualified),
                        name,
                        name_generated: false,
                        fields: key_fields,
                        target_entity: *target,
                        target_fields,
                        on_delete: ref_action(&on_delete),
                        on_update: ref_action(&on_update),
                        extensions: postgres_ext(data),
                    });
                }
                None => {
                    let target: (String, String, Vec<String>) = sqlx::query_as(
                        "SELECT n.nspname::text, c.relname::text, \
                                ARRAY(SELECT a.attname::text \
                                      FROM unnest($2::int2[]) WITH ORDINALITY u(num, ord) \
                                      JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = u.num \
                                      ORDER BY u.ord) \
                         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE c.oid = $1::int8::oid",
                    )
                    .bind(ref_oid)
                    .bind(&ref_key)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(query_err)?;
                    ctx.external.push(ExternalForeignKey {
                        owner: entity.id,
                        foreign_key: ForeignKey {
                            meta: Default::default(),
                            id: ctx.ids.next_id(),
                            name,
                            name_generated: false,
                            fields: key_fields,
                            target_entity: entity.id,
                            target_fields: vec![],
                            on_delete: ref_action(&on_delete),
                            on_update: ref_action(&on_update),
                            extensions: postgres_ext(data),
                        },
                        target_namespace: target.0,
                        target_entity: target.1,
                        target_fields: target.2,
                    });
                    let fk_id = ctx.external.last().expect("just pushed").foreign_key.id;
                    ctx.refs.insert(
                        fk_id,
                        CatalogRef {
                            oid: oid(con_oid),
                            qualified_name: qualified,
                            attnum: None,
                        },
                    );
                }
            },
            "c" => entity.checks.push(Check {
                id: ctx.id(con_oid, qualified),
                name,
                name_generated: false,
                expr: expr(check.expect("check constraints have an expression")),
                extensions: postgres_ext(data),
            }),
            _ => {
                let ns = entity.namespace;
                ctx.gap(ns, "exclusion constraint", &qualified);
            }
        }
    }

    // Indexes that do not belong to a constraint.
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        i64,
        i64,
        String,
        bool,
        i16,
        Vec<i16>,
        Vec<String>,
        Option<String>,
        String,
        String,
    )> = sqlx::query_as(
        "SELECT i.indexrelid::int8, i.indrelid::int8, ic.relname::text, i.indisunique, \
                    i.indnkeyatts, string_to_array(i.indkey::text, ' ')::int2[], \
                    ARRAY(SELECT pg_get_indexdef(i.indexrelid, k, false) \
                          FROM generate_series(1, i.indnatts::int4) k ORDER BY k), \
                    pg_get_expr(i.indpred, i.indrelid), am.amname::text, \
                    pg_get_indexdef(i.indexrelid) \
             FROM pg_index i \
             JOIN pg_class ic ON ic.oid = i.indexrelid \
             JOIN pg_am am ON am.oid = ic.relam \
             WHERE i.indrelid::int8 = ANY($1) \
               AND NOT EXISTS (SELECT 1 FROM pg_constraint c \
                               WHERE c.conindid = i.indexrelid AND c.conrelid = i.indrelid \
                                 AND c.contype IN ('p', 'u', 'x')) \
             ORDER BY i.indrelid, ic.relname",
    )
    .bind(&table_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    for (index_oid, table_oid, name, unique, nkey, indkey, coldefs, pred, method, definition) in
        rows
    {
        let entity = entities
            .get_mut(&table_oid)
            .expect("index of captured table");
        let qualified = format!("{}.{name}", ctx.refs[&entity.id].qualified_name);
        let nkey = usize::try_from(nkey).expect("non-negative");
        let mut parts = Vec::new();
        let mut include = Vec::new();
        for (pos, (attnum, def)) in indkey.iter().zip(coldefs).enumerate() {
            if pos >= nkey {
                include.push(def);
            } else if *attnum > 0 {
                parts.push(IndexPart::Field(field_ids[&(table_oid, *attnum)]));
            } else {
                parts.push(IndexPart::Expr(expr(def)));
            }
        }
        let mut data = Map::new();
        data.insert("method".into(), json!(method));
        data.insert("definition".into(), json!(definition));
        if !include.is_empty() {
            data.insert("include".into(), json!(include));
        }
        entity.indexes.push(Index {
            id: ctx.id(index_oid, qualified),
            name,
            name_generated: false,
            unique,
            parts,
            predicate: pred.map(expr),
            extensions: postgres_ext(data),
        });
    }

    // Gaps: objects the model does not capture.
    let gap_queries: [(&str, &'static str); 7] = [
        (
            "view",
            concat!(
                "SELECT c.relnamespace::int8, c.relname::text FROM pg_class c \
                 WHERE c.relnamespace::int8 = ANY($1) AND c.relkind = 'v'",
                not_ext!("pg_class", "c")
            ),
        ),
        (
            "materialized view",
            concat!(
                "SELECT c.relnamespace::int8, c.relname::text FROM pg_class c \
                 WHERE c.relnamespace::int8 = ANY($1) AND c.relkind = 'm'",
                not_ext!("pg_class", "c")
            ),
        ),
        (
            "function",
            concat!(
                "SELECT p.pronamespace::int8, \
                        p.proname::text || '(' || pg_get_function_identity_arguments(p.oid) || ')' \
                 FROM pg_proc p \
                 WHERE p.pronamespace::int8 = ANY($1) AND p.prokind IN ('f', 'a', 'w')",
                not_ext!("pg_proc", "p")
            ),
        ),
        (
            "procedure",
            concat!(
                "SELECT p.pronamespace::int8, \
                        p.proname::text || '(' || pg_get_function_identity_arguments(p.oid) || ')' \
                 FROM pg_proc p \
                 WHERE p.pronamespace::int8 = ANY($1) AND p.prokind = 'p'",
                not_ext!("pg_proc", "p")
            ),
        ),
        (
            "trigger",
            "SELECT c.relnamespace::int8, c.relname::text || '.' || t.tgname::text \
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
             WHERE c.relnamespace::int8 = ANY($1) AND NOT t.tgisinternal",
        ),
        (
            "policy",
            "SELECT c.relnamespace::int8, c.relname::text || '.' || p.polname::text \
             FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
             WHERE c.relnamespace::int8 = ANY($1)",
        ),
        (
            "row level security on table",
            "SELECT c.relnamespace::int8, c.relname::text FROM pg_class c \
             WHERE c.relnamespace::int8 = ANY($1) AND c.relkind IN ('r', 'p') AND c.relrowsecurity",
        ),
    ];
    for (kind, sql) in gap_queries {
        let rows: Vec<(i64, String)> = sqlx::query_as(sql)
            .bind(&ns_oids)
            .fetch_all(&mut *tx)
            .await
            .map_err(query_err)?;
        for (ns_oid, name) in rows {
            let (ns_id, ns_name) = ns_by_oid[&ns_oid].clone();
            ctx.gap(ns_id, kind, &format!("{ns_name}.{name}"));
        }
    }
    // Sequences of identity columns are part of the column; owned sequences that are not the
    // `nextval` default of their column and sequences without an owner are not captured.
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(concat!(
        "SELECT c.oid::int8, c.relnamespace::int8, c.relname::text FROM pg_class c \
         WHERE c.relnamespace::int8 = ANY($1) AND c.relkind = 'S' \
           AND NOT EXISTS (SELECT 1 FROM pg_depend d \
                           WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid \
                             AND d.refclassid = 'pg_class'::regclass \
                             AND d.refobjsubid > 0 AND d.deptype = 'i')",
        not_ext!("pg_class", "c"),
        " ORDER BY c.relnamespace, c.relname"
    ))
    .bind(&ns_oids)
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    for (seq_oid, ns_oid, name) in rows {
        if !captured_sequences.contains(&seq_oid) {
            let (ns_id, ns_name) = ns_by_oid[&ns_oid].clone();
            ctx.gap(ns_id, "sequence", &format!("{ns_name}.{name}"));
        }
    }
    let type_gaps: [(&str, &'static str); 3] = [
        (
            "domain",
            concat!(
                "SELECT t.typnamespace::int8, t.typname::text FROM pg_type t \
                 WHERE t.typnamespace::int8 = ANY($1) AND t.typtype = 'd'",
                not_ext!("pg_type", "t")
            ),
        ),
        (
            "composite type",
            concat!(
                "SELECT t.typnamespace::int8, t.typname::text FROM pg_type t \
                 JOIN pg_class c ON c.oid = t.typrelid \
                 WHERE t.typnamespace::int8 = ANY($1) AND t.typtype = 'c' AND c.relkind = 'c'",
                not_ext!("pg_type", "t")
            ),
        ),
        (
            "range type",
            concat!(
                "SELECT t.typnamespace::int8, t.typname::text FROM pg_type t \
                 WHERE t.typnamespace::int8 = ANY($1) AND t.typtype = 'r'",
                not_ext!("pg_type", "t")
            ),
        ),
    ];
    for (kind, sql) in type_gaps {
        let rows: Vec<(i64, String)> = sqlx::query_as(sql)
            .bind(&ns_oids)
            .fetch_all(&mut *tx)
            .await
            .map_err(query_err)?;
        for (ns_oid, name) in rows {
            let (ns_id, ns_name) = ns_by_oid[&ns_oid].clone();
            ctx.gap(ns_id, kind, &format!("{ns_name}.{name}"));
        }
    }
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT e.extname::text, e.extnamespace::int8 FROM pg_extension e \
         WHERE e.extname <> 'plpgsql' ORDER BY e.extname",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(query_err)?;
    for (name, ns_oid) in rows {
        let mut d = Diagnostic::new(
            GAP_RULE,
            Severity::Warning,
            format!("extension {name} is not captured"),
        );
        d.target = ns_by_oid.get(&ns_oid).map(|(id, _)| *id);
        ctx.diagnostics.push(d);
    }

    tx.rollback().await.map_err(query_err)?;

    project.entities = entities.into_values().collect();
    project.canonicalize();
    Ok(Introspection {
        project,
        diagnostics: ctx.diagnostics,
        catalog_refs: ctx.refs,
        external_foreign_keys: ctx.external,
    })
}
