//! Task 1: proves that `sqlx` (runtime API only) is sufficient for the PostgreSQL adapter.

#[path = "../../../tests/common/pg.rs"]
mod pg;

use futures_util::StreamExt;
use sqlx::postgres::{PgPool, PgPoolCopyExt, PgPoolOptions};
use sqlx::{Column, Row, TypeInfo, ValueRef};

async fn pool(db: &pg::TestDb) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(db.options())
        .await
        .unwrap()
}

#[tokio::test]
async fn raw_reads_of_custom_types() {
    let Some(db) = pg::TestDb::create("raw_reads_of_custom_types").await else {
        return;
    };
    db.run_script(
        "CREATE EXTENSION citext;
         CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
         CREATE DOMAIN posint AS integer CHECK (VALUE > 0);
         CREATE TABLE t (m mood, d posint, c citext, a integer[], ta mood[]);
         INSERT INTO t VALUES ('ok', 5, 'MiXed', '{1,2,3}', '{sad,happy}');",
    )
    .await;
    let pool = pool(&db).await;
    let row = sqlx::query("SELECT m, d, c, a, ta FROM t")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut seen = Vec::new();
    for (i, col) in row.columns().iter().enumerate() {
        let raw = row.try_get_raw(i).unwrap();
        let info = raw.type_info();
        seen.push((col.name().to_owned(), info.name().to_owned(), raw.is_null()));
    }
    eprintln!("raw type infos: {seen:?}");
    assert!(seen.iter().all(|(_, _, null)| !null));

    // Enum: custom type, binary value is the label text.
    let m = row.try_get_raw(0).unwrap();
    assert_eq!(m.type_info().name(), "mood");
    assert_eq!(m.as_bytes().unwrap(), b"ok");
    // Domain: reported as its base type.
    let d = row.try_get_raw(1).unwrap();
    assert_eq!(d.type_info().name(), "INT4");
    assert_eq!(
        i32::from_be_bytes(d.as_bytes().unwrap().try_into().unwrap()),
        5
    );
    // citext: dynamic OID, text payload.
    let c = row.try_get_raw(2).unwrap();
    assert_eq!(c.type_info().name(), "citext");
    assert_eq!(c.as_bytes().unwrap(), b"MiXed");
    // Arrays: decodable and raw.
    assert_eq!(row.try_get::<Vec<i32>, _>(3).unwrap(), [1, 2, 3]);
    let a = row.try_get_raw(3).unwrap();
    assert_eq!(a.type_info().name(), "INT4[]");
    assert!(!a.as_bytes().unwrap().is_empty());
    // Array of enum.
    let ta = row.try_get_raw(4).unwrap();
    assert!(!ta.as_bytes().unwrap().is_empty());
    eprintln!("array of enum type name: {}", ta.type_info().name());
}

#[tokio::test]
async fn copy_out_and_in() {
    let Some(db) = pg::TestDb::create("copy_out_and_in").await else {
        return;
    };
    db.run_script(
        "CREATE TABLE src (id integer, name text);
         INSERT INTO src VALUES (1, 'a'), (2, 'b');
         CREATE TABLE dst (id integer, name text);",
    )
    .await;
    let pool = pool(&db).await;

    let mut out = pool.copy_out_raw("COPY src TO STDOUT").await.unwrap();
    let mut data = Vec::new();
    while let Some(chunk) = out.next().await {
        data.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(data, b"1\ta\n2\tb\n");

    let mut copy_in = pool.copy_in_raw("COPY dst FROM STDIN").await.unwrap();
    copy_in.send(data.as_slice()).await.unwrap();
    let rows = copy_in.finish().await.unwrap();
    assert_eq!(rows, 2);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM dst")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn catalog_queries_in_repeatable_read_read_only() {
    let Some(db) = pg::TestDb::create("catalog_queries_in_repeatable_read_read_only").await else {
        return;
    };
    db.load_fixture().await;
    let pool = pool(&db).await;
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .await
        .unwrap();
    let iso: String = sqlx::query_scalar("SELECT current_setting('transaction_isolation')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let ro: String = sqlx::query_scalar("SELECT current_setting('transaction_read_only')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!((iso.as_str(), ro.as_str()), ("repeatable read", "on"));
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind = 'r' ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(tables, ["customer", "order"]);
    // Writes are rejected inside the transaction.
    assert!(
        sqlx::query("CREATE TABLE x (i int)")
            .execute(&mut *tx)
            .await
            .is_err()
    );
}
