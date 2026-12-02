//! `MysqlDataReader`: snapshot, order and text form (needs `DATABEE_TEST_MYSQL_URL` or
//! `DATABEE_TEST_MARIADB_URL`).

#[path = "../../../tests/common/mysql.rs"]
mod mysql;

use databee_adapter::{DataReader, RowOrder, TableRead};
use databee_mysql::MysqlDataReader;

type Rows = Vec<Vec<Option<String>>>;

async fn read(
    reader: &mut MysqlDataReader,
    schema: &str,
    table: &str,
    columns: &[&str],
    order: RowOrder,
) -> Rows {
    let mut rows: Rows = Vec::new();
    let n = reader
        .read_table(
            &TableRead {
                schema: schema.into(),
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
    assert_eq!(n as usize, rows.len());
    rows
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

#[tokio::test]
async fn every_type_is_read_as_text() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("mysql_read_types", server, &url).await;
        db.load_fixture().await;
        db.load_data().await;
        let mut r = MysqlDataReader::connect(&db.url, None).await.unwrap();
        let columns = [
            "id",
            "c_tinyint",
            "c_bigint",
            "c_decimal",
            "c_float",
            "c_bit",
            "c_char",
            "c_binary",
            "c_tinyblob",
            "c_date",
            "c_time",
            "c_datetime",
            "c_timestamp",
            "c_year",
            "c_enum",
            "c_set",
            "c_json",
            "c_geometry",
        ];
        let rows = read(
            &mut r,
            &db.name,
            "all_types",
            &columns,
            RowOrder::Columns(vec!["id".into()]),
        )
        .await;
        assert_eq!(rows.len(), 2);
        let first: Vec<Option<&str>> = rows[0].iter().map(Option::as_deref).collect();
        assert_eq!(first[0], Some("1"));
        assert_eq!(first[1], Some("-128"));
        assert_eq!(first[2], Some("-9223372036854775808"));
        assert_eq!(first[3], Some("12345678901234.123456"));
        assert_eq!(first[4], Some("3.5"));
        assert_eq!(first[5], Some("1"));
        assert_eq!(first[6], Some("char"));
        assert_eq!(first[7], Some("\\x00112233445566778899aabbccddeeff"));
        assert_eq!(first[8], Some("\\x00"));
        assert_eq!(first[9], Some("2024-12-31"));
        assert_eq!(first[10], Some("-12:34:56.789"));
        assert_eq!(first[11], Some("2024-12-31 23:59:59"));
        assert_eq!(first[12], Some("2024-12-31 23:59:59+00"));
        assert_eq!(first[13], Some("2024"));
        assert_eq!(first[14], Some("y z"));
        assert_eq!(first[15], Some("a,c"));
        assert!(
            first[16].unwrap().replace(' ', "") == "{\"k\":\"v\"}",
            "{:?}",
            first[16]
        );
        assert_eq!(first[17], Some("POINT(5 6)"));
        assert!(rows[1][1..].iter().all(Option::is_none));
        r.finish().await.unwrap();
    }
}

#[tokio::test]
async fn zero_dates_and_escapes_are_read_as_stored() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("mysql_read_zero", server, &url).await;
        db.load_fixture().await;
        db.load_data().await;
        let mut r = MysqlDataReader::connect(&db.url, None).await.unwrap();
        let rows = read(
            &mut r,
            &db.name,
            "legacy_event",
            &["id", "happened", "due", "label"],
            RowOrder::Columns(vec!["id".into()]),
        )
        .await;
        assert_eq!(
            rows[0],
            vec![s("1"), s("0000-00-00 00:00:00"), s("0000-00-00"), s("zero")]
        );
        assert_eq!(
            rows[1],
            vec![s("2"), s("2020-05-06 07:08:09"), None, s("normal")]
        );
        let rows = read(
            &mut r,
            &db.name,
            "customer",
            &["id", "name", "bio", "tags", "created_at", "balance"],
            RowOrder::Columns(vec!["id".into()]),
        )
        .await;
        assert_eq!(rows[0][1], s("Ann 'Anna' Lee"));
        assert_eq!(rows[0][2], s("Tab\there\nnew line \\ backslash"));
        assert_eq!(rows[0][3], s("vip,beta"));
        assert_eq!(rows[0][4], s("2024-01-02 03:04:05+00"));
        assert_eq!(rows[2][1], s("Cy \u{e9}\u{fc}"));
        assert_eq!(rows[2][2], s(""));
        assert_eq!(rows[2][5], s("99999999.99"));
        r.finish().await.unwrap();
    }
}

#[tokio::test]
async fn the_snapshot_ignores_later_writes_and_timestamps_ignore_the_session_zone() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("mysql_read_snapshot", server, &url).await;
        db.run_script(
            "SET time_zone = '+09:00';
             CREATE TABLE t (id INT NOT NULL PRIMARY KEY, at TIMESTAMP NOT NULL) ENGINE=InnoDB;
             INSERT INTO t VALUES (1, '2024-03-10 16:00:45');",
        )
        .await;
        let mut r = MysqlDataReader::connect(&db.url, None).await.unwrap();
        let before = read(
            &mut r,
            &db.name,
            "t",
            &["id", "at"],
            RowOrder::Columns(vec!["id".into()]),
        )
        .await;
        // +09:00 session wrote 16:00:45 local, which is 07:00:45 UTC.
        assert_eq!(before, vec![vec![s("1"), s("2024-03-10 07:00:45+00")]]);
        db.run_script("INSERT INTO t VALUES (2, NOW());").await;
        let after = read(
            &mut r,
            &db.name,
            "t",
            &["id"],
            RowOrder::Columns(vec!["id".into()]),
        )
        .await;
        assert_eq!(after.len(), 1);
        r.finish().await.unwrap();
        let mut again = MysqlDataReader::connect(&db.url, None).await.unwrap();
        let rows = read(
            &mut again,
            &db.name,
            "t",
            &["id"],
            RowOrder::Columns(vec!["id".into()]),
        )
        .await;
        assert_eq!(rows.len(), 2);
    }
}

#[tokio::test]
async fn tables_without_a_key_are_ordered_by_all_columns() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("mysql_read_order", server, &url).await;
        db.run_script(
            "CREATE TABLE t (a INT, b VARCHAR(10), c BLOB) ENGINE=InnoDB;
             INSERT INTO t VALUES (2, 'b', x'01'), (10, 'a', NULL), (2, 'a', x'FF'), (NULL, NULL, NULL);",
        )
        .await;
        let mut r = MysqlDataReader::connect(&db.url, None).await.unwrap();
        let rows = read(
            &mut r,
            &db.name,
            "t",
            &["a", "b", "c"],
            RowOrder::AllColumns,
        )
        .await;
        let again = read(
            &mut r,
            &db.name,
            "t",
            &["a", "b", "c"],
            RowOrder::AllColumns,
        )
        .await;
        assert_eq!(rows, again);
        assert_eq!(rows.len(), 4);
        // Text order: NULL first, then "10" before "2".
        assert_eq!(rows[0][0], None);
        assert_eq!(rows[1][0], s("10"));
        assert_eq!(rows[2][1], s("a"));
        assert_eq!(rows[3][1], s("b"));
        assert!(r.read_sequences(&[]).await.unwrap().is_empty());
        r.finish().await.unwrap();
    }
}
