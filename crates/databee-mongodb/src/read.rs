//! Reads the documents of a collection as canonical relaxed Extended JSON, one value per
//! document, ordered by `_id`.

use databee_adapter::{AdapterError, DataReader, RowSink, SequenceState, TableRead};
use futures_util::StreamExt;
use mongodb::Client;
use mongodb::bson::{Bson, Document, doc};

use crate::introspect::{connect_client, query_err};

pub struct MongodbDataReader {
    client: Client,
}

impl MongodbDataReader {
    /// Connects with `url` (`password`, if given, replaces any password in it). Error
    /// messages never contain `password`. The read is not a snapshot: MongoDB offers one only
    /// in a transaction, which a standalone server does not have.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let (client, _) = connect_client(url, password).await?;
        Ok(MongodbDataReader { client })
    }

    /// Nothing was written and no snapshot is held.
    pub async fn finish(self) -> Result<(), AdapterError> {
        Ok(())
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push_str(&serde_json::to_string(s).expect("a string serializes"));
}

fn write_bson(b: &Bson, out: &mut String) {
    match b {
        Bson::Document(d) => write_document(d, out),
        Bson::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_bson(item, out);
            }
            out.push(']');
        }
        other => out.push_str(
            &serde_json::to_string(&other.clone().into_relaxed_extjson()).expect("JSON serializes"),
        ),
    }
}

fn write_document(d: &Document, out: &mut String) {
    out.push('{');
    for (i, (k, v)) in d.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_json_string(k, out);
        out.push(':');
        write_bson(v, out);
    }
    out.push('}');
}

/// The document as canonical relaxed Extended JSON: keys in document order, no whitespace.
pub fn relaxed_json(d: &Document) -> String {
    let mut out = String::new();
    write_document(d, &mut out);
    out
}

impl DataReader for MongodbDataReader {
    /// Delivers one value per document: its relaxed Extended JSON. `table.columns` is not
    /// used; `table.page.after` is not supported.
    async fn read_table(
        &mut self,
        table: &TableRead,
        sink: RowSink<'_>,
    ) -> Result<u64, AdapterError> {
        if table.page.after.is_some() || !table.page.filters.is_empty() {
            return Err(AdapterError::Query(
                "reading a collection after a key or with a filter is not supported".to_owned(),
            ));
        }
        let coll = self
            .client
            .database(&table.schema)
            .collection::<Document>(&table.table);
        let mut find = coll.find(doc! {}).sort(doc! {"_id": 1});
        if table.page.offset > 0 {
            find = find.skip(table.page.offset);
        }
        if let Some(limit) = table.page.limit {
            find = find.limit(limit as i64);
        }
        let mut cursor = find.await.map_err(query_err)?;
        let mut count = 0u64;
        while let Some(d) = cursor.next().await {
            let text = relaxed_json(&d.map_err(query_err)?);
            sink(&[Some(text.as_str())])?;
            count += 1;
        }
        Ok(count)
    }

    async fn count_rows(&mut self, schema: &str, table: &str) -> Result<u64, AdapterError> {
        self.client
            .database(schema)
            .collection::<Document>(table)
            .count_documents(doc! {})
            .await
            .map_err(query_err)
    }

    /// MongoDB has no sequences.
    async fn read_sequences(
        &mut self,
        _tables: &[(String, String)],
    ) -> Result<Vec<SequenceState>, AdapterError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{DateTime, oid::ObjectId};

    #[test]
    fn relaxed_json_keeps_the_order_and_types() {
        let d = doc! {
            "z": 1,
            "a": {"n": 2_i64, "list": [1.5, "x", Bson::Null]},
            "when": DateTime::from_millis(1_700_000_000_000),
            "id": ObjectId::parse_str("5f0000000000000000000001").unwrap(),
            "nan": f64::NAN,
        };
        assert_eq!(
            relaxed_json(&d),
            r#"{"z":1,"a":{"n":2,"list":[1.5,"x",null]},"when":{"$date":"2023-11-14T22:13:20Z"},"id":{"$oid":"5f0000000000000000000001"},"nan":{"$numberDouble":"NaN"}}"#
        );
    }
}
