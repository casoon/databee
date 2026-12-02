//! Helpers shared by the tests: the `shop` fixture documents as extended JSON.

#![allow(dead_code)]

use databee_mongodb::{ObjStats, Val};
use serde_json::Value;

pub const CUSTOMERS: &str =
    include_str!("../../../../tests/fixtures/shop_mongodb/customers.ndjson");
pub const ORDERS: &str = include_str!("../../../../tests/fixtures/shop_mongodb/orders.ndjson");
pub const PRODUCTS: &str = include_str!("../../../../tests/fixtures/shop_mongodb/products.ndjson");
pub const SESSIONS: &str = include_str!("../../../../tests/fixtures/shop_mongodb/sessions.ndjson");

/// Converts relaxed extended JSON into the value form of the inference.
pub fn val(v: &Value) -> Val {
    match v {
        Value::Null => Val::Null,
        Value::Bool(_) => Val::Bool,
        Value::Number(n) if n.is_i64() => {
            if i32::try_from(n.as_i64().unwrap()).is_ok() {
                Val::Int32
            } else {
                Val::Int64
            }
        }
        Value::Number(_) => Val::Double,
        Value::String(_) => Val::String,
        Value::Array(a) => Val::Array(a.iter().map(val).collect()),
        Value::Object(o) => {
            if let Some(Value::String(hex)) = o.get("$oid") {
                let mut bytes = [0u8; 12];
                for (i, b) in bytes.iter_mut().enumerate() {
                    *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
                }
                Val::ObjectId(bytes)
            } else if o.contains_key("$date") {
                Val::Date
            } else if o.contains_key("$numberDecimal") {
                Val::Decimal
            } else if o.contains_key("$numberLong") {
                Val::Int64
            } else {
                Val::Doc(o.iter().map(|(k, v)| (k.clone(), val(v))).collect())
            }
        }
    }
}

/// The statistics of the documents of `ndjson`, in file order.
pub fn stats(ndjson: &str) -> (ObjStats, u64) {
    let mut s = ObjStats::default();
    let mut n = 0;
    for line in ndjson.lines().filter(|l| !l.is_empty()) {
        let Val::Doc(fields) = val(&serde_json::from_str::<Value>(line).unwrap()) else {
            panic!("a document");
        };
        s.add(&fields);
        n += 1;
    }
    (s, n)
}
