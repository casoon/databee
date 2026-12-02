//! Fixture -> pull -> DDL -> empty database -> pull -> semantically equal.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
#[path = "../../../tests/common/pg.rs"]
mod pg;

use databee_adapter::{IntrospectOptions, SchemaIntrospector};
use databee_diff::compare;
use databee_model::Project;
use databee_postgres::{PgIntrospector, emit_ddl};
use sqlx::postgres::PgPoolOptions;

async fn pull(db: &pg::TestDb) -> Project {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(db.options())
        .await
        .unwrap();
    let result = PgIntrospector::new(pool.clone())
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap();
    pool.close().await;
    result.project
}

/// Database A holds the extended fixture; B is empty (with `citext`) and gets the generated DDL.
async fn roundtrip(test: &str) -> Option<(pg::TestDb, pg::TestDb, Project, Project)> {
    let a = pg::TestDb::create(test).await?;
    a.load_extended_fixture().await;
    let model_a = pull(&a).await;

    let artifact = emit_ddl(&model_a).unwrap();
    // citext is a gap, so the emitter only warns about it.
    assert!(
        artifact
            .diagnostics
            .iter()
            .all(|d| d.rule_id == "DB-DDL-003"),
        "{:?}",
        artifact.diagnostics
    );
    assert!(!artifact.diagnostics.is_empty());

    let b = pg::TestDb::create(test).await?;
    b.run_script("CREATE EXTENSION citext;").await;
    b.run_script(&artifact.to_sql()).await;
    let model_b = pull(&b).await;
    Some((a, b, model_a, model_b))
}

#[tokio::test]
async fn extended_fixture_roundtrips_without_differences() {
    let Some((_a, _b, a, b)) = roundtrip("extended_fixture_roundtrips").await else {
        return;
    };
    // The extended fixture is really in the model.
    let order_item = a.entities.iter().find(|e| e.name == "order_item").unwrap();
    assert_eq!(order_item.unique_keys[0].fields.len(), 2);
    let order = a.entities.iter().find(|e| e.name == "order").unwrap();
    assert_eq!(order.checks.len(), 2);
    assert_eq!(a.namespaces.len(), 2);
    assert_eq!(a.entities.len(), 5);

    let differences = compare(&a, &b);
    assert!(differences.is_empty(), "{differences:#?}");
}

#[tokio::test]
async fn removing_a_constraint_in_the_target_is_the_only_difference() {
    let Some((_a, b_db, a, _)) = roundtrip("removing_a_constraint").await else {
        return;
    };
    b_db.run_script("ALTER TABLE \"order\" DROP CONSTRAINT order_qty_check;")
        .await;
    let b = pull(&b_db).await;
    let differences = compare(&a, &b);
    assert_eq!(differences.len(), 1, "{differences:#?}");
    let d = &differences[0];
    assert_eq!(d.path, "public.order.checks.order_qty_check");
    assert!(d.left.as_deref().unwrap().contains("qty"));
    assert_eq!(d.right, None);
}

#[tokio::test]
async fn offline_model_ddl_applies_to_an_empty_database() {
    let Some(db) = pg::TestDb::create("offline_model_ddl_applies").await else {
        return;
    };
    db.run_script("CREATE EXTENSION citext;").await;
    let (project, _) = fixture::project();
    db.run_script(&emit_ddl(&project).unwrap().to_sql()).await;
    let pulled = pull(&db).await;
    let names: Vec<_> = pulled.entities.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["customer", "order"]);
    assert_eq!(pulled.types[0].name, "order_status");
}

const SERIALS: &str = "
CREATE TABLE t (id serial PRIMARY KEY, big bigserial, small smallserial, name text);
CREATE SEQUENCE tuned_seq AS integer START 100 INCREMENT 5 MINVALUE 10 MAXVALUE 100000 CACHE 3 CYCLE;
CREATE TABLE tuned (id integer PRIMARY KEY DEFAULT nextval('tuned_seq'), n int);
ALTER SEQUENCE tuned_seq OWNED BY tuned.id;
CREATE SEQUENCE down_seq AS bigint INCREMENT -2 MINVALUE -1000 MAXVALUE -1 START -1;
CREATE TABLE down (id bigint PRIMARY KEY DEFAULT nextval('down_seq'));
ALTER SEQUENCE down_seq OWNED BY down.id;
CREATE SCHEMA app;
CREATE TABLE app.\"Mixed Case\" (id serial PRIMARY KEY);
CREATE TABLE ident (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY);
";

async fn next(db: &pg::TestDb, sql: &str) -> i64 {
    use sqlx::Row;
    let mut conn = db.connect().await;
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut conn)
        .await
        .unwrap()
        .get::<i64, _>(0)
}

#[tokio::test]
async fn owned_sequences_roundtrip_through_the_ddl() {
    let Some(a) = pg::TestDb::create("owned_sequences_roundtrip_a").await else {
        return;
    };
    a.run_script(SERIALS).await;
    let model_a = pull(&a).await;

    // The sequences are in the model, with only the non-default parameters.
    let ext = |table: &str, field: &str| {
        let e = model_a.entities.iter().find(|e| e.name == table).unwrap();
        let f = e.fields.iter().find(|f| f.name == field).unwrap();
        f.extensions.0["postgres"].data.clone()
    };
    assert_eq!(
        ext("t", "id"),
        serde_json::json!({"sequence": {"schema": "public", "name": "t_id_seq", "as": "integer"}})
    );
    assert_eq!(
        ext("t", "big"),
        serde_json::json!({"sequence": {"schema": "public", "name": "t_big_seq", "as": "bigint"}})
    );
    assert_eq!(ext("t", "small")["sequence"]["as"], "smallint");
    assert_eq!(
        ext("tuned", "id")["sequence"],
        serde_json::json!({
            "schema": "public", "name": "tuned_seq", "as": "integer",
            "start": 100, "increment": 5, "min": 10, "max": 100000, "cache": 3, "cycle": true
        })
    );
    assert_eq!(
        ext("down", "id")["sequence"],
        serde_json::json!({"schema": "public", "name": "down_seq", "as": "bigint", "increment": -2, "min": -1000})
    );
    // Identity columns keep their own representation.
    assert_eq!(
        ext("ident", "id"),
        serde_json::json!({"identity": "always"})
    );

    let artifact = emit_ddl(&model_a).unwrap();
    assert!(
        artifact.diagnostics.is_empty(),
        "{:?}",
        artifact.diagnostics
    );
    let b = pg::TestDb::create("owned_sequences_roundtrip_b")
        .await
        .unwrap();
    b.run_script(&artifact.to_sql()).await;
    let model_b = pull(&b).await;
    let differences = compare(&model_a, &model_b);
    assert!(differences.is_empty(), "{differences:#?}");

    // The recreated sequences behave like the originals and die with their table.
    assert_eq!(next(&b, "SELECT nextval('tuned_seq')").await, 100);
    assert_eq!(next(&b, "SELECT nextval('down_seq')").await, -1);
    assert_eq!(next(&b, "SELECT nextval('t_small_seq')").await, 1);
    b.run_script("DROP TABLE tuned, down, t, app.\"Mixed Case\";")
        .await;
    assert_eq!(
        next(
            &b,
            "SELECT count(*) FROM pg_class WHERE relkind = 'S' AND relname <> 'ident_id_seq'"
        )
        .await,
        0
    );
}
