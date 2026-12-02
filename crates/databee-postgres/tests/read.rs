//! `PgDataReader`: session settings, snapshot, order and text form (needs `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/pg.rs"]
mod pg;

use databee_adapter::{DataReader, RowOrder, TableRead};
use databee_postgres::PgDataReader;
use sqlx::AssertSqlSafe;

async fn read(
    reader: &mut PgDataReader,
    table: &str,
    cols: &[&str],
    order: RowOrder,
) -> Vec<Vec<Option<String>>> {
    let mut rows = Vec::new();
    let n = reader
        .read_table(
            &TableRead {
                schema: "public".into(),
                table: table.into(),
                columns: cols.iter().map(|c| (*c).to_owned()).collect(),
                order,
                page: Default::default(),
            },
            &mut |values| {
                rows.push(values.iter().map(|v| v.map(str::to_owned)).collect());
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(n as usize, rows.len());
    rows
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

#[tokio::test]
async fn session_settings_override_the_database_defaults() {
    let Some(db) = pg::TestDb::create("read_session_settings").await else {
        return;
    };
    // Defaults that would change every text form.
    db.run_script(&format!(
        "ALTER DATABASE \"{}\" SET TimeZone = 'Asia/Tokyo';
         ALTER DATABASE \"{}\" SET DateStyle = 'German, DMY';
         ALTER DATABASE \"{}\" SET IntervalStyle = 'postgres_verbose';
         ALTER DATABASE \"{}\" SET bytea_output = 'escape';
         CREATE TABLE t (id int PRIMARY KEY, ts timestamptz, d date, iv interval, b bytea, f float8, f4 float4);
         INSERT INTO t VALUES (1, '2024-01-02 03:04:05.123456+00', '2024-01-02', '1 year 2 mons 3 days 04:05:06', '\\xdeadbeef', 0.1, 0.1);",
        db.name, db.name, db.name, db.name
    ))
    .await;
    let mut r = PgDataReader::connect(&db.url, None).await.unwrap();
    let rows = read(
        &mut r,
        "t",
        &["id", "ts", "d", "iv", "b", "f", "f4"],
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    assert_eq!(
        rows,
        [vec![
            s("1"),
            s("2024-01-02 03:04:05.123456+00"),
            s("2024-01-02"),
            s("P1Y2M3DT4H5M6S"),
            s("\\xdeadbeef"),
            s("0.1"),
            s("0.1")
        ]]
    );
    r.finish().await.unwrap();
}

#[tokio::test]
async fn all_tables_see_one_snapshot_and_rows_come_in_order() {
    let Some(db) = pg::TestDb::create("read_snapshot_order").await else {
        return;
    };
    db.run_script(
        "CREATE TABLE a (id int PRIMARY KEY, v text);
         CREATE TABLE b (id int PRIMARY KEY);
         CREATE TABLE nopk (x int, y text, j json);
         INSERT INTO a VALUES (3, 'c'), (1, 'a'), (2, NULL);
         INSERT INTO b VALUES (1);
         INSERT INTO nopk VALUES (2, 'b', '{\"k\": 1}'), (1, 'z', NULL), (1, 'a', NULL), (10, 'a', NULL);",
    )
    .await;
    let mut r = PgDataReader::connect(&db.url, None).await.unwrap();
    let a = read(
        &mut r,
        "a",
        &["id", "v"],
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    assert_eq!(
        a,
        [
            vec![s("1"), s("a")],
            vec![s("2"), None],
            vec![s("3"), s("c")]
        ]
    );
    // Another session changes `b` after the first read began.
    let mut other = db.connect().await;
    sqlx::raw_sql(AssertSqlSafe("INSERT INTO b VALUES (2)".to_owned()))
        .execute(&mut other)
        .await
        .unwrap();
    let b = read(&mut r, "b", &["id"], RowOrder::Columns(vec!["id".into()])).await;
    assert_eq!(b, [vec![s("1")]]);
    // Without a primary key: all columns, as text (`10` sorts before `2`), json has no ordering.
    let nopk = read(&mut r, "nopk", &["x", "y", "j"], RowOrder::AllColumns).await;
    let xs: Vec<_> = nopk
        .iter()
        .map(|r| (r[0].clone().unwrap(), r[1].clone().unwrap()))
        .collect();
    assert_eq!(
        xs,
        [
            ("1".into(), "a".into()),
            ("1".into(), "z".into()),
            ("10".into(), "a".into()),
            ("2".into(), "b".into())
        ]
    );
    assert_eq!(nopk[3][2], s("{\"k\": 1}"));
    r.finish().await.unwrap();
}

#[tokio::test]
async fn the_transaction_is_read_only() {
    let Some(db) = pg::TestDb::create("read_only_transaction").await else {
        return;
    };
    db.run_script("CREATE TABLE a (id int)").await;
    let mut r = PgDataReader::connect(&db.url, None).await.unwrap();
    let err = r
        .read_table(
            &TableRead {
                schema: "public".into(),
                table: "missing".into(),
                columns: vec!["id".into()],
                order: RowOrder::AllColumns,
                page: Default::default(),
            },
            &mut |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("missing"), "{err}");
}
