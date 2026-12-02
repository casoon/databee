//! `SqliteDataReader`: snapshot, order and text form.

#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;

use databee_adapter::{DataReader, RowOrder, TableRead};
use databee_sqlite::SqliteDataReader;

type Rows = Vec<Vec<Option<String>>>;

async fn read(r: &mut SqliteDataReader, table: &str, columns: &[&str], order: RowOrder) -> Rows {
    let mut rows: Rows = Vec::new();
    r.read_table(
        &TableRead {
            schema: "main".into(),
            table: table.into(),
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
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
    rows
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

#[tokio::test]
async fn values_are_read_as_text() {
    let db = sqlite::TestDb::create("read");
    db.load_fixture().await;
    db.load_data().await;
    let mut r = SqliteDataReader::connect(&db.url).await.unwrap();
    let rows = read(
        &mut r,
        "customer",
        &[
            "id",
            "name",
            "is_active",
            "balance",
            "rating",
            "bio",
            "avatar",
            "born",
            "prefs",
        ],
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][0], s("1"));
    assert_eq!(rows[0][1], s("Ann 'Anna' Lee"));
    assert_eq!(rows[0][2], s("1"));
    assert_eq!(rows[0][3], s("12.5"));
    assert_eq!(rows[0][4], s("1.5"));
    assert_eq!(rows[0][5], s("Tab\there\nnew \\ line"));
    assert_eq!(rows[0][6], s("\\x00ff10"));
    assert_eq!(rows[0][8], s("{\"a\": [1, 2]}"));
    assert_eq!(rows[1][4], None);
    assert_eq!(rows[2][5], s(""));
    assert_eq!(rows[2][6], s("\\x"));
    assert_eq!(rows[2][7], s("0000-00-00"));
    let loose = read(&mut r, "loose", &["a", "b", "c", "d"], RowOrder::AllColumns).await;
    assert_eq!(loose.len(), 3);
    assert_eq!(loose[0], vec![None, None, None, None]);
    r.finish().await.unwrap();
}

#[tokio::test]
async fn the_snapshot_ignores_later_writes() {
    let db = sqlite::TestDb::create("read_snapshot");
    db.run_script(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         INSERT INTO t VALUES (1, 'a');",
    )
    .await;
    let mut r = SqliteDataReader::connect(&db.url).await.unwrap();
    db.run_script("INSERT INTO t VALUES (2, 'b');").await;
    let rows = read(&mut r, "t", &["id"], RowOrder::Columns(vec!["id".into()])).await;
    assert_eq!(rows, vec![vec![s("1")]]);
    assert!(r.read_sequences(&[]).await.unwrap().is_empty());
    r.finish().await.unwrap();
    let mut again = SqliteDataReader::connect(&db.url).await.unwrap();
    let rows = read(
        &mut again,
        "t",
        &["id"],
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    assert_eq!(rows.len(), 2);
}
