//! Shared helper for the MongoDB integration tests (included via `#[path]`).
//! Creates a throw-away database `databee_it_<random>` and drops it on `Drop`. The server
//! comes from `DATABEE_TEST_MONGODB_URL` (e.g. `mongodb://127.0.0.1:27017`); a test is
//! skipped (with a notice) if it is not set.
#![allow(dead_code)]

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

use mongodb::Client;
use mongodb::bson::{Document, doc};

pub const CUSTOMERS: &str = include_str!("../fixtures/shop_mongodb/customers.ndjson");
pub const ORDERS: &str = include_str!("../fixtures/shop_mongodb/orders.ndjson");
pub const PRODUCTS: &str = include_str!("../fixtures/shop_mongodb/products.ndjson");
pub const SESSIONS: &str = include_str!("../fixtures/shop_mongodb/sessions.ndjson");

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// The configured server, or `None` (with a notice on stderr).
pub fn server() -> Option<String> {
    match std::env::var("DATABEE_TEST_MONGODB_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            let _ = writeln!(
                std::io::stderr(),
                "SKIPPED: DATABEE_TEST_MONGODB_URL is not set; MongoDB integration test did not run"
            );
            None
        }
    }
}

pub struct TestDb {
    client: Client,
    server_url: String,
    pub name: String,
    /// The server URL with the database name.
    pub url: String,
}

/// Puts the database name into a `mongodb://` URL.
pub fn with_database(server_url: &str, db: &str) -> String {
    let (base, query) = match server_url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (server_url, None),
    };
    let after_scheme = base.find("://").map_or(0, |i| i + 3);
    let end = base[after_scheme..]
        .find('/')
        .map_or(base.len(), |i| after_scheme + i);
    let mut out = format!("{}/{db}", &base[..end]);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

fn documents(ndjson: &str) -> Vec<Document> {
    ndjson
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str::<Document>(l).expect("extended JSON document"))
        .collect()
}

impl TestDb {
    pub async fn create(server_url: &str) -> TestDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "databee_it_{:x}_{:x}_{n}",
            std::process::id(),
            nanos & 0xffff_ffff
        );
        let client = Client::with_uri_str(server_url)
            .await
            .expect("connect to test server");
        TestDb {
            client,
            server_url: server_url.to_owned(),
            url: with_database(server_url, &name),
            name,
        }
    }

    pub fn db(&self) -> mongodb::Database {
        self.client.database(&self.name)
    }

    pub async fn insert(&self, collection: &str, ndjson: &str) {
        self.db()
            .collection::<Document>(collection)
            .insert_many(documents(ndjson))
            .await
            .expect("insert documents");
    }

    pub async fn command(&self, command: Document) {
        self.db()
            .run_command(command)
            .await
            .unwrap_or_else(|e| panic!("command: {e}"));
    }

    /// The `shop` fixture: customers (heterogeneous, embedded addresses), orders (ObjectId
    /// references, embedded items), products (with a `$jsonSchema` validator), sessions (TTL),
    /// a capped collection, a view and the indexes.
    pub async fn load_shop(&self) {
        self.command(doc! {
            "create": "products",
            "validator": {"$jsonSchema": {
                "bsonType": "object",
                "required": ["sku", "name", "price"],
                "properties": {
                    "sku": {"bsonType": "string", "description": "stock keeping unit"},
                    "name": {"bsonType": "string"},
                    "price": {"bsonType": ["decimal", "double", "int"]},
                    "categories": {"bsonType": "array", "items": {"bsonType": "string"}}
                }
            }},
            "validationLevel": "moderate",
            "validationAction": "error",
        })
        .await;
        self.command(doc! {"create": "audit_log", "capped": true, "size": 1048576, "max": 100})
            .await;
        self.insert("customers", CUSTOMERS).await;
        self.insert("orders", ORDERS).await;
        self.insert("products", PRODUCTS).await;
        self.insert("sessions", SESSIONS).await;
        self.command(doc! {"createIndexes": "customers", "indexes": [
            {"key": {"email": 1}, "name": "email_unique", "unique": true},
            {"key": {"status": 1, "created_at": -1}, "name": "status_created"},
            {"key": {"phone": 1}, "name": "phone_sparse", "sparse": true},
        ]})
        .await;
        self.command(doc! {"createIndexes": "orders", "indexes": [
            {"key": {"customer_id": 1}, "name": "customer_id_1"},
            {"key": {"total": 1}, "name": "paid_total", "partialFilterExpression": {"status": "paid"}},
        ]})
        .await;
        self.command(doc! {"createIndexes": "products", "indexes": [
            {"key": {"sku": 1}, "name": "sku_unique", "unique": true},
            {"key": {"name": "text", "description": "text"}, "name": "name_description_text",
             "weights": {"name": 5, "description": 1}, "default_language": "english"},
        ]})
        .await;
        self.command(doc! {"createIndexes": "sessions", "indexes": [
            {"key": {"created_at": 1}, "name": "created_ttl", "expireAfterSeconds": 3600},
        ]})
        .await;
        self.command(doc! {
            "create": "order_summaries",
            "viewOn": "orders",
            "pipeline": [{"$project": {"customer_id": 1, "total": 1}}],
        })
        .await;
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        // A client of its own: the one of the test lives on the runtime this thread blocks.
        let server_url = self.server_url.clone();
        let name = self.name.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async {
                if let Ok(client) = Client::with_uri_str(&server_url).await {
                    let _ = client.database(&name).drop().await;
                }
            });
        })
        .join();
    }
}
