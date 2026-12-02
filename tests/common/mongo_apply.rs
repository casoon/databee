//! Runs the commands of a generated `mongosh` script through the driver (included via
//! `#[path]` by the tests that apply a script to an empty database).
#![allow(dead_code)]

use databee_mongodb::Command;
use mongodb::bson::{Bson, Document, doc};

/// Applies the commands to the database `target` instead of the one they name.
pub async fn apply(db: &crate::mongo::TestDb, commands: &[Command]) {
    for c in commands {
        match c {
            Command::Create {
                collection,
                options,
                ..
            } => {
                let mut cmd = doc! {"create": collection.as_str()};
                let opts = mongodb::bson::to_document(options).expect("options");
                cmd.extend(opts);
                db.command(cmd).await;
            }
            Command::CreateIndex {
                collection,
                keys,
                options,
                ..
            } => {
                let mut key = Document::new();
                for (k, v) in keys {
                    key.insert(k.clone(), mongodb::bson::to_bson(v).expect("direction"));
                }
                let mut spec = doc! {"key": key};
                spec.extend(mongodb::bson::to_document(options).expect("index options"));
                db.command(doc! {
                    "createIndexes": collection.as_str(),
                    "indexes": [Bson::Document(spec)],
                })
                .await;
            }
        }
    }
}
