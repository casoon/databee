//! The `mongosh` script recreates the declared structure of a collection on an empty
//! database (needs `DATABEE_TEST_MONGODB_URL`).

#[path = "../../../tests/common/mongo.rs"]
mod mongo;
#[path = "../../../tests/common/mongo_apply.rs"]
mod mongo_apply;

use databee_adapter::{IntrospectOptions, Introspection, SchemaIntrospector};
use databee_mongodb::{
    MongodbIntrospector, SampleMode, Sampling, emit_script, script_commands, script_plan,
};

async fn pull(db: &mongo::TestDb) -> Introspection {
    MongodbIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .with_sampling(Sampling {
            size: 1000,
            mode: SampleMode::First,
        })
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
}

/// The script with the database name replaced, so two databases give comparable scripts.
fn script(p: &databee_model::Project) -> String {
    let name = p.namespaces[0].name.clone();
    emit_script(p).unwrap().to_sql().replace(&name, "db")
}

#[tokio::test]
async fn the_script_of_the_shop_recreates_its_structure() {
    let Some(server) = mongo::server() else {
        return;
    };
    let source = mongo::TestDb::create(&server).await;
    source.load_shop().await;
    let model = pull(&source).await.project;
    let (spaces, diagnostics) = script_plan(&model).unwrap();
    // Fields inferred from a sample become validator rules: said so, never silently.
    assert!(
        diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-DDL-014" && d.message.contains("customers")),
        "{diagnostics:?}"
    );
    let text = script(&model);
    assert!(text.contains("db.createCollection(\"customers\""));
    assert!(text.contains("\"expireAfterSeconds\": 3600"));
    assert!(text.contains("\"capped\": true"));
    assert!(text.contains("\"weights\""));
    assert!(text.contains("\"partialFilterExpression\""));
    assert!(text.contains("\"unique\": true"));
    assert_eq!(text, script(&model), "deterministic");

    // Apply to an empty database, pull it back, and the same script comes out.
    let target = mongo::TestDb::create(&server).await;
    mongo_apply::apply(&target, &script_commands(&spaces)).await;
    let back = pull(&target).await.project;
    assert_eq!(script(&back), text);

    // The structure the validator declares: types, required fields and nesting.
    let orders = back.entities.iter().find(|e| e.name == "orders").unwrap();
    let items = orders.fields.iter().find(|f| f.name == "items").unwrap();
    assert!(matches!(
        &items.ty,
        databee_model::LogicalType::Array { .. }
    ));
    assert_eq!(items.children.len(), 3);
    let customers = back
        .entities
        .iter()
        .find(|e| e.name == "customers")
        .unwrap();
    let phone = customers.fields.iter().find(|f| f.name == "phone").unwrap();
    assert!(phone.optional && phone.nullable);
    let name = customers.fields.iter().find(|f| f.name == "name").unwrap();
    assert!(!name.optional && !name.nullable);
    let loyalty = customers
        .fields
        .iter()
        .find(|f| f.name == "loyalty_points")
        .unwrap();
    assert!(matches!(
        loyalty.ty,
        databee_model::LogicalType::Union { .. }
    ));
    // Indexes: TTL, partial, text, unique and compound survive with their options.
    let names = |e: &databee_model::Entity| {
        let mut n: Vec<_> = e.indexes.iter().map(|i| i.name.clone()).collect();
        n.sort();
        n
    };
    assert_eq!(
        names(customers),
        ["email_unique", "phone_sparse", "status_created"]
    );
    let sessions = back.entities.iter().find(|e| e.name == "sessions").unwrap();
    assert_eq!(
        databee_mongodb::mongodb(&sessions.indexes[0].extensions).unwrap()["ttl_seconds"],
        3600
    );
}
