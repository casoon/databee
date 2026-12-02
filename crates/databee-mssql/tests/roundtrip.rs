//! Fixture -> pull -> DDL -> empty database -> pull -> semantically equal
//! (needs `DATABEE_TEST_MSSQL_URL`).

#[path = "../../../tests/common/mssql.rs"]
mod mssql;

use databee_adapter::{IntrospectOptions, SchemaIntrospector};
use databee_diff::compare;
use databee_model::Project;
use databee_mssql::{MssqlIntrospector, emit_ddl};

async fn pull(db: &mssql::TestDb) -> Project {
    MssqlIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
        .project
}

/// Database A holds the fixture; B is empty and gets the generated DDL statement by statement.
async fn roundtrip(test: &str, url: &str) -> (mssql::TestDb, mssql::TestDb, Project, Project) {
    let a = mssql::TestDb::create(test, url).await;
    a.load_fixture().await;
    let model_a = pull(&a).await;
    let artifact = emit_ddl(&model_a).unwrap();
    assert!(
        artifact.diagnostics.is_empty(),
        "{:?}",
        artifact.diagnostics
    );

    let b = mssql::TestDb::create(test, url).await;
    let mut client = mssql::client(&b.url).await;
    for s in &artifact.statements {
        client
            .simple_query(s.sql.clone())
            .await
            .unwrap_or_else(|e| panic!("statement runs: {e}\n{}", s.sql));
    }
    let model_b = pull(&b).await;
    (a, b, model_a, model_b)
}

#[tokio::test]
async fn the_shop_fixture_roundtrips_without_differences() {
    let Some(url) = mssql::server() else { return };
    let (_a, _b, a, b) = roundtrip("mssql_roundtrip", &url).await;
    let differences = compare(&a, &b);
    assert!(differences.is_empty(), "{differences:#?}");
    // Everything the DDL carries is in the second model as well, not only what `compare` sees.
    for (x, y) in a.entities.iter().zip(&b.entities) {
        assert_eq!(x.name, y.name);
        for (fx, fy) in x.fields.iter().zip(&y.fields) {
            assert_eq!(fx.extensions, fy.extensions, "{}.{}", x.name, fx.name);
            assert_eq!(fx.ty, fy.ty);
            assert_eq!(fx.default, fy.default, "{}.{}", x.name, fx.name);
        }
    }
}

#[tokio::test]
async fn the_script_runs_as_one_batch_too() {
    let Some(url) = mssql::server() else { return };
    let a = mssql::TestDb::create("mssql_script", &url).await;
    a.load_fixture().await;
    let model_a = pull(&a).await;
    let sql = emit_ddl(&model_a).unwrap().to_sql();
    let b = mssql::TestDb::create("mssql_script", &url).await;
    // No `GO` anywhere: the whole script is one batch.
    assert!(!sql.lines().any(|l| l.trim().eq_ignore_ascii_case("go")));
    mssql::client(&b.url)
        .await
        .simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("the script runs as one batch: {e}"));
    let differences = compare(&model_a, &pull(&b).await);
    assert!(differences.is_empty(), "{differences:#?}");
}

#[tokio::test]
async fn the_generated_ddl_is_stable() {
    let Some(url) = mssql::server() else { return };
    let a = mssql::TestDb::create("mssql_ddl_golden", &url).await;
    a.load_fixture().await;
    let sql = emit_ddl(&pull(&a).await).unwrap().to_sql();
    insta::assert_snapshot!("shop_ddl", sql);
}

#[tokio::test]
async fn dropping_an_index_in_the_target_is_the_only_difference() {
    let Some(url) = mssql::server() else { return };
    let (_a, b_db, a, _) = roundtrip("mssql_roundtrip_drop", &url).await;
    b_db.run_script("DROP INDEX ix_product_category ON shop.product;")
        .await;
    let b = pull(&b_db).await;
    let differences = compare(&a, &b);
    assert_eq!(differences.len(), 1, "{differences:#?}");
    assert!(
        differences[0].path.ends_with("ix_product_category"),
        "{:?}",
        differences[0]
    );
}
