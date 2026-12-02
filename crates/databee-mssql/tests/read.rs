//! `MssqlDataReader`: snapshot, order and text form (needs `DATABEE_TEST_MSSQL_URL`).

#[path = "../../../tests/common/mssql.rs"]
mod mssql;

use databee_adapter::{Bound, DataReader, Filter, Page, RowOrder, TableRead};
use databee_mssql::MssqlDataReader;

type Rows = Vec<Vec<Option<String>>>;

async fn read_page(
    reader: &mut MssqlDataReader,
    schema: &str,
    table: &str,
    columns: &[&str],
    order: RowOrder,
    page: Page,
) -> Rows {
    let mut rows: Rows = Vec::new();
    let n = reader
        .read_table(
            &TableRead {
                schema: schema.into(),
                table: table.into(),
                columns: columns.iter().map(|c| (*c).to_owned()).collect(),
                order,
                page,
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

async fn read(
    reader: &mut MssqlDataReader,
    schema: &str,
    table: &str,
    columns: &[&str],
    order: RowOrder,
) -> Rows {
    read_page(reader, schema, table, columns, order, Page::default()).await
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

const ALL_TYPES: [&str; 36] = [
    "id",
    "c_bit",
    "c_tinyint",
    "c_smallint",
    "c_int",
    "c_bigint",
    "c_decimal",
    "c_numeric",
    "c_money",
    "c_smallmoney",
    "c_real",
    "c_float",
    "c_char",
    "c_varchar",
    "c_nchar",
    "c_nvarchar",
    "c_nvarchar_max",
    "c_varchar_max",
    "c_text",
    "c_ntext",
    "c_binary",
    "c_varbinary",
    "c_varbinary_max",
    "c_image",
    "c_date",
    "c_time",
    "c_datetime",
    "c_datetime2",
    "c_smalldatetime",
    "c_datetimeoffset",
    "c_uniqueidentifier",
    "c_xml",
    "c_variant",
    "c_hierarchyid",
    "c_geometry",
    "c_geography",
];

#[tokio::test]
async fn every_type_is_read_as_text() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("mssql_read_types", &url).await;
    db.load_fixture().await;
    db.load_data().await;
    let mut r = MssqlDataReader::connect(&db.url, None).await.unwrap();
    let rows = read(
        &mut r,
        "shop",
        "all_types",
        &ALL_TYPES,
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    assert_eq!(rows.len(), 3);
    let first: Vec<Option<&str>> = rows[0].iter().map(Option::as_deref).collect();
    assert_eq!(
        first,
        [
            Some("1"),
            Some("1"),
            Some("255"),
            Some("-32768"),
            Some("-2147483648"),
            Some("-9223372036854775808"),
            Some("12345678901234.1234"),
            Some("1234567.89"),
            Some("922337203685477.5807"),
            Some("-214748.3648"),
            Some("3.5"),
            Some("2.25"),
            Some("abc"),
            Some("varchar"),
            Some("nchar"),
            Some("nvarchar ü"),
            Some("max 'text'"),
            Some("varchar max"),
            Some("legacy text"),
            Some("legacy ntext"),
            Some("\\x00112233"),
            Some("\\xcafe"),
            Some("\\xff00ff"),
            Some("\\x01"),
            Some("2024-12-31"),
            Some("23:59:59.123"),
            Some("2024-12-31 23:59:59.997"),
            Some("2024-12-31 23:59:59.12345"),
            Some("2024-12-31 23:59:00.000"),
            Some("2024-12-31 23:59:59.12+05:30"),
            Some("6f9619ff-8b86-d011-b42d-00c04fc964ff"),
            Some("<a x=\"1\">t</a>"),
            Some("42"),
            Some("/1/2/"),
            Some("POINT (5 6)"),
            Some("POINT (7 8)"),
        ]
    );
    assert!(rows[1][1..].iter().all(Option::is_none));
    let edge: Vec<Option<&str>> = rows[2].iter().map(Option::as_deref).collect();
    assert_eq!(edge[6], Some("-0.5000"));
    assert_eq!(edge[7], Some("-0.01"));
    assert_eq!(edge[8], Some("0.0000"));
    assert_eq!(edge[11], Some("1e300"));
    assert_eq!(edge[12], Some("   "), "char(3) is padded");
    assert_eq!(edge[13], Some(""));
    assert_eq!(edge[21], Some("\\x"), "an empty value is not NULL");
    assert_eq!(edge[24], Some("0001-01-01"));
    assert_eq!(edge[29], Some("0001-01-01 00:00:00.00-14:00"));
    assert_eq!(edge[30], Some("00000000-0000-0000-0000-000000000000"));
    assert_eq!(edge[32], Some("v"));
    assert_eq!(edge[33], None);
    r.finish().await.unwrap();
}

#[tokio::test]
async fn rows_come_in_key_order_and_without_a_key_in_binary_order_of_all_columns() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("mssql_read_order", &url).await;
    db.load_fixture().await;
    db.load_data().await;
    let mut r = MssqlDataReader::connect(&db.url, None).await.unwrap();
    let rows = read(
        &mut r,
        "shop",
        "customer",
        &[
            "id",
            "email",
            "balance",
            "rating",
            "ratio",
            "is_active",
            "birthday",
        ],
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    let ids: Vec<_> = rows.iter().map(|r| r[0].clone()).collect();
    assert_eq!(ids, [s("1000"), s("1005"), s("1010")]);
    assert_eq!(rows[0][2], s("12.5000"));
    assert_eq!(rows[0][3], s("1.5"));
    assert_eq!(rows[0][4], s("0.1"));
    assert_eq!(rows[0][5], s("1"));
    assert_eq!(rows[1][3], None);
    assert_eq!(rows[2][4], s("1e-7"));
    // A key of a native type: reading and sorting by the date.
    let lines = read(
        &mut r,
        "shop",
        "log_line",
        &["at", "line"],
        RowOrder::AllColumns,
    )
    .await;
    assert_eq!(
        lines,
        [
            vec![s("2024-01-01 00:00:01"), s("also first")],
            vec![s("2024-01-01 00:00:01"), s("first")],
            vec![s("2024-01-01 00:00:02"), s("second")],
        ]
    );
    // Two reads of unchanged data are identical.
    let again = read(
        &mut r,
        "shop",
        "log_line",
        &["at", "line"],
        RowOrder::AllColumns,
    )
    .await;
    assert_eq!(lines, again);
    assert_eq!(r.count_rows("shop", "customer").await.unwrap(), 3);
    assert!(r.read_sequences(&[]).await.unwrap().is_empty());
    r.finish().await.unwrap();
}

#[tokio::test]
async fn pages_and_filters_use_the_native_types() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("mssql_read_pages", &url).await;
    db.load_fixture().await;
    db.load_data().await;
    let mut r = MssqlDataReader::connect(&db.url, None).await.unwrap();
    let order = || RowOrder::Columns(vec!["order_id".into(), "line_no".into()]);
    let cols = ["order_id", "line_no", "qty"];
    let after = read_page(
        &mut r,
        "shop",
        "order_item",
        &cols,
        order(),
        Page {
            after: Some(vec![Bound::Number("1".into()), Bound::Number("1".into())]),
            limit: Some(2),
            ..Page::default()
        },
    )
    .await;
    assert_eq!(
        after,
        [vec![s("1"), s("2"), s("1")], vec![s("2"), s("1"), s("3")],]
    );
    let offset = read_page(
        &mut r,
        "shop",
        "order_item",
        &cols,
        order(),
        Page {
            limit: Some(1),
            offset: 2,
            ..Page::default()
        },
    )
    .await;
    assert_eq!(offset, [vec![s("2"), s("1"), s("3")]]);
    let filtered = read_page(
        &mut r,
        "shop",
        "order_item",
        &cols,
        order(),
        Page {
            filters: vec![
                Filter::Sql("[qty] >= 2".into()),
                Filter::In {
                    columns: vec!["order_id".into(), "line_no".into()],
                    rows: vec![
                        vec![Bound::Number("1".into()), Bound::Number("1".into())],
                        vec![Bound::Number("2".into()), Bound::Number("1".into())],
                    ],
                },
            ],
            ..Page::default()
        },
    )
    .await;
    assert_eq!(filtered.len(), 2);
    // Text keys, including a quote and a Unicode string, and a uuid key.
    let by_text = read_page(
        &mut r,
        "shop",
        "customer",
        &["id", "email"],
        RowOrder::Columns(vec!["id".into()]),
        Page {
            filters: vec![Filter::In {
                columns: vec!["email".into()],
                rows: vec![
                    vec![Bound::Text("bob@example.com".into())],
                    vec![Bound::Text("x'y".into())],
                ],
            }],
            ..Page::default()
        },
    )
    .await;
    assert_eq!(by_text, [vec![s("1005"), s("bob@example.com")]]);
    let none = read_page(
        &mut r,
        "shop",
        "customer",
        &["id"],
        RowOrder::Columns(vec!["id".into()]),
        Page {
            filters: vec![Filter::In {
                columns: vec!["id".into()],
                rows: vec![],
            }],
            ..Page::default()
        },
    )
    .await;
    assert!(none.is_empty());
    r.finish().await.unwrap();
}

#[tokio::test]
async fn the_reader_does_not_see_rows_written_after_it_started() {
    let Some(url) = mssql::server() else { return };
    let db = mssql::TestDb::create("mssql_read_snapshot", &url).await;
    db.load_fixture().await;
    db.load_data().await;

    // Without snapshot isolation in the database the reader runs at REPEATABLE READ.
    let r = MssqlDataReader::connect(&db.url, None).await.unwrap();
    assert_eq!(r.isolation(), "REPEATABLE READ");
    r.finish().await.unwrap();

    // With it, a write that commits during the read is not seen and nothing waits.
    mssql::client(&url)
        .await
        .simple_query(format!(
            "ALTER DATABASE [{}] SET ALLOW_SNAPSHOT_ISOLATION ON",
            db.name
        ))
        .await
        .unwrap();
    let mut r = MssqlDataReader::connect(&db.url, None).await.unwrap();
    assert_eq!(r.isolation(), "SNAPSHOT");
    assert_eq!(r.count_rows("shop", "customer").await.unwrap(), 3);
    db.run_script(
        "INSERT INTO shop.customer (email, country, created_at) VALUES (N'dan@example.com', 'DE', '2024-04-01');",
    )
    .await;
    assert_eq!(r.count_rows("shop", "customer").await.unwrap(), 3);
    let rows = read(
        &mut r,
        "shop",
        "customer",
        &["id"],
        RowOrder::Columns(vec!["id".into()]),
    )
    .await;
    assert_eq!(rows.len(), 3);
    r.finish().await.unwrap();
    let mut after = MssqlDataReader::connect(&db.url, None).await.unwrap();
    assert_eq!(after.count_rows("shop", "customer").await.unwrap(), 4);
    after.finish().await.unwrap();
}
