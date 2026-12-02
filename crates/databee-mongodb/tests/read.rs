//! Reading documents as relaxed Extended JSON (needs `DATABEE_TEST_MONGODB_URL`).

#[path = "../../../tests/common/mongo.rs"]
mod mongo;

use databee_adapter::{Bound, DataReader, Page, RowOrder, TableRead};
use databee_mongodb::MongodbDataReader;
use serde_json::Value;

fn request(db: &mongo::TestDb, collection: &str, page: Page) -> TableRead {
    TableRead {
        schema: db.name.clone(),
        table: collection.to_owned(),
        columns: Vec::new(),
        order: RowOrder::Columns(vec!["_id".to_owned()]),
        page,
    }
}

async fn read(reader: &mut MongodbDataReader, table: &TableRead) -> Vec<String> {
    let mut lines = Vec::new();
    let n = reader
        .read_table(table, &mut |values| {
            assert_eq!(values.len(), 1);
            lines.push(values[0].unwrap().to_owned());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(n as usize, lines.len());
    lines
}

#[tokio::test]
async fn documents_come_as_relaxed_extended_json_ordered_by_id() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let mut reader = MongodbDataReader::connect(&db.url, None).await.unwrap();
    assert_eq!(reader.count_rows(&db.name, "orders").await.unwrap(), 6);

    let lines = read(&mut reader, &request(&db, "orders", Page::default())).await;
    assert_eq!(lines.len(), 6);
    // The first order exactly as stored: key order kept, relaxed types.
    assert_eq!(
        lines[0],
        r#"{"_id":{"$oid":"d00000000000000000000001"},"customer_id":{"$oid":"c00000000000000000000001"},"placed_at":{"$date":"2024-03-01T12:00:00Z"},"status":"paid","total":{"$numberDecimal":"148.90"},"items":[{"product_id":{"$oid":"e00000000000000000000001"},"qty":1,"unit_price":129.9},{"product_id":{"$oid":"e00000000000000000000002"},"qty":2,"unit_price":9.5}],"shipping":{"method":"express","address":{"city":"London"}}}"#
    );
    let ids: Vec<String> = lines
        .iter()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["_id"]["$oid"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
    // Null stays null, not missing.
    let second: Value = serde_json::from_str(&lines[1]).unwrap();
    assert_eq!(second["coupon"], Value::Null);
    assert!(second.as_object().unwrap().contains_key("coupon"));

    // Two reads of unchanged data are identical.
    assert_eq!(
        lines,
        read(&mut reader, &request(&db, "orders", Page::default())).await
    );

    // A page.
    let page = Page {
        offset: 2,
        limit: Some(2),
        ..Page::default()
    };
    let part = read(&mut reader, &request(&db, "orders", page)).await;
    assert_eq!(part, lines[2..4]);
    reader.finish().await.unwrap();
}

#[tokio::test]
async fn reading_after_a_key_is_refused() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let mut reader = MongodbDataReader::connect(&db.url, None).await.unwrap();
    let page = Page {
        after: Some(vec![Bound::Text("x".into())]),
        ..Page::default()
    };
    let err = reader
        .read_table(&request(&db, "orders", page), &mut |_| Ok(()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not supported"), "{err}");
}

#[tokio::test]
async fn a_wrong_server_is_a_connection_error_without_the_password() {
    let err = MongodbDataReader::connect(
        "mongodb://user:s3cret@127.0.0.1:1/?serverSelectionTimeoutMS=500",
        Some("hunter2"),
    )
    .await
    .map(|_| ())
    .unwrap_err();
    let text = err.to_string();
    assert!(text.starts_with("connection failed"), "{text}");
    assert!(
        !text.contains("hunter2") && !text.contains("s3cret"),
        "{text}"
    );
}
