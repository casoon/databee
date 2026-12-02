//! Structure inference without a server: the `shop` documents, the required-field rule and
//! the model assembly.

mod common;

use std::collections::BTreeMap;

use databee_model::{Entity, Field, Id, IdGen, IndexPart, LogicalType, Origin, Project, SeqIdGen};
use databee_mongodb::{
    CollectionInput, CollectionKind, DatabaseInput, IndexSpec, ObjStats, ReferenceHits, References,
    Sample, SampleMode, ServerInfo, Val, build, reference_candidates,
};
use serde_json::{Map, Value, json};

use common::{CUSTOMERS, ORDERS, PRODUCTS, SESSIONS, stats};

fn collection(name: &str, ndjson: &str, requested: usize, whole: bool) -> CollectionInput {
    let (stats, n) = stats(ndjson);
    CollectionInput {
        name: name.into(),
        kind: CollectionKind::Collection,
        options: Map::new(),
        validator: None,
        validation_level: None,
        validation_action: None,
        indexes: Vec::new(),
        sample: Sample {
            requested,
            mode: SampleMode::First,
            sampled: n,
            whole,
            stats,
        },
        sharded: false,
    }
}

fn model(collections: Vec<CollectionInput>, references: &References) -> Project {
    let server = ServerInfo {
        version: "7.0.0".into(),
        topology: "standalone".into(),
    };
    let db = DatabaseInput {
        name: "shop".into(),
        collections,
        views: vec![],
    };
    build(
        "shop",
        &server,
        &[db],
        references,
        &mut SeqIdGen::new() as &mut dyn IdGen,
    )
    .project
}

fn entity<'a>(p: &'a Project, name: &str) -> &'a Entity {
    p.entities.iter().find(|e| e.name == name).unwrap()
}

fn field<'a>(fields: &'a [Field], name: &str) -> &'a Field {
    fields.iter().find(|f| f.name == name).unwrap()
}

fn ext<'a>(f: &'a Field, key: &str) -> &'a Value {
    &databee_mongodb::mongodb(&f.extensions).unwrap()[key]
}

/// A collection of `n` documents; each has `a` (always), `b` (every 2nd) and `c` (always).
fn synthetic(n: usize) -> ObjStats {
    let mut s = ObjStats::default();
    for i in 0..n {
        let mut doc = vec![
            ("_id".to_owned(), Val::Int32),
            ("a".to_owned(), Val::String),
        ];
        if i % 2 == 0 {
            doc.push(("b".to_owned(), Val::String));
        }
        doc.push(("c".to_owned(), if i == 0 { Val::Null } else { Val::Int32 }));
        s.add(&doc);
    }
    s
}

fn synthetic_collection(n: usize, requested: usize, whole: bool) -> CollectionInput {
    let mut c = collection("t", "", requested, whole);
    c.sample.stats = synthetic(n);
    c.sample.sampled = n as u64;
    c
}

#[test]
fn a_heterogeneous_sample_creates_no_unjustified_required_rule() {
    // 150 of 400 documents sampled: `a` and `c` are in every sampled document, `b` in half.
    let p = model(
        vec![synthetic_collection(150, 150, false)],
        &References::new(),
    );
    let e = entity(&p, "t");
    let a = field(&e.fields, "a");
    assert!(!a.optional && a.meta.origin == Origin::Inferred);
    assert_eq!(ext(a, "requirement"), "inferred");
    assert_eq!(ext(a, "rationale"), "present in 150/150 sampled documents");
    let b = field(&e.fields, "b");
    assert!(b.optional, "present in half of the documents");
    assert_eq!(ext(b, "rationale"), "present in 75/150 sampled documents");
    // `c` is null in one document: always present, but nullable.
    let c = field(&e.fields, "c");
    assert!(!c.optional && c.nullable);
    assert_eq!(
        c.ty,
        LogicalType::Int {
            bits: databee_model::IntBits::B32
        }
    );
}

#[test]
fn a_small_partial_sample_makes_nothing_required() {
    // 60 of 1000 documents: everything is present everywhere, which proves too little.
    let p = model(
        vec![synthetic_collection(60, 60, false)],
        &References::new(),
    );
    let e = entity(&p, "t");
    let a = field(&e.fields, "a");
    assert!(a.optional);
    assert_eq!(ext(a, "requirement"), "optional");
    assert!(
        ext(a, "rationale")
            .as_str()
            .unwrap()
            .contains("fewer than 100 and not the whole collection")
    );
    // Only `_id` is required.
    let required: Vec<&str> = e
        .fields
        .iter()
        .filter(|f| !f.optional)
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(required, ["_id"]);
}

#[test]
fn a_small_whole_collection_is_enough_to_require() {
    let p = model(
        vec![synthetic_collection(60, 1000, true)],
        &References::new(),
    );
    let a = field(&entity(&p, "t").fields, "a");
    assert!(!a.optional);
    assert_eq!(
        ext(a, "rationale"),
        "present in 60/60 sampled documents (whole collection)"
    );
    assert_eq!(a.meta.confidence, Some(1.0));
}

#[test]
fn absent_and_null_are_different_things() {
    let p = model(
        vec![collection("customers", CUSTOMERS, 1000, true)],
        &References::new(),
    );
    let e = entity(&p, "customers");
    // `birthday` is a date, `null` (nullable) or missing (optional).
    let birthday = field(&e.fields, "birthday");
    assert!(birthday.optional && birthday.nullable);
    assert_eq!(birthday.ty, LogicalType::Timestamp { tz: true });
    // `phone` is a string in two documents, null in one and missing in the rest.
    let phone = field(&e.fields, "phone");
    assert!(phone.optional && phone.nullable);
    // `name` is in every document and never null.
    let name = field(&e.fields, "name");
    assert!(!name.optional && !name.nullable);
}

#[test]
fn polymorphic_fields_are_unions_with_frequencies() {
    let p = model(
        vec![collection("customers", CUSTOMERS, 1000, true)],
        &References::new(),
    );
    let points = field(&entity(&p, "customers").fields, "loyalty_points");
    assert_eq!(
        points.ty,
        LogicalType::Union {
            variants: vec![
                LogicalType::Int {
                    bits: databee_model::IntBits::B32
                },
                LogicalType::Text { max_len: None },
            ]
        }
    );
    assert_eq!(ext(points, "types"), &json!({"int": 9, "string": 2}));
    assert_eq!(ext(points, "bson_type"), "int|string");
    assert_eq!(ext(points, "presence"), &json!({"present": 11, "of": 12}));
    assert!(points.optional && !points.nullable);
}

#[test]
fn embedded_objects_and_arrays_nest() {
    let p = model(
        vec![collection("customers", CUSTOMERS, 1000, true)],
        &References::new(),
    );
    let e = entity(&p, "customers");
    let address = field(&e.fields, "address");
    assert_eq!(address.ty, LogicalType::Object);
    assert!(address.optional);
    // `city` is in every address, `country` in most, `zip` is a string or an int.
    assert!(!field(&address.children, "city").optional);
    assert!(field(&address.children, "country").optional);
    assert!(matches!(
        field(&address.children, "zip").ty,
        LogicalType::Union { .. }
    ));
    // An array of objects keeps the element fields as children.
    let addresses = field(&e.fields, "addresses");
    assert_eq!(
        addresses.ty,
        LogicalType::Array {
            item: Box::new(LogicalType::Object)
        }
    );
    assert!(!field(&addresses.children, "kind").optional);
    // An array of strings.
    assert_eq!(
        field(&e.fields, "tags").ty,
        LogicalType::Array {
            item: Box::new(LogicalType::Text { max_len: None })
        }
    );
    // `_id` is first and the primary key.
    assert_eq!(e.fields[0].name, "_id");
    assert_eq!(e.primary_key.as_ref().unwrap().fields, [e.fields[0].id]);
    assert_eq!(ext(&e.fields[0], "bson_type"), "objectId");
}

#[test]
fn references_are_found_by_matching_object_ids() {
    let (orders, _) = stats(ORDERS);
    let candidates = reference_candidates(&orders);
    let paths: Vec<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["customer_id", "items.product_id"]);
    assert_eq!(candidates[0].values.len(), 5);

    let mut refs = References::new();
    refs.insert(
        ("shop.orders".into(), "customer_id".into()),
        vec![
            ReferenceHits {
                target: "shop.customers".into(),
                hits: 5,
                probed: 5,
            },
            ReferenceHits {
                target: "shop.products".into(),
                hits: 0,
                probed: 5,
            },
        ],
    );
    refs.insert(
        ("shop.orders".into(), "items.product_id".into()),
        vec![ReferenceHits {
            target: "shop.products".into(),
            hits: 4,
            probed: 5,
        }],
    );
    // Below the threshold: no relationship.
    refs.insert(
        ("shop.sessions".into(), "customer_id".into()),
        vec![ReferenceHits {
            target: "shop.customers".into(),
            hits: 1,
            probed: 4,
        }],
    );
    let p = model(
        vec![
            collection("customers", CUSTOMERS, 1000, true),
            collection("orders", ORDERS, 1000, true),
            collection("products", PRODUCTS, 1000, true),
            collection("sessions", SESSIONS, 1000, true),
        ],
        &refs,
    );
    let orders = entity(&p, "orders");
    assert_eq!(orders.foreign_keys.len(), 2);
    let customers = entity(&p, "customers");
    let fk = orders
        .foreign_keys
        .iter()
        .find(|k| k.name == "ref_orders_customer_id")
        .unwrap();
    assert_eq!(fk.target_entity, customers.id);
    assert_eq!(fk.target_fields, [customers.fields[0].id]);
    assert_eq!(fk.meta.origin, Origin::Inferred);
    assert_eq!(fk.meta.confidence, Some(1.0));
    let data = &databee_mongodb::mongodb(&fk.extensions).unwrap();
    assert_eq!(
        data["rationale"],
        "5 of 5 distinct ObjectId values (100.0 %) are the _id of a document in shop.customers"
    );
    let nested = orders
        .foreign_keys
        .iter()
        .find(|k| k.name == "ref_orders_items_product_id")
        .unwrap();
    assert_eq!(nested.meta.confidence, Some(0.8));
    assert!(entity(&p, "sessions").foreign_keys.is_empty());
}

fn names(p: &Project) -> BTreeMap<Id, String> {
    p.entities.iter().map(|e| (e.id, e.name.clone())).collect()
}

#[test]
fn the_model_is_deterministic() {
    let make = || {
        model(
            vec![
                collection("orders", ORDERS, 1000, true),
                collection("customers", CUSTOMERS, 1000, true),
            ],
            &References::new(),
        )
    };
    let (a, b) = (make(), make());
    assert_eq!(a, b);
    assert_eq!(
        names(&a).into_values().collect::<Vec<_>>(),
        ["customers", "orders"]
    );
}

fn spec(name: &str, keys: &[(&str, Value)], unique: bool, options: Value) -> IndexSpec {
    IndexSpec {
        name: name.into(),
        keys: keys
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
        unique,
        options: options.as_object().cloned().unwrap_or_default(),
    }
}

#[test]
fn indexes_keep_their_options() {
    let mut c = collection("products", PRODUCTS, 1000, true);
    c.indexes = vec![
        spec("_id_", &[("_id", json!(1))], false, json!({"v": 2})),
        spec("sku_1", &[("sku", json!(1))], true, json!({"v": 2})),
        spec(
            "name_text_description_text",
            &[("_fts", json!("text")), ("_ftsx", json!(1))],
            false,
            json!({"v": 2, "weights": {"description": 1, "name": 5}, "default_language": "english", "language_override": "language", "textIndexVersion": 3}),
        ),
        spec(
            "price_-1_name_1",
            &[("price", json!(-1)), ("name", json!(1))],
            false,
            json!({"v": 2, "partialFilterExpression": {"price": {"$gt": 10}}, "expireAfterSeconds": 60}),
        ),
        spec(
            "by_dims",
            &[("dims.w", json!(1)), ("nowhere", json!(1))],
            false,
            json!({}),
        ),
    ];
    let p = model(vec![c], &References::new());
    let e = entity(&p, "products");
    assert_eq!(e.indexes.len(), 4, "the _id index is the primary key");
    let by_name = |n: &str| e.indexes.iter().find(|i| i.name == n).unwrap();
    let sku = by_name("sku_1");
    assert!(sku.unique && sku.name_generated);
    assert_eq!(sku.parts, [IndexPart::Field(field(&e.fields, "sku").id)]);
    let text = by_name("name_text_description_text");
    assert_eq!(text.parts.len(), 2);
    let data = databee_mongodb::mongodb(&text.extensions).unwrap();
    assert_eq!(data["kind"], "text");
    assert_eq!(
        data["text"]["weights"],
        json!({"description": 1, "name": 5})
    );
    assert_eq!(data["text"]["version"], 3);
    let compound = by_name("price_-1_name_1");
    assert_eq!(
        compound.predicate.as_ref().unwrap().source,
        r#"{"price":{"$gt":10}}"#
    );
    let data = databee_mongodb::mongodb(&compound.extensions).unwrap();
    assert_eq!(data["keys"], json!([["price", -1], ["name", 1]]));
    assert_eq!(data["ttl_seconds"], 60);
    // A nested path resolves to the nested field, an unknown one stays a path.
    let by_dims = by_name("by_dims");
    let dims = field(&e.fields, "dims");
    assert_eq!(
        by_dims.parts[0],
        IndexPart::Field(field(&dims.children, "w").id)
    );
    assert!(matches!(&by_dims.parts[1], IndexPart::Expr(x) if x.source == "nowhere"));
}

#[test]
fn a_validator_declares_fields_types_and_required() {
    let mut c = collection("products", PRODUCTS, 1000, true);
    c.validator = Some(json!({"$jsonSchema": {
        "bsonType": "object",
        "required": ["sku", "name", "price", "stock"],
        "properties": {
            "sku": {"bsonType": "string", "description": "stock keeping unit"},
            "price": {"bsonType": ["decimal", "double"]},
            "stock": {"bsonType": "int"},
            "description": {"bsonType": ["string", "null"]}
        }
    }}));
    let p = model(vec![c], &References::new());
    let e = entity(&p, "products");
    let sku = field(&e.fields, "sku");
    assert_eq!(sku.meta.origin, Origin::Declared);
    assert!(!sku.optional);
    assert_eq!(sku.comment.as_deref(), Some("stock keeping unit"));
    assert_eq!(ext(sku, "requirement"), "declared");
    // Required by the validator although no document has it.
    let stock = field(&e.fields, "stock");
    assert!(!stock.optional && stock.meta.origin == Origin::Declared);
    // Declared nullable and optional.
    let description = field(&e.fields, "description");
    assert!(description.optional && description.nullable);
    assert_eq!(description.ty, LogicalType::Text { max_len: None });
    // `categories` is not in the validator: inferred.
    assert_eq!(field(&e.fields, "categories").meta.origin, Origin::Inferred);
}

#[test]
fn an_empty_collection_has_an_id() {
    let mut c = collection("empty", "", 1000, true);
    c.sample.stats = ObjStats::default();
    let p = model(vec![c], &References::new());
    let e = entity(&p, "empty");
    assert_eq!(e.fields.len(), 1);
    assert_eq!(e.fields[0].name, "_id");
    assert_eq!(ext(&e.fields[0], "bson_type"), "objectId");
}
