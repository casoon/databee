#[path = "../../../tests/common/pg.rs"]
mod pg;

use databee_adapter::{IntrospectOptions, Introspection, SchemaIntrospector};
use databee_model::{Entity, IndexPart, IntBits, LogicalType, TypeKind};
use databee_postgres::PgIntrospector;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;

async fn introspect(db: &pg::TestDb, opts: &IntrospectOptions) -> Introspection {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(db.options())
        .await
        .unwrap();
    let result = PgIntrospector::new(pool.clone())
        .introspect(opts)
        .await
        .unwrap();
    pool.close().await;
    result
}

fn entity<'a>(i: &'a Introspection, name: &str) -> &'a Entity {
    i.project.entities.iter().find(|e| e.name == name).unwrap()
}

fn pg_ext(v: &databee_model::Extensions) -> &serde_json::Value {
    &v.0["postgres"].data
}

#[tokio::test]
async fn reads_the_fixture() {
    let Some(db) = pg::TestDb::create("reads_the_fixture").await else {
        return;
    };
    db.load_fixture().await;
    let i = introspect(&db, &IntrospectOptions::default()).await;
    let p = &i.project;

    assert_eq!(p.namespaces.len(), 1);
    assert_eq!(p.namespaces[0].name, "public");
    assert_eq!(
        p.namespaces[0].comment.as_deref(),
        Some("Default namespace")
    );

    // Enum with values in sort order.
    assert_eq!(p.types.len(), 1);
    let status = &p.types[0];
    assert_eq!(status.name, "order_status");
    assert_eq!(
        status.kind,
        TypeKind::Enum {
            values: ["pending", "paid", "shipped", "cancelled"]
                .map(String::from)
                .to_vec()
        }
    );

    let customer = entity(&i, "customer");
    assert_eq!(customer.comment.as_deref(), Some("People who place orders"));
    let names: Vec<_> = customer.fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["id", "email", "name", "created_at"]);
    let id = &customer.fields[0];
    assert_eq!(id.ty, LogicalType::Int { bits: IntBits::B64 });
    assert!(!id.nullable);
    assert_eq!(id.comment.as_deref(), Some("Surrogate key"));
    assert_eq!(pg_ext(&id.extensions), &json!({"identity": "always"}));
    let email = &customer.fields[1];
    assert_eq!(email.ty, LogicalType::Native);
    assert_eq!(pg_ext(&email.extensions), &json!({"type": "citext"}));
    assert_eq!(
        customer.fields[2].ty,
        LogicalType::Text { max_len: Some(200) }
    );
    let created = &customer.fields[3];
    assert_eq!(created.ty, LogicalType::Timestamp { tz: true });
    let default = created.default.as_ref().unwrap();
    assert_eq!(default.source, "now()");
    assert_eq!(default.canonical.as_deref(), Some("now()"));

    let pk = customer.primary_key.as_ref().unwrap();
    assert_eq!(pk.name.as_deref(), Some("customer_pkey"));
    assert!(!pk.name_generated);
    assert_eq!(pk.fields, [id.id]);
    assert_eq!(customer.unique_keys.len(), 1);
    assert_eq!(customer.unique_keys[0].fields, [email.id]);

    let order = entity(&i, "order");
    let status_field = order.fields.iter().find(|f| f.name == "status").unwrap();
    assert_eq!(status_field.ty, LogicalType::Enum { type_id: status.id });
    assert_eq!(
        status_field.default.as_ref().unwrap().source,
        "'pending'::order_status"
    );
    let total = order.fields.iter().find(|f| f.name == "total").unwrap();
    assert_eq!(
        total.ty,
        LogicalType::Decimal {
            precision: 12,
            scale: 2
        }
    );
    let order_id = &order.fields[0];
    assert_eq!(
        pg_ext(&order_id.extensions),
        &json!({"identity": "by_default"})
    );
    let cents = order
        .fields
        .iter()
        .find(|f| f.name == "total_cents")
        .unwrap();
    assert!(cents.default.is_none());
    assert_eq!(
        pg_ext(&cents.extensions)["generated"],
        "((total * (100)::numeric))::bigint"
    );

    assert_eq!(order.foreign_keys.len(), 1);
    let fk = &order.foreign_keys[0];
    assert_eq!(fk.name, "order_customer_id_fkey");
    assert_eq!(fk.target_entity, customer.id);
    assert_eq!(fk.target_fields, [id.id]);
    assert_eq!(fk.fields, [order.fields[1].id]);
    assert_eq!(fk.on_delete, databee_model::RefAction::Restrict);
    assert_eq!(fk.on_update, databee_model::RefAction::NoAction);
    assert_eq!(order.checks.len(), 1);
    assert_eq!(order.checks[0].name, "order_total_check");
    assert_eq!(order.checks[0].expr.source, "(total >= (0)::numeric)");

    // Indexes: the constraint-backed ones are not listed.
    let names: Vec<_> = order.indexes.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["order_customer_id_idx", "order_open_idx"]);
    let partial = &order.indexes[1];
    assert_eq!(
        partial.predicate.as_ref().unwrap().source,
        "(status = 'pending'::order_status)"
    );
    assert_eq!(partial.parts, [IndexPart::Field(order.fields[1].id)]);
    assert_eq!(pg_ext(&partial.extensions)["method"], "btree");
    assert!(
        pg_ext(&partial.extensions)["definition"]
            .as_str()
            .unwrap()
            .starts_with("CREATE INDEX order_open_idx ON public.\"order\"")
    );
    assert_eq!(customer.indexes.len(), 1);
    match &customer.indexes[0].parts[..] {
        [IndexPart::Expr(e)] => assert_eq!(e.source, "lower((name)::text)"),
        other => panic!("unexpected parts {other:?}"),
    }
}

#[tokio::test]
async fn reports_gaps_with_qualified_names() {
    let Some(db) = pg::TestDb::create("reports_gaps_with_qualified_names").await else {
        return;
    };
    db.load_fixture().await;
    db.run_script(
        "CREATE DOMAIN posint AS integer CHECK (VALUE > 0);
         CREATE TYPE pair AS (a int, b int);
         CREATE TYPE span AS RANGE (subtype = int4);
         CREATE MATERIALIZED VIEW mv AS SELECT 1 AS x;
         CREATE SEQUENCE standalone_seq;
         CREATE TABLE audit (id int, v posint);
         CREATE FUNCTION audit_fn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
         CREATE TRIGGER audit_trg BEFORE INSERT ON audit FOR EACH ROW EXECUTE FUNCTION audit_fn();
         CREATE PROCEDURE noop() LANGUAGE sql AS $$ SELECT 1 $$;
         ALTER TABLE audit ENABLE ROW LEVEL SECURITY;
         CREATE POLICY audit_pol ON audit USING (true);
         CREATE TABLE part (id int, d date) PARTITION BY RANGE (d);
         CREATE TABLE part_2024 PARTITION OF part FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');",
    )
    .await;
    let i = introspect(&db, &IntrospectOptions::default()).await;
    let ns = i.project.namespaces[0].id;
    let messages: Vec<&str> = i
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-INT-001")
        .map(|d| d.message.as_str())
        .collect();
    for expected in [
        "view public.open_orders is not captured",
        "function public.order_count(c bigint) is not captured",
        "materialized view public.mv is not captured",
        "sequence public.standalone_seq is not captured",
        "function public.audit_fn() is not captured",
        "procedure public.noop() is not captured",
        "trigger public.audit.audit_trg is not captured",
        "policy public.audit.audit_pol is not captured",
        "row level security on table public.audit is not captured",
        "domain public.posint is not captured",
        "composite type public.pair is not captured",
        "range type public.span is not captured",
        "partitioned table public.part is not captured",
        "partition public.part_2024 is not captured",
        "extension citext is not captured",
    ] {
        assert!(
            messages.contains(&expected),
            "missing {expected:?} in {messages:#?}"
        );
    }
    // plpgsql is installed everywhere and not reported.
    assert!(
        !messages
            .iter()
            .any(|m| m.contains("plpgsql") && m.starts_with("extension"))
    );
    // Identity sequences and extension members are not reported as gaps.
    assert!(
        !messages
            .iter()
            .any(|m| m.contains("customer_id_seq") || m.contains("citext_"))
    );
    let view = i
        .diagnostics
        .iter()
        .find(|d| d.message.starts_with("view "))
        .unwrap();
    assert_eq!(view.severity, databee_model::Severity::Warning);
    assert_eq!(view.target, Some(ns));
    // Unmappable column types are kept as native, not skipped.
    let audit = entity(&i, "audit");
    assert_eq!(audit.fields[1].name, "v");
    assert_eq!(audit.fields[1].ty, LogicalType::Native);
    assert_eq!(
        pg_ext(&audit.fields[1].extensions),
        &json!({"type": "posint"})
    );
    // The partitioned table and its partition are not entities.
    assert!(
        i.project
            .entities
            .iter()
            .all(|e| !e.name.starts_with("part"))
    );
}

#[tokio::test]
async fn catalog_refs_and_namespace_filter() {
    let Some(db) = pg::TestDb::create("catalog_refs_and_namespace_filter").await else {
        return;
    };
    db.load_fixture().await;
    db.run_script("CREATE SCHEMA other; CREATE TABLE other.t (i int);")
        .await;
    let i = introspect(&db, &IntrospectOptions::default()).await;
    assert_eq!(i.project.namespaces.len(), 2);
    let customer = entity(&i, "customer");
    let r = &i.catalog_refs[&customer.id];
    assert_eq!(r.qualified_name, "public.customer");
    assert!(r.oid > 0);
    assert_eq!(
        i.catalog_refs[&customer.fields[1].id].qualified_name,
        "public.customer.email"
    );
    assert!(
        i.catalog_refs
            .contains_key(&customer.primary_key.as_ref().unwrap().id)
    );

    let only = introspect(
        &db,
        &IntrospectOptions {
            namespaces: Some(vec!["other".into()]),
        },
    )
    .await;
    assert_eq!(only.project.namespaces.len(), 1);
    assert_eq!(only.project.entities.len(), 1);
    assert_eq!(only.project.entities[0].name, "t");
}
