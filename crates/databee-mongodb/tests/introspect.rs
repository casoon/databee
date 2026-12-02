//! Introspection of the `shop` fixture, of sampling and of the gaps (needs
//! `DATABEE_TEST_MONGODB_URL`; the test is skipped without it).

#[path = "../../../tests/common/mongo.rs"]
mod mongo;

use std::collections::{BTreeMap, BTreeSet};

use databee_adapter::{
    Capability, DatabaseAdapter, IntrospectOptions, Introspection, SchemaIntrospector, Support,
};
use databee_model::{Entity, Field, Id, IndexPart, LogicalType, Origin, Project};
use databee_mongodb::{MongodbAdapter, MongodbIntrospector, SampleMode, Sampling};
use serde_json::{Value, json};

async fn pull(db: &mongo::TestDb, sampling: Sampling) -> Introspection {
    MongodbIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .with_sampling(sampling)
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
}

fn first(size: usize) -> Sampling {
    Sampling {
        size,
        mode: SampleMode::First,
    }
}

fn entity<'a>(p: &'a Project, name: &str) -> &'a Entity {
    p.entities.iter().find(|e| e.name == name).unwrap()
}

fn field<'a>(fields: &'a [Field], name: &str) -> &'a Field {
    fields.iter().find(|f| f.name == name).unwrap()
}

fn ext<'a>(e: &'a databee_model::Extensions, key: &str) -> Option<&'a Value> {
    databee_mongodb::mongodb(e)?.get(key)
}

/// Replaces every model ID by `#n` in order of appearance.
fn redact(v: &mut Value, seen: &mut BTreeMap<String, usize>) {
    match v {
        Value::String(s) if s.parse::<Id>().is_ok() => {
            let n = seen.len() + 1;
            let n = *seen.entry(s.clone()).or_insert(n);
            *s = format!("#{n}");
        }
        Value::Array(a) => a.iter_mut().for_each(|x| redact(x, seen)),
        Value::Object(o) => o.values_mut().for_each(|x| redact(x, seen)),
        _ => {}
    }
}

/// The derived model as JSON without IDs and server-specific values.
fn snapshot(p: &Project) -> Value {
    let mut v = json!({
        "dialect": p.dialect.as_str(),
        "topology": ext(&p.extensions, "topology"),
        "namespaces": p.namespaces,
        "entities": p.entities,
    });
    // Names of the test database vary.
    let ns = p.namespaces[0].name.clone();
    let text = serde_json::to_string(&v).unwrap().replace(&ns, "shop");
    v = serde_json::from_str(&text).unwrap();
    redact(&mut v, &mut BTreeMap::new());
    v
}

#[tokio::test]
async fn the_shop_fixture_is_captured() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let r = pull(&db, first(1000)).await;
    let p = &r.project;
    let mut verified: BTreeSet<Capability> = BTreeSet::new();

    // Project and namespace.
    assert_eq!(p.dialect, databee_model::Dialect::Mongodb);
    let info = databee_mongodb::project_data(p).unwrap();
    assert!(
        info["version"]
            .as_str()
            .unwrap()
            .starts_with(char::is_numeric)
    );
    assert_eq!(info["topology"], "standalone");
    assert_eq!(p.namespaces.len(), 1);
    assert_eq!(p.namespaces[0].name, db.name);
    verified.insert(Capability::Namespace);

    // Collections: views and system collections are not entities.
    let names: Vec<&str> = p.entities.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        ["audit_log", "customers", "orders", "products", "sessions"]
    );
    assert!(
        p.entities
            .iter()
            .all(|e| e.kind == databee_model::EntityKind::Collection)
    );
    verified.insert(Capability::Table);
    let view_gap: Vec<_> = r
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("order_summaries"))
        .collect();
    assert_eq!(view_gap.len(), 1);
    assert_eq!(view_gap[0].rule_id, "DB-INT-001");
    assert!(
        !r.diagnostics
            .iter()
            .any(|d| d.is_error() || d.rule_id == "DB-INT-005"),
        "{:?}",
        r.diagnostics
    );

    // Options of the capped collection.
    let audit = entity(p, "audit_log");
    let options = ext(&audit.extensions, "options").unwrap();
    assert_eq!(options["capped"], true);
    assert_eq!(options["size"], 1048576);
    assert_eq!(audit.fields.len(), 1);

    // customers: heterogeneous, nested, optional vs null.
    let customers = entity(p, "customers");
    assert_eq!(customers.fields[0].name, "_id");
    assert_eq!(
        customers.primary_key.as_ref().unwrap().fields,
        [customers.fields[0].id]
    );
    verified.insert(Capability::PrimaryKey);
    verified.insert(Capability::Column);
    let birthday = field(&customers.fields, "birthday");
    assert!(birthday.optional && birthday.nullable);
    assert_eq!(birthday.ty, LogicalType::Timestamp { tz: true });
    let name = field(&customers.fields, "name");
    assert!(!name.optional && !name.nullable && name.meta.origin == Origin::Inferred);
    assert_eq!(
        ext(&name.extensions, "rationale").unwrap(),
        "present in 12/12 sampled documents (whole collection)"
    );
    let points = field(&customers.fields, "loyalty_points");
    assert!(matches!(points.ty, LogicalType::Union { .. }));
    let address = field(&customers.fields, "address");
    assert_eq!(address.ty, LogicalType::Object);
    assert!(field(&address.children, "country").optional);
    assert!(matches!(
        field(&customers.fields, "addresses").ty,
        LogicalType::Array { .. }
    ));

    // products: the validator declares fields.
    let products = entity(p, "products");
    let sku = field(&products.fields, "sku");
    assert_eq!(sku.meta.origin, Origin::Declared);
    assert!(!sku.optional);
    assert_eq!(sku.comment.as_deref(), Some("stock keeping unit"));
    let price = field(&products.fields, "price");
    assert_eq!(price.meta.origin, Origin::Declared);
    assert!(matches!(&price.ty, LogicalType::Union { variants } if variants.len() == 3));
    assert_eq!(
        ext(&products.extensions, "validation_level").unwrap(),
        "moderate"
    );
    assert!(ext(&products.extensions, "validator").unwrap()["$jsonSchema"].is_object());
    assert_eq!(
        field(&products.fields, "description").meta.origin,
        Origin::Inferred
    );

    // Indexes.
    let email = customers
        .indexes
        .iter()
        .find(|i| i.name == "email_unique")
        .unwrap();
    assert!(email.unique);
    assert_eq!(
        email.parts,
        [IndexPart::Field(field(&customers.fields, "email").id)]
    );
    let compound = customers
        .indexes
        .iter()
        .find(|i| i.name == "status_created")
        .unwrap();
    assert_eq!(compound.parts.len(), 2);
    assert_eq!(
        ext(&compound.extensions, "keys").unwrap(),
        &json!([["status", 1], ["created_at", -1]])
    );
    let sparse = customers
        .indexes
        .iter()
        .find(|i| i.name == "phone_sparse")
        .unwrap();
    assert_eq!(ext(&sparse.extensions, "sparse").unwrap(), true);
    assert_eq!(
        customers.indexes.len(),
        3,
        "the _id index is the primary key"
    );
    let sessions = entity(p, "sessions");
    let ttl = sessions
        .indexes
        .iter()
        .find(|i| i.name == "created_ttl")
        .unwrap();
    assert_eq!(ext(&ttl.extensions, "ttl_seconds").unwrap(), 3600);
    let text = products
        .indexes
        .iter()
        .find(|i| i.name == "name_description_text")
        .unwrap();
    assert_eq!(ext(&text.extensions, "kind").unwrap(), "text");
    assert_eq!(text.parts.len(), 2);
    assert_eq!(
        ext(&text.extensions, "text").unwrap()["weights"],
        json!({"description": 1, "name": 5})
    );
    let orders = entity(p, "orders");
    let partial = orders
        .indexes
        .iter()
        .find(|i| i.name == "paid_total")
        .unwrap();
    assert_eq!(
        partial.predicate.as_ref().unwrap().source,
        r#"{"status":"paid"}"#
    );
    verified.insert(Capability::Index);
    verified.insert(Capability::FulltextIndex);
    verified.insert(Capability::PartialIndex);

    // Inferred references.
    assert_eq!(orders.foreign_keys.len(), 2, "{:?}", orders.foreign_keys);
    let to_customers = orders
        .foreign_keys
        .iter()
        .find(|k| k.name == "ref_orders_customer_id")
        .unwrap();
    assert_eq!(to_customers.target_entity, customers.id);
    assert_eq!(to_customers.meta.origin, Origin::Inferred);
    assert_eq!(to_customers.meta.confidence, Some(1.0));
    assert!(
        ext(&to_customers.extensions, "rationale")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("5 of 5 distinct ObjectId values (100.0 %)")
    );
    let to_products = orders
        .foreign_keys
        .iter()
        .find(|k| k.name == "ref_orders_items_product_id")
        .unwrap();
    assert_eq!(to_products.target_entity, products.id);
    // Customers refer to each other (referred_by), sessions to customers.
    assert!(
        customers
            .foreign_keys
            .iter()
            .any(|k| k.name == "ref_customers_referred_by" && k.target_entity == customers.id)
    );
    assert_eq!(entity(p, "sessions").foreign_keys.len(), 1);
    verified.insert(Capability::ForeignKey);
    verified.insert(Capability::UniqueKey);

    // Nested objects, a union with its types, arrays of objects and optional fields.
    let nested = field(&customers.fields, "address");
    assert!(!nested.children.is_empty());
    verified.insert(Capability::NestedField);
    assert!(
        field(&entity(p, "products").fields, "sku")
            .comment
            .is_some(),
        "the description of a validator property"
    );
    verified.insert(Capability::Comment);
    assert!(matches!(
        field(&customers.fields, "loyalty_points").ty,
        LogicalType::Union { .. }
    ));
    verified.insert(Capability::UnionField);
    assert!(matches!(
        &field(&orders.fields, "items").ty,
        LogicalType::Array { item } if **item == LogicalType::Object
    ));
    verified.insert(Capability::ArrayField);
    assert!(field(&customers.fields, "phone").optional);
    verified.insert(Capability::OptionalField);

    // The matrix claims exactly what the fixture proves.
    let claimed: BTreeSet<Capability> = MongodbAdapter
        .capabilities()
        .into_iter()
        .filter(|(_, s)| *s != Support::None)
        .map(|(c, _)| c)
        .collect();
    assert_eq!(claimed, verified);

    insta::assert_json_snapshot!("shop_model", snapshot(p));
}

#[tokio::test]
async fn a_partial_small_sample_requires_nothing_but_the_id() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let r = pull(&db, first(5)).await;
    let customers = entity(&r.project, "customers");
    let required: Vec<&str> = customers
        .fields
        .iter()
        .filter(|f| !f.optional)
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(required, ["_id"]);
    let name = field(&customers.fields, "name");
    assert!(
        ext(&name.extensions, "rationale")
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with("fewer than 100 and not the whole collection")
    );
    let sample = ext(&customers.extensions, "sample").unwrap();
    assert_eq!(sample["sampled"], 5);
    assert_eq!(sample["whole_collection"], false);
    assert!(
        r.diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-INT-005" && d.message.contains("customers"))
    );
}

#[tokio::test]
async fn first_samples_the_same_documents_every_time_and_random_covers_a_small_collection() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let a = pull(&db, first(1000)).await;
    let b = pull(&db, first(1000)).await;
    assert_eq!(snapshot(&a.project), snapshot(&b.project));
    // A small collection is read whole in random mode as well; only the mode differs.
    let random = pull(
        &db,
        Sampling {
            size: 1000,
            mode: SampleMode::Random,
        },
    )
    .await;
    let mut x = snapshot(&a.project);
    let mut y = snapshot(&random.project);
    for v in [&mut x, &mut y] {
        for e in v["entities"].as_array_mut().unwrap() {
            e["extensions"]["mongodb"]["data"]["sample"]["mode"] = json!("-");
        }
    }
    assert_eq!(x, y);
}

#[tokio::test]
async fn a_database_that_does_not_exist_is_an_error() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let err = MongodbIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions {
            namespaces: Some(vec!["nowhere_at_all".to_owned()]),
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("nowhere_at_all"), "{err}");
}
