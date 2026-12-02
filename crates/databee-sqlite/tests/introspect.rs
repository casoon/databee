//! Introspection of the `shop` fixture and of the gaps.

#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;

use std::collections::BTreeSet;

use databee_adapter::{
    Capability, DatabaseAdapter, IntrospectOptions, Introspection, SchemaIntrospector, Support,
};
use databee_model::{Entity, Field, IndexPart, IntBits, LogicalType, Project, RefAction};
use databee_sqlite::{SqliteAdapter, SqliteIntrospector};
use serde_json::Value;

async fn pull(db: &sqlite::TestDb) -> Introspection {
    SqliteIntrospector::connect(&db.url)
        .await
        .unwrap()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
}

fn entity<'a>(p: &'a Project, name: &str) -> &'a Entity {
    p.entities.iter().find(|e| e.name == name).unwrap()
}

fn field<'a>(e: &'a Entity, name: &str) -> &'a Field {
    e.fields.iter().find(|f| f.name == name).unwrap()
}

fn ext<'a>(e: &'a databee_model::Extensions, key: &str) -> Option<&'a Value> {
    databee_sqlite::sqlite(e)?.get(key)
}

#[tokio::test]
async fn the_shop_fixture_is_captured() {
    let db = sqlite::TestDb::create("shop");
    db.load_fixture().await;
    let r = pull(&db).await;
    let p = &r.project;
    let mut verified: BTreeSet<Capability> = BTreeSet::new();

    assert_eq!(p.dialect, databee_model::Dialect::Sqlite);
    assert_eq!(p.name, "shop");
    assert!(ext(&p.extensions, "version").is_some());
    assert_eq!(p.namespaces.len(), 1);
    assert_eq!(p.namespaces[0].name, "main");
    verified.insert(Capability::Namespace);
    assert_eq!(p.entities.len(), 6);
    verified.insert(Capability::Table);
    verified.insert(Capability::Column);
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);

    // customer: AUTOINCREMENT, collation, affinities, defaults.
    let customer = entity(p, "customer");
    let id = field(customer, "id");
    assert_eq!(id.ty, LogicalType::Int { bits: IntBits::B64 });
    assert!(!id.nullable);
    assert_eq!(ext(&id.extensions, "autoincrement").unwrap(), true);
    verified.insert(Capability::Identity);
    assert_eq!(customer.primary_key.as_ref().unwrap().fields, [id.id]);
    verified.insert(Capability::PrimaryKey);
    let email = field(customer, "email");
    assert_eq!(ext(&email.extensions, "collation").unwrap(), "NOCASE");
    assert_eq!(ext(&email.extensions, "affinity").unwrap(), "text");
    assert_eq!(customer.unique_keys.len(), 1);
    assert_eq!(customer.unique_keys[0].fields, [email.id]);
    assert!(customer.unique_keys[0].name_generated);
    verified.insert(Capability::UniqueKey);
    assert_eq!(field(customer, "is_active").ty, LogicalType::Bool);
    assert_eq!(
        ext(&field(customer, "is_active").extensions, "affinity").unwrap(),
        "numeric"
    );
    assert_eq!(
        field(customer, "is_active")
            .default
            .as_ref()
            .unwrap()
            .source,
        "1"
    );
    assert_eq!(
        field(customer, "created_at")
            .default
            .as_ref()
            .unwrap()
            .source,
        "CURRENT_TIMESTAMP"
    );
    verified.insert(Capability::Default);
    assert_eq!(
        field(customer, "balance").ty,
        LogicalType::Decimal {
            precision: 12,
            scale: 2
        }
    );
    assert_eq!(
        field(customer, "name").ty,
        LogicalType::Text { max_len: Some(100) }
    );
    assert_eq!(field(customer, "prefs").ty, LogicalType::Json);
    assert_eq!(field(customer, "avatar").ty, LogicalType::Bytes);

    // product: generated columns, named and unnamed checks, named unique key, expression default.
    let product = entity(p, "product");
    let gross = field(product, "gross");
    assert_eq!(ext(&gross.extensions, "generated").unwrap(), "price * 1.19");
    assert_eq!(ext(&gross.extensions, "storage").unwrap(), "stored");
    assert_eq!(
        ext(&field(product, "cents").extensions, "storage").unwrap(),
        "virtual"
    );
    verified.insert(Capability::GeneratedColumn);
    assert_eq!(product.checks.len(), 2);
    let named = product
        .checks
        .iter()
        .find(|c| c.name == "chk_price")
        .unwrap();
    assert!(!named.name_generated);
    assert!(
        product
            .checks
            .iter()
            .any(|c| c.name_generated && c.expr.source == "length(sku) > 2")
    );
    verified.insert(Capability::Check);
    assert_eq!(
        product.unique_keys[0].name.as_deref(),
        Some("uq_product_sku")
    );
    assert!(!product.unique_keys[0].name_generated);
    assert_eq!(
        field(product, "title").default.as_ref().unwrap().source,
        "(lower('Untitled'))"
    );
    assert_eq!(field(product, "price").ty, LogicalType::Native);
    assert_eq!(
        ext(&field(product, "price").extensions, "type").unwrap(),
        "NUMERIC"
    );

    // orders: column foreign key, partial index.
    let orders = entity(p, "orders");
    let fk = &orders.foreign_keys[0];
    assert_eq!(fk.target_entity, customer.id);
    assert_eq!(fk.target_fields, [id.id]);
    assert_eq!(fk.on_delete, RefAction::Cascade);
    assert_eq!(fk.on_update, RefAction::Restrict);
    assert!(fk.name_generated);
    verified.insert(Capability::ForeignKey);
    let open = orders
        .indexes
        .iter()
        .find(|i| i.name == "idx_orders_open")
        .unwrap();
    assert_eq!(open.predicate.as_ref().unwrap().source, "note IS NULL");
    verified.insert(Capability::PartialIndex);
    verified.insert(Capability::Index);

    // customer indexes: collation and direction, expression.
    let by_name = customer
        .indexes
        .iter()
        .find(|i| i.name == "idx_customer_name")
        .unwrap();
    let opts = ext(&by_name.extensions, "parts").unwrap();
    assert_eq!(opts[0]["desc"], true);
    assert_eq!(opts[0]["collation"], "NOCASE");
    let lower = customer
        .indexes
        .iter()
        .find(|i| i.name == "idx_customer_lower")
        .unwrap();
    match &lower.parts[0] {
        IndexPart::Expr(e) => assert_eq!(e.source, "lower(email)"),
        other => panic!("{other:?}"),
    }
    verified.insert(Capability::ExpressionIndex);

    // order_item: WITHOUT ROWID, composite key, named and unnamed foreign keys.
    let item = entity(p, "order_item");
    assert_eq!(ext(&item.extensions, "without_rowid").unwrap(), true);
    assert_eq!(item.primary_key.as_ref().unwrap().fields.len(), 2);
    assert_eq!(item.foreign_keys.len(), 2);
    let named = item
        .foreign_keys
        .iter()
        .find(|f| f.name == "fk_item_order")
        .unwrap();
    assert!(!named.name_generated);
    assert!(item.foreign_keys.iter().any(|f| f.name_generated));
    assert_eq!(item.unique_keys.len(), 1);
    assert!(!field(item, "order_id").nullable);

    // tag: STRICT.
    let tag = entity(p, "tag");
    assert_eq!(ext(&tag.extensions, "strict").unwrap(), true);
    assert_eq!(
        ext(&field(tag, "any_value").extensions, "type").unwrap(),
        "ANY"
    );
    assert_eq!(field(tag, "weight").ty, LogicalType::Float { bits: 64 });

    // Affinities of loosely declared columns.
    let loose = entity(p, "loose");
    assert_eq!(
        ext(&field(loose, "a").extensions, "affinity").unwrap(),
        "blob"
    );
    assert_eq!(ext(&field(loose, "a").extensions, "type").unwrap(), "");
    assert_eq!(
        ext(&field(loose, "c").extensions, "affinity").unwrap(),
        "numeric"
    );
    assert_eq!(
        ext(&field(loose, "d").extensions, "affinity").unwrap(),
        "integer"
    );
    assert_eq!(
        ext(&field(loose, "e").extensions, "affinity").unwrap(),
        "text"
    );
    assert!(loose.indexes[0].unique);

    let claimed: BTreeSet<Capability> = SqliteAdapter
        .capabilities()
        .into_iter()
        .filter(|(_, s)| *s != Support::None)
        .map(|(c, _)| c)
        .collect();
    assert_eq!(claimed, verified);
}

#[tokio::test]
async fn objects_that_are_not_captured_are_reported() {
    let db = sqlite::TestDb::create("gaps");
    db.run_script(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         CREATE VIEW vw AS SELECT id FROM t;
         CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END;
         CREATE TABLE child (id INTEGER PRIMARY KEY, p INTEGER REFERENCES missing (id));
         CREATE VIRTUAL TABLE docs USING fts5 (body);",
    )
    .await;
    let r = pull(&db).await;
    let messages: Vec<&str> = r.diagnostics.iter().map(|d| d.message.as_str()).collect();
    for expected in ["view", "trigger", "virtual table"] {
        assert!(
            messages.iter().any(|m| m.starts_with(expected)),
            "{expected}: {messages:?}"
        );
    }
    assert!(r.diagnostics.iter().any(|d| d.rule_id == "DB-INT-002"));
    let names: Vec<&str> = r.project.entities.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["child", "t"]);
}

#[tokio::test]
async fn only_the_main_namespace_exists() {
    let db = sqlite::TestDb::create("ns");
    db.run_script("CREATE TABLE t (id INTEGER PRIMARY KEY);")
        .await;
    let i = SqliteIntrospector::connect(&db.url).await.unwrap();
    assert!(
        i.introspect(&IntrospectOptions {
            namespaces: Some(vec!["main".into()])
        })
        .await
        .is_ok()
    );
    let err = i
        .introspect(&IntrospectOptions {
            namespaces: Some(vec!["other".into()]),
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("other"));
}
