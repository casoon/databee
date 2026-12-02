//! Fixture -> pull -> DDL -> empty database -> pull -> semantically equal.

#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;

use databee_adapter::{IntrospectOptions, SchemaIntrospector};
use databee_diff::compare;
use databee_model::Project;
use databee_sqlite::{SqliteIntrospector, emit_ddl};

async fn pull(db: &sqlite::TestDb) -> Project {
    SqliteIntrospector::connect(&db.url)
        .await
        .unwrap()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
        .project
}

async fn roundtrip(name: &str) -> (sqlite::TestDb, Project, Project) {
    let a = sqlite::TestDb::create(&format!("{name}_a"));
    a.load_fixture().await;
    let model_a = pull(&a).await;
    let artifact = emit_ddl(&model_a).unwrap();
    assert!(
        artifact.diagnostics.is_empty(),
        "{:?}",
        artifact.diagnostics
    );
    let b = sqlite::TestDb::create(&format!("{name}_b"));
    b.run_script(&artifact.to_sql()).await;
    let model_b = pull(&b).await;
    (b, model_a, model_b)
}

#[tokio::test]
async fn the_shop_fixture_roundtrips_without_differences() {
    let (_b, a, b) = roundtrip("roundtrip").await;
    let differences = compare(&a, &b);
    assert!(differences.is_empty(), "{differences:#?}");
}

#[tokio::test]
async fn dropping_an_index_in_the_target_is_the_only_difference() {
    let (b_db, a, _) = roundtrip("roundtrip_drop").await;
    b_db.run_script("DROP INDEX idx_orders_open;").await;
    let b = pull(&b_db).await;
    let differences = compare(&a, &b);
    assert_eq!(differences.len(), 1, "{differences:#?}");
    assert!(
        differences[0].path.ends_with("idx_orders_open"),
        "{:?}",
        differences[0]
    );
}
