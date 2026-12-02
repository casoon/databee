//! Introspection of the `shop` fixture and of the gaps (needs `DATABEE_TEST_MSSQL_URL`).

#[path = "../../../tests/common/mssql.rs"]
mod mssql;

use std::collections::BTreeSet;

use databee_adapter::{
    Capability, DatabaseAdapter, IntrospectOptions, Introspection, SchemaIntrospector, Support,
};
use databee_model::{Entity, Field, IndexPart, LogicalType, Project, RefAction};
use databee_mssql::{MssqlAdapter, MssqlIntrospector};
use serde_json::{Value, json};

async fn pull(db: &mssql::TestDb) -> Introspection {
    MssqlIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
}

fn entity<'a>(p: &'a Project, schema: &str, name: &str) -> &'a Entity {
    let ns = p.namespaces.iter().find(|n| n.name == schema).unwrap().id;
    p.entities
        .iter()
        .find(|e| e.namespace == ns && e.name == name)
        .unwrap()
}

fn field<'a>(e: &'a Entity, name: &str) -> &'a Field {
    e.fields.iter().find(|f| f.name == name).unwrap()
}

fn ext<'a>(e: &'a databee_model::Extensions, key: &str) -> Option<&'a Value> {
    databee_mssql::mssql(e)?.get(key)
}

#[tokio::test]
async fn the_shop_fixture_is_captured() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("shop_captured", &url).await;
    db.load_fixture().await;
    let r = pull(&db).await;
    let p = &r.project;
    let mut verified: BTreeSet<Capability> = BTreeSet::new();

    // Project: dialect, server settings, schemas.
    assert_eq!(p.dialect, databee_model::Dialect::Mssql);
    assert_eq!(p.name, db.name);
    let info = databee_mssql::mssql(&p.extensions).unwrap();
    assert!(info["version"].as_str().unwrap().starts_with("16."));
    assert!(info["collation"].as_str().is_some());
    assert_eq!(info["compatibility_level"], 160);
    let schemas: Vec<&str> = p.namespaces.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(schemas, ["dbo", "ref", "shop"]);
    assert_eq!(
        p.namespaces[2].comment.as_deref(),
        Some("Tables of the shop")
    );
    verified.insert(Capability::Namespace);
    let tables: Vec<String> = p
        .entities
        .iter()
        .map(|e| {
            let ns = &p
                .namespaces
                .iter()
                .find(|n| n.id == e.namespace)
                .unwrap()
                .name;
            format!("{ns}.{}", e.name)
        })
        .collect();
    assert_eq!(
        tables,
        [
            "ref.country",
            "shop.all_types",
            "shop.category",
            "shop.customer",
            "shop.fact",
            "shop.log_line",
            "shop.order",
            "shop.order_item",
            "shop.product",
            "shop.setting",
            "shop.sync_state",
        ]
    );
    verified.insert(Capability::Table);
    verified.insert(Capability::Column);

    // country: clustered primary key on a binary-collated column; collation of the column.
    let country = entity(p, "ref", "country");
    let code = field(country, "code");
    assert_eq!(code.ty, LogicalType::Text { max_len: Some(2) });
    assert_eq!(ext(&code.extensions, "type").unwrap(), "char(2)");
    assert_eq!(
        ext(&code.extensions, "collation").unwrap(),
        "Latin1_General_100_BIN2"
    );
    let pk = country.primary_key.as_ref().unwrap();
    assert_eq!(pk.name.as_deref(), Some("pk_country"));
    assert!(!pk.name_generated);
    assert!(ext(&pk.extensions, "clustered").is_none());
    verified.insert(Capability::PrimaryKey);

    // customer: identity, nonclustered key, unique constraint, defaults, indexes, comment.
    let customer = entity(p, "shop", "customer");
    let id = field(customer, "id");
    assert_eq!(
        id.ty,
        LogicalType::Int {
            bits: databee_model::IntBits::B64
        }
    );
    assert_eq!(
        ext(&id.extensions, "identity").unwrap(),
        &json!({"seed": 1000, "increment": 5})
    );
    verified.insert(Capability::Identity);
    let pk = customer.primary_key.as_ref().unwrap();
    assert_eq!(ext(&pk.extensions, "clustered").unwrap(), false);
    let email = field(customer, "email");
    assert_eq!(
        ext(&email.extensions, "collation").unwrap(),
        "SQL_Latin1_General_CP1_CS_AS"
    );
    assert_eq!(email.comment.as_deref(), Some("Login, unique with case"));
    verified.insert(Capability::Comment);
    assert_eq!(customer.unique_keys.len(), 1);
    assert_eq!(
        customer.unique_keys[0].name.as_deref(),
        Some("uq_customer_email")
    );
    assert_eq!(customer.unique_keys[0].fields, [email.id]);
    verified.insert(Capability::UniqueKey);
    let country_default = field(customer, "country");
    assert_eq!(country_default.default.as_ref().unwrap().source, "('DE')");
    assert_eq!(
        ext(&country_default.extensions, "default_name").unwrap(),
        "df_customer_country"
    );
    let active = field(customer, "is_active");
    assert_eq!(active.ty, LogicalType::Bool);
    assert_eq!(active.default.as_ref().unwrap().source, "((1))");
    assert!(
        ext(&active.extensions, "default_name").is_none(),
        "system-named defaults stay unnamed"
    );
    assert_eq!(
        field(customer, "created_at")
            .default
            .as_ref()
            .unwrap()
            .source,
        "(sysutcdatetime())"
    );
    assert_eq!(
        field(customer, "created_at").ty,
        LogicalType::Timestamp { tz: false }
    );
    assert_eq!(
        ext(&field(customer, "created_at").extensions, "type").unwrap(),
        "datetime2(3)"
    );
    verified.insert(Capability::Default);
    assert_eq!(customer.indexes.len(), 2);
    let created = customer
        .indexes
        .iter()
        .find(|i| i.name == "ix_customer_created")
        .unwrap();
    assert_eq!(ext(&created.extensions, "clustered").unwrap(), true);
    assert_eq!(
        ext(&created.extensions, "parts").unwrap(),
        &json!([{"desc": true}])
    );
    let display = customer
        .indexes
        .iter()
        .find(|i| i.name == "ux_customer_display")
        .unwrap();
    assert!(display.unique);
    assert_eq!(
        display.predicate.as_ref().unwrap().source,
        "[display_name] IS NOT NULL"
    );
    verified.insert(Capability::Index);
    verified.insert(Capability::PartialIndex);
    let fk = &customer.foreign_keys[0];
    assert_eq!(fk.name, "fk_customer_country");
    assert_eq!(fk.on_update, RefAction::Cascade);
    assert_eq!(fk.on_delete, RefAction::NoAction);
    assert_eq!(fk.target_entity, country.id);
    assert_eq!(fk.target_fields, [code.id]);

    // product: computed columns, filtered/included index, checks, tinyint, SET NULL.
    let product = entity(p, "shop", "product");
    let gross = field(product, "gross");
    assert_eq!(
        ext(&gross.extensions, "generated").unwrap(),
        "CONVERT([decimal](10,2),[price]*(1.19))"
    );
    assert_eq!(ext(&gross.extensions, "storage").unwrap(), "stored");
    let cents = field(product, "price_cents");
    assert_eq!(ext(&cents.extensions, "storage").unwrap(), "virtual");
    verified.insert(Capability::GeneratedColumn);
    assert_eq!(
        ext(&field(product, "rank_no").extensions, "type").unwrap(),
        "tinyint"
    );
    let by_category = product
        .indexes
        .iter()
        .find(|i| i.name == "ix_product_category")
        .unwrap();
    assert_eq!(by_category.parts.len(), 2);
    assert!(matches!(by_category.parts[0], IndexPart::Field(_)));
    assert_eq!(
        ext(&by_category.extensions, "include").unwrap(),
        &json!(["title", "stock"])
    );
    let mut checks: Vec<(&str, &str)> = product
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.expr.source.as_str()))
        .collect();
    checks.sort();
    assert_eq!(
        checks,
        [
            ("chk_product_price", "[price]>=(0)"),
            ("chk_product_sku", "len([sku])>(2)")
        ]
    );
    verified.insert(Capability::Check);
    assert_eq!(product.foreign_keys[0].on_delete, RefAction::SetNull);
    verified.insert(Capability::ForeignKey);

    // order: reserved name, datetimeoffset(3), filtered index.
    let order = entity(p, "shop", "order");
    assert_eq!(
        field(order, "placed_at").ty,
        LogicalType::Timestamp { tz: true }
    );
    assert_eq!(
        ext(&field(order, "placed_at").extensions, "type").unwrap(),
        "datetimeoffset(3)"
    );
    assert_eq!(order.foreign_keys[0].on_delete, RefAction::Cascade);
    let open = order
        .indexes
        .iter()
        .find(|i| i.name == "ix_order_open")
        .unwrap();
    assert_eq!(
        open.predicate.as_ref().unwrap().source,
        "[status]<>'shipped'"
    );

    // order_item: composite key.
    let item = entity(p, "shop", "order_item");
    assert_eq!(item.primary_key.as_ref().unwrap().fields.len(), 2);

    // Native types.
    let all = entity(p, "shop", "all_types");
    for (name, ty) in [
        ("c_hierarchyid", "hierarchyid"),
        ("c_variant", "sql_variant"),
        ("c_geometry", "geometry"),
        ("c_geography", "geography"),
        ("c_xml", "xml"),
    ] {
        let f = field(all, name);
        assert_eq!(f.ty, LogicalType::Native, "{name}");
        assert_eq!(ext(&f.extensions, "type").unwrap(), ty, "{name}");
    }
    assert_eq!(
        ext(
            &field(entity(p, "shop", "sync_state"), "token").extensions,
            "type"
        )
        .unwrap(),
        "rowversion"
    );
    assert_eq!(field(all, "c_uniqueidentifier").ty, LogicalType::Uuid);
    assert_eq!(field(all, "c_bit").ty, LogicalType::Bool);
    assert_eq!(
        field(all, "c_decimal").ty,
        LogicalType::Decimal {
            precision: 18,
            scale: 4
        }
    );
    assert_eq!(
        field(all, "c_money").ty,
        LogicalType::Decimal {
            precision: 19,
            scale: 4
        }
    );
    assert_eq!(
        ext(&field(all, "c_numeric").extensions, "type").unwrap(),
        "numeric(9,2)"
    );
    assert_eq!(field(all, "c_real").ty, LogicalType::Float { bits: 32 });
    assert_eq!(field(all, "c_float").ty, LogicalType::Float { bits: 64 });
    assert_eq!(
        field(all, "c_nvarchar_max").ty,
        LogicalType::Text { max_len: None }
    );
    assert_eq!(
        ext(&field(all, "c_varchar_max").extensions, "type").unwrap(),
        "varchar(max)"
    );
    assert_eq!(
        ext(&field(all, "c_text").extensions, "type").unwrap(),
        "text"
    );
    assert_eq!(
        ext(&field(all, "c_binary").extensions, "type").unwrap(),
        "binary(4)"
    );
    assert_eq!(field(all, "c_varbinary_max").ty, LogicalType::Bytes);
    assert_eq!(
        ext(&field(all, "c_time").extensions, "type").unwrap(),
        "time(3)"
    );
    assert_eq!(
        ext(&field(all, "c_datetime").extensions, "type").unwrap(),
        "datetime"
    );
    assert_eq!(
        ext(&field(all, "c_smalldatetime").extensions, "type").unwrap(),
        "smalldatetime"
    );
    assert_eq!(
        field(all, "c_datetimeoffset").ty,
        LogicalType::Timestamp { tz: true }
    );
    assert_eq!(entity(p, "shop", "log_line").primary_key, None);

    // Every claimed capability is verified, and nothing else is claimed.
    let claimed: BTreeSet<Capability> = MssqlAdapter
        .capabilities()
        .into_iter()
        .filter(|(_, s)| matches!(s, Support::Full | Support::Partial { .. }))
        .map(|(c, _)| c)
        .collect();
    assert_eq!(claimed, verified);
}

#[tokio::test]
async fn objects_that_are_not_captured_are_reported() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("shop_gaps", &url).await;
    db.load_fixture().await;
    let r = pull(&db).await;
    let mut gaps: Vec<String> = r.diagnostics.iter().map(|d| d.message.clone()).collect();
    assert!(r.diagnostics.iter().all(|d| d.rule_id == "DB-INT-001"));
    gaps.sort();
    let expected = [
        "assembly",
        "columnstore index shop.fact.ncci_fact",
        "function shop.fn_line_total",
        "grants of principal shop_app",
        "grants of principal shop_reader",
        "database role shop_reader",
        "database user shop_app",
        "history table shop.price_history",
        "partition scheme ps_year",
        "partitioned table shop.event_log",
        "procedure shop.usp_recent_orders",
        "sequence shop.seq_invoice",
        "synonym shop.syn_customer",
        "system-versioned table shop.price",
        "trigger shop.order.tr_order_touch",
        "user-defined type shop.email_address",
        "view shop.v_open_orders",
    ];
    let mut expected: Vec<String> = expected
        .iter()
        .filter(|g| **g != "assembly")
        .map(|g| format!("{g} is not captured"))
        .collect();
    expected.sort();
    assert_eq!(gaps, expected);
}

#[tokio::test]
async fn schemas_can_be_selected() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("shop_select", &url).await;
    db.load_fixture().await;
    let r = MssqlIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions {
            namespaces: Some(vec!["shop".into()]),
        })
        .await
        .unwrap();
    assert_eq!(r.project.namespaces.len(), 1);
    // The foreign key to ref.country points outside the selection.
    assert_eq!(r.external_foreign_keys.len(), 1);
    assert_eq!(r.external_foreign_keys[0].target_namespace, "ref");
    let missing = MssqlIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions {
            namespaces: Some(vec!["nope".into()]),
        })
        .await;
    assert!(missing.is_err());
}

#[tokio::test]
async fn a_wrong_password_is_reported_without_the_password() {
    let Some(url) = mssql::server() else { return };
    let bad = databee_mssql::parse_url(&url, Some("Not_The_Password_9")).unwrap();
    let wrong = format!(
        "mssql://{}:{}@{}:{}/master?trust_server_certificate=true",
        bad.user, bad.password, bad.host, bad.port
    );
    let err = MssqlIntrospector::connect(&wrong, None)
        .await
        .err()
        .unwrap();
    assert!(!err.to_string().contains("Not_The_Password_9"), "{err}");
}
