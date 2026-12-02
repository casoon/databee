//! `PgDataWriter`: batches through `COPY FROM STDIN` (needs `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/pg.rs"]
mod pg;

use databee_adapter::{DataWriter, TableWrite};
use databee_postgres::PgDataWriter;
use sqlx::Row;

fn table() -> TableWrite {
    TableWrite {
        schema: "public".into(),
        table: "w".into(),
        columns: vec!["id".into(), "note".into(), "at".into()],
    }
}

#[tokio::test]
async fn batches_keep_text_and_nulls() {
    let Some(db) = pg::TestDb::create("writer_batches").await else {
        return;
    };
    db.run_script("CREATE TABLE w (id integer PRIMARY KEY, note text, at timestamptz);")
        .await;
    let mut writer = PgDataWriter::connect(&db.url, None).await.unwrap();
    let tricky = "tab\there\nnewline \\ backslash \"quote\" 'single' \u{e9}\u{1f600}";
    let first = vec![
        vec![Some("1".to_owned()), Some(tricky.to_owned()), None],
        vec![
            Some("2".to_owned()),
            None,
            Some("2024-03-10 07:00:45+00".to_owned()),
        ],
        vec![Some("3".to_owned()), Some(String::new()), None],
    ];
    assert_eq!(writer.write_batch(&table(), &first).await.unwrap(), 3);
    let second = vec![vec![Some("4".to_owned()), Some("N".to_owned()), None]];
    assert_eq!(writer.write_batch(&table(), &second).await.unwrap(), 1);
    assert_eq!(writer.write_batch(&table(), &[]).await.unwrap(), 0);

    let mut conn = db.connect().await;
    let rows = sqlx::query("SELECT id, note, at::text AS at FROM w ORDER BY id")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[0].get::<Option<String>, _>("note").as_deref(),
        Some(tricky)
    );
    assert_eq!(rows[1].get::<Option<String>, _>("note"), None);
    assert_eq!(
        rows[1].get::<Option<String>, _>("at").as_deref(),
        Some("2024-03-10 07:00:45+00")
    );
    assert_eq!(
        rows[2].get::<Option<String>, _>("note").as_deref(),
        Some("")
    );
    assert_eq!(
        rows[3].get::<Option<String>, _>("note").as_deref(),
        Some("N")
    );
}

#[tokio::test]
async fn a_failing_batch_writes_nothing() {
    let Some(db) = pg::TestDb::create("writer_failing_batch").await else {
        return;
    };
    db.run_script("CREATE TABLE w (id integer PRIMARY KEY, note text, at timestamptz);")
        .await;
    let mut writer = PgDataWriter::connect(&db.url, None).await.unwrap();
    let rows = vec![
        vec![Some("1".to_owned()), None, None],
        vec![Some("1".to_owned()), None, None],
    ];
    assert!(writer.write_batch(&table(), &rows).await.is_err());
    let mut conn = db.connect().await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM w")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(n, 0);
    // The writer is usable after the failure.
    let ok = vec![vec![Some("2".to_owned()), None, None]];
    assert_eq!(writer.write_batch(&table(), &ok).await.unwrap(), 1);
}
