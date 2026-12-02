//! Data rules of the document strategies (pure): how one document becomes rows of the target
//! tables (`explode`) and how rows become documents again (`assemble`). The rules are data
//! (`transform/data-rules.json`, key `documents`); running them against databases is the
//! business of a data migration, not of this crate.
//!
//! Values travel as `serde_json::Value`. Documents are relaxed Extended JSON as the
//! MongoDB reader delivers them (`{"$oid": "…"}`, `{"$date": "…"}`, `{"$numberDecimal": "…"}`);
//! a row holds plain values, extended JSON wrappers of simple values are removed.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// One row: column name to value (`null` for NULL).
pub type Row = BTreeMap<String, Value>;
/// Rows by target table (`namespace.table`).
pub type Rows = BTreeMap<String, Vec<Row>>;

/// The data rules of both directions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentPlan {
    /// Document to rows: one entry per target table, parents before children.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to_rows: Vec<RowSource>,
    /// Rows to document: one entry per target collection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to_documents: Vec<DocumentAssembly>,
}

impl DocumentPlan {
    pub fn is_empty(&self) -> bool {
        self.to_rows.is_empty() && self.to_documents.is_empty()
    }
}

/// What the container of a row looks like in the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// The document itself (one row per document).
    Document,
    /// An embedded object (at most one row per parent).
    Object,
    /// An array (one row per element, numbered by the ordinal column).
    Array,
}

/// How a value is converted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A simple value; Extended JSON wrappers are removed (`$oid`, `$date`, `$numberDecimal`,
    /// `$numberLong`, `$uuid`, `$binary`).
    #[default]
    Scalar,
    /// The value stays a JSON document (a `jsonb` column).
    Json,
    /// Every value as text (strings as they are, other values as JSON text).
    Text,
}

/// A key column that repeats a column of the parent row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyCopy {
    /// The column of this table.
    pub column: String,
    /// The column of the parent table.
    pub parent_column: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowColumn {
    pub column: String,
    /// Path to the value in the element; empty for the element itself (an array of simple
    /// values).
    pub path: Vec<String>,
    #[serde(default, skip_serializing_if = "is_scalar")]
    pub kind: Kind,
}

fn is_scalar(k: &Kind) -> bool {
    *k == Kind::Scalar
}

/// How the rows of one target table are cut out of a document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowSource {
    /// Target table, `namespace.table`.
    pub table: String,
    /// Source collection, `namespace.collection`.
    pub collection: String,
    /// The table of the parent row; the path is relative to the parent's element. `None`:
    /// the path starts at the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Path to the object or array; empty for the document itself.
    pub path: Vec<String>,
    pub shape: Shape,
    /// Key columns that repeat the parent's columns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_key: Vec<KeyCopy>,
    /// Column that numbers the elements of an array, counting from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<String>,
    pub columns: Vec<RowColumn>,
}

/// How a document is put together from the rows of a table and the tables embedded in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentAssembly {
    /// Target collection, `namespace.collection`.
    pub collection: String,
    /// The table of the documents (one document per row).
    pub table: String,
    pub fields: Vec<DocField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embeds: Vec<Embed>,
}

/// How a value becomes a field of the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wrap {
    #[default]
    AsIs,
    /// A timestamp text becomes `{"$date": …}`.
    Date,
    /// A decimal text becomes `{"$numberDecimal": …}`.
    Decimal,
    /// A hex string becomes `{"$oid": …}`.
    ObjectId,
    /// A JSON text becomes the JSON value.
    Json,
    /// A 64-bit integer becomes `{"$numberLong": …}`, so the server stores a `long`.
    Long,
    /// A number becomes `{"$numberDouble": …}`, so the server stores a `double`.
    Double,
}

fn is_as_is(w: &Wrap) -> bool {
    *w == Wrap::AsIs
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocField {
    /// Name in the document.
    pub field: String,
    pub column: String,
    #[serde(default, skip_serializing_if = "is_as_is")]
    pub wrap: Wrap,
    /// A NULL leaves the field out (an optional field) instead of writing `null`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omit_null: bool,
}

/// Rows of a table embedded in the document of its parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Embed {
    pub table: String,
    /// The field of the parent object that holds the rows.
    pub field: String,
    /// `Object` (one row), `Array` (all rows).
    pub shape: Shape,
    /// The rows belong to a parent row when these columns equal the parent's.
    pub group_by: Vec<KeyCopy>,
    /// Order of the array elements (column names, ascending).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order_by: Vec<String>,
    /// A junction table: the array holds only the values of this column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values_of: Option<String>,
    /// How those values become values of the array.
    #[serde(default, skip_serializing_if = "is_as_is")]
    pub values_wrap: Wrap,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<DocField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embeds: Vec<Embed>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocError {
    /// The plan names a table or collection it does not contain.
    Plan(String),
    /// A value does not fit the rule.
    Value(String),
}

impl std::fmt::Display for DocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DocError::Plan(m) | DocError::Value(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for DocError {}

fn at<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = value;
    for key in path {
        cur = cur.as_object()?.get(key)?;
    }
    Some(cur)
}

/// Removes the Extended JSON wrapper of a simple value.
pub fn unwrap_scalar(v: &Value) -> Value {
    match v {
        Value::Array(items) => Value::Array(items.iter().map(unwrap_scalar).collect()),
        Value::Object(map) if map.len() == 1 => {
            let (key, inner) = map.iter().next().expect("one entry");
            match key.as_str() {
                "$oid" | "$numberDecimal" | "$uuid" | "$symbol" | "$code" => inner.clone(),
                "$numberInt" | "$numberLong" => inner
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .map_or_else(|| inner.clone(), |n| json!(n)),
                "$numberDouble" => inner
                    .as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .map_or_else(|| inner.clone(), |n| json!(n)),
                "$binary" => match inner.get("base64").and_then(Value::as_str) {
                    Some(b64) => json!(format!("\\x{}", hex_of_base64(b64))),
                    None => v.clone(),
                },
                "$date" => match inner {
                    Value::Object(d) => d
                        .get("$numberLong")
                        .cloned()
                        .unwrap_or_else(|| inner.clone()),
                    other => other.clone(),
                },
                _ => v.clone(),
            }
        }
        other => other.clone(),
    }
}

fn hex_of_base64(text: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits: u32 = 0;
    let mut n = 0;
    let mut out = String::new();
    for c in text.bytes().filter(|c| *c != b'=') {
        let Some(v) = ALPHABET.iter().position(|a| *a == c) else {
            continue;
        };
        bits = (bits << 6) | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push_str(&format!("{:02x}", (bits >> n) & 0xff));
            bits &= (1 << n) - 1;
        }
    }
    out
}

fn convert(v: Option<&Value>, kind: Kind) -> Value {
    let Some(v) = v else {
        return Value::Null;
    };
    if v.is_null() {
        return Value::Null;
    }
    match kind {
        Kind::Scalar => unwrap_scalar(v),
        Kind::Json => v.clone(),
        Kind::Text => match unwrap_scalar(v) {
            Value::String(s) => Value::String(s),
            other => Value::String(other.to_string()),
        },
    }
}

/// Cuts the rows of the tables of `collection` out of one document.
pub fn explode(doc: &Value, collection: &str, plan: &DocumentPlan) -> Result<Rows, DocError> {
    let mut out: Rows = BTreeMap::new();
    let roots: Vec<&RowSource> = plan
        .to_rows
        .iter()
        .filter(|s| s.parent.is_none() && s.collection == collection)
        .collect();
    if roots.is_empty() {
        return Err(DocError::Plan(format!(
            "the plan has no table for the collection {collection}"
        )));
    }
    for s in roots {
        walk(plan, s, doc, None, &mut out)?;
    }
    Ok(out)
}

fn walk(
    plan: &DocumentPlan,
    s: &RowSource,
    container: &Value,
    parent: Option<&Row>,
    out: &mut Rows,
) -> Result<(), DocError> {
    let target = if s.path.is_empty() {
        Some(container)
    } else {
        at(container, &s.path)
    };
    let elements: Vec<(usize, &Value)> = match (s.shape, target) {
        (_, None) | (_, Some(Value::Null)) => Vec::new(),
        (Shape::Array, Some(Value::Array(items))) => items.iter().enumerate().collect(),
        (Shape::Array, Some(other)) => {
            return Err(DocError::Value(format!(
                "{} expects an array at {}, found {}",
                s.table,
                s.path.join("."),
                kind_of(other)
            )));
        }
        (_, Some(one)) => vec![(0, one)],
    };
    for (i, element) in elements {
        let mut row = Row::new();
        for k in &s.parent_key {
            let value = parent
                .and_then(|p| p.get(&k.parent_column))
                .cloned()
                .ok_or_else(|| {
                    DocError::Plan(format!(
                        "{}: the parent row of {} has no column {}",
                        s.table,
                        s.parent.as_deref().unwrap_or("the document"),
                        k.parent_column
                    ))
                })?;
            row.insert(k.column.clone(), value);
        }
        if let Some(ordinal) = &s.ordinal {
            row.insert(ordinal.clone(), json!(i));
        }
        for c in &s.columns {
            let v = if c.path.is_empty() {
                Some(element)
            } else {
                at(element, &c.path)
            };
            row.insert(c.column.clone(), convert(v, c.kind));
        }
        for child in plan
            .to_rows
            .iter()
            .filter(|c| c.parent.as_deref() == Some(&s.table))
        {
            walk(plan, child, element, Some(&row), out)?;
        }
        out.entry(s.table.clone()).or_default().push(row);
    }
    Ok(())
}

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn wrap(v: &Value, how: Wrap) -> Result<Value, DocError> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    let text = || {
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
    };
    Ok(match how {
        Wrap::AsIs => v.clone(),
        Wrap::Date => json!({ "$date": text() }),
        Wrap::Decimal => json!({ "$numberDecimal": text() }),
        Wrap::ObjectId => json!({ "$oid": text() }),
        Wrap::Long => json!({ "$numberLong": text() }),
        Wrap::Double => json!({ "$numberDouble": text() }),
        Wrap::Json => match v {
            Value::String(s) => serde_json::from_str(s)
                .map_err(|e| DocError::Value(format!("`{s}` is not JSON: {e}")))?,
            other => other.clone(),
        },
    })
}

fn put_fields(
    fields: &[DocField],
    row: &Row,
    doc: &mut Map<String, Value>,
) -> Result<(), DocError> {
    for f in fields {
        let v = row
            .get(&f.column)
            .ok_or_else(|| DocError::Plan(format!("the row has no column {}", f.column)))?;
        if v.is_null() && f.omit_null {
            continue;
        }
        doc.insert(f.field.clone(), wrap(v, f.wrap)?);
    }
    Ok(())
}

fn compare(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .partial_cmp(&y.as_f64())
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
        (Value::Null, _) => std::cmp::Ordering::Less,
        (_, Value::Null) => std::cmp::Ordering::Greater,
        _ => a.to_string().cmp(&b.to_string()),
    }
}

fn embed_into(
    embeds: &[Embed],
    parent: &Row,
    rows: &Rows,
    doc: &mut Map<String, Value>,
) -> Result<(), DocError> {
    for e in embeds {
        let table = rows.get(&e.table).map(Vec::as_slice).unwrap_or(&[]);
        let mut matching: Vec<&Row> = table
            .iter()
            .filter(|r| {
                e.group_by.iter().all(|k| {
                    r.get(&k.column) == parent.get(&k.parent_column) && r.get(&k.column).is_some()
                })
            })
            .collect();
        matching.sort_by(|a, b| {
            for c in &e.order_by {
                let o = compare(
                    a.get(c).unwrap_or(&Value::Null),
                    b.get(c).unwrap_or(&Value::Null),
                );
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            std::cmp::Ordering::Equal
        });
        let build = |r: &Row| -> Result<Value, DocError> {
            let mut obj = Map::new();
            put_fields(&e.fields, r, &mut obj)?;
            embed_into(&e.embeds, r, rows, &mut obj)?;
            Ok(Value::Object(obj))
        };
        match e.shape {
            Shape::Array => {
                let items = match &e.values_of {
                    Some(col) => matching
                        .iter()
                        .map(|r| wrap(r.get(col).unwrap_or(&Value::Null), e.values_wrap))
                        .collect::<Result<Vec<_>, DocError>>()?,
                    None => matching
                        .iter()
                        .map(|r| build(r))
                        .collect::<Result<Vec<_>, _>>()?,
                };
                doc.insert(e.field.clone(), Value::Array(items));
            }
            _ => {
                if let Some(r) = matching.first() {
                    doc.insert(e.field.clone(), build(r)?);
                }
            }
        }
    }
    Ok(())
}

/// Puts the documents of a collection together from the rows of its tables; one document per
/// row of the root table, in the order of the rows.
pub fn assemble(rows: &Rows, plan: &DocumentAssembly) -> Result<Vec<Value>, DocError> {
    let root = rows.get(&plan.table).map(Vec::as_slice).unwrap_or(&[]);
    root.iter()
        .map(|r| {
            let mut doc = Map::new();
            put_fields(&plan.fields, r, &mut doc)?;
            embed_into(&plan.embeds, r, rows, &mut doc)?;
            Ok(Value::Object(doc))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(table: &str, parent: Option<&str>, path: &[&str], shape: Shape) -> RowSource {
        RowSource {
            table: table.into(),
            collection: "shop.orders".into(),
            parent: parent.map(str::to_owned),
            path: path.iter().map(|s| (*s).to_owned()).collect(),
            shape,
            parent_key: vec![],
            ordinal: None,
            columns: vec![],
        }
    }

    fn col(column: &str, path: &[&str], kind: Kind) -> RowColumn {
        RowColumn {
            column: column.into(),
            path: path.iter().map(|s| (*s).to_owned()).collect(),
            kind,
        }
    }

    fn plan() -> DocumentPlan {
        let mut orders = rule("shop.orders", None, &[], Shape::Document);
        orders.columns = vec![
            col("_id", &["_id"], Kind::Scalar),
            col("total", &["total"], Kind::Scalar),
            col("shipping_method", &["shipping", "method"], Kind::Scalar),
            col("meta", &["meta"], Kind::Json),
        ];
        let mut items = rule(
            "shop.orders_items",
            Some("shop.orders"),
            &["items"],
            Shape::Array,
        );
        items.parent_key = vec![KeyCopy {
            column: "orders_id".into(),
            parent_column: "_id".into(),
        }];
        items.ordinal = Some("ordinal".into());
        items.columns = vec![
            col("product_id", &["product_id"], Kind::Scalar),
            col("qty", &["qty"], Kind::Scalar),
            col("unit_price", &["unit_price"], Kind::Text),
        ];
        let mut tags = rule(
            "shop.orders_tags",
            Some("shop.orders"),
            &["tags"],
            Shape::Array,
        );
        tags.parent_key = items.parent_key.clone();
        tags.ordinal = Some("ordinal".into());
        tags.columns = vec![col("value", &[], Kind::Scalar)];
        DocumentPlan {
            to_rows: vec![orders, items, tags],
            to_documents: vec![],
        }
    }

    fn document() -> Value {
        json!({
            "_id": {"$oid": "d00000000000000000000001"},
            "total": {"$numberDecimal": "148.90"},
            "shipping": {"method": "express"},
            "meta": {"gift": true, "n": [1, 2]},
            "items": [
                {"product_id": {"$oid": "e00000000000000000000001"}, "qty": {"$numberLong": "1"}, "unit_price": 129.9},
                {"product_id": {"$oid": "e00000000000000000000002"}, "qty": 2, "unit_price": 9}
            ],
            "tags": ["a", "b"]
        })
    }

    #[test]
    fn a_document_is_cut_into_rows_with_parent_key_and_ordinal() {
        let rows = explode(&document(), "shop.orders", &plan()).unwrap();
        assert_eq!(rows.len(), 3);
        let order = &rows["shop.orders"][0];
        assert_eq!(order["_id"], "d00000000000000000000001");
        assert_eq!(order["total"], "148.90");
        assert_eq!(order["shipping_method"], "express");
        assert_eq!(order["meta"], json!({"gift": true, "n": [1, 2]}));
        let items = &rows["shop.orders_items"];
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["orders_id"], "d00000000000000000000001");
        assert_eq!(items[0]["ordinal"], 0);
        assert_eq!(items[1]["ordinal"], 1);
        assert_eq!(items[0]["product_id"], "e00000000000000000000001");
        assert_eq!(items[0]["qty"], 1);
        assert_eq!(items[0]["unit_price"], "129.9");
        assert_eq!(rows["shop.orders_tags"][1]["value"], "b");
    }

    #[test]
    fn missing_and_null_parts_give_no_rows_and_null_columns() {
        let doc = json!({"_id": {"$oid": "d00000000000000000000002"}, "items": null});
        let rows = explode(&doc, "shop.orders", &plan()).unwrap();
        assert!(!rows.contains_key("shop.orders_items"));
        assert!(!rows.contains_key("shop.orders_tags"));
        assert_eq!(rows["shop.orders"][0]["total"], Value::Null);
        assert_eq!(rows["shop.orders"][0]["shipping_method"], Value::Null);
    }

    #[test]
    fn a_wrong_shape_and_an_unknown_collection_are_errors() {
        let doc = json!({"_id": 1, "items": {"a": 1}});
        assert!(explode(&doc, "shop.orders", &plan()).is_err());
        assert!(explode(&doc, "shop.nothing", &plan()).is_err());
    }

    #[test]
    fn extended_json_scalars_are_unwrapped_and_binary_becomes_hex() {
        assert_eq!(
            unwrap_scalar(&json!({"$date": "2024-03-01T12:00:00Z"})),
            "2024-03-01T12:00:00Z"
        );
        assert_eq!(unwrap_scalar(&json!({"$date": {"$numberLong": "1"}})), "1");
        assert_eq!(unwrap_scalar(&json!({"$numberDouble": "1.5"})), 1.5);
        assert_eq!(
            unwrap_scalar(&json!({"$binary": {"base64": "AQID", "subType": "00"}})),
            "\\x010203"
        );
        assert_eq!(unwrap_scalar(&json!({"a": 1})), json!({"a": 1}));
    }

    fn assembly() -> DocumentAssembly {
        DocumentAssembly {
            collection: "shop.customers".into(),
            table: "shop.customers".into(),
            fields: vec![
                DocField {
                    field: "_id".into(),
                    column: "id".into(),
                    wrap: Wrap::AsIs,
                    omit_null: false,
                },
                DocField {
                    field: "created_at".into(),
                    column: "created_at".into(),
                    wrap: Wrap::Date,
                    omit_null: false,
                },
                DocField {
                    field: "phone".into(),
                    column: "phone".into(),
                    wrap: Wrap::AsIs,
                    omit_null: true,
                },
            ],
            embeds: vec![Embed {
                table: "shop.orders".into(),
                field: "orders".into(),
                shape: Shape::Array,
                group_by: vec![KeyCopy {
                    column: "customer_id".into(),
                    parent_column: "id".into(),
                }],
                order_by: vec!["id".into()],
                values_of: None,
                values_wrap: Wrap::AsIs,
                fields: vec![
                    DocField {
                        field: "id".into(),
                        column: "id".into(),
                        wrap: Wrap::AsIs,
                        omit_null: false,
                    },
                    DocField {
                        field: "total".into(),
                        column: "total".into(),
                        wrap: Wrap::Decimal,
                        omit_null: false,
                    },
                ],
                embeds: vec![],
            }],
        }
    }

    fn row(pairs: &[(&str, Value)]) -> Row {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn rows_are_grouped_into_documents_in_key_order() {
        let mut rows = Rows::new();
        rows.insert(
            "shop.customers".into(),
            vec![
                row(&[
                    ("id", json!(1)),
                    ("created_at", json!("2024-01-01T10:00:00Z")),
                    ("phone", Value::Null),
                ]),
                row(&[
                    ("id", json!(2)),
                    ("created_at", json!("2024-01-02T10:00:00Z")),
                    ("phone", json!("+1")),
                ]),
            ],
        );
        rows.insert(
            "shop.orders".into(),
            vec![
                row(&[
                    ("id", json!(11)),
                    ("customer_id", json!(1)),
                    ("total", json!("5.00")),
                ]),
                row(&[
                    ("id", json!(10)),
                    ("customer_id", json!(1)),
                    ("total", json!("1.50")),
                ]),
                row(&[
                    ("id", json!(12)),
                    ("customer_id", json!(2)),
                    ("total", json!("7.25")),
                ]),
            ],
        );
        let docs = assemble(&rows, &assembly()).unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(
            docs[0],
            json!({
                "_id": 1,
                "created_at": {"$date": "2024-01-01T10:00:00Z"},
                "orders": [
                    {"id": 10, "total": {"$numberDecimal": "1.50"}},
                    {"id": 11, "total": {"$numberDecimal": "5.00"}}
                ]
            })
        );
        assert_eq!(docs[1]["phone"], "+1");
        assert_eq!(docs[1]["orders"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_customer_without_orders_gets_an_empty_array_and_a_junction_holds_only_keys() {
        let mut a = assembly();
        a.embeds.push(Embed {
            table: "shop.customer_tags".into(),
            field: "tag_ids".into(),
            shape: Shape::Array,
            group_by: vec![KeyCopy {
                column: "customer_id".into(),
                parent_column: "id".into(),
            }],
            order_by: vec!["tag_id".into()],
            values_of: Some("tag_id".into()),
            values_wrap: Wrap::AsIs,
            fields: vec![],
            embeds: vec![],
        });
        let mut rows = Rows::new();
        rows.insert(
            "shop.customers".into(),
            vec![row(&[
                ("id", json!(1)),
                ("created_at", json!("2024-01-01T10:00:00Z")),
                ("phone", Value::Null),
            ])],
        );
        rows.insert(
            "shop.customer_tags".into(),
            vec![
                row(&[("customer_id", json!(1)), ("tag_id", json!(9))]),
                row(&[("customer_id", json!(1)), ("tag_id", json!(3))]),
            ],
        );
        let docs = assemble(&rows, &a).unwrap();
        assert_eq!(docs[0]["orders"], json!([]));
        assert_eq!(docs[0]["tag_ids"], json!([3, 9]));
        assert!(docs[0].get("phone").is_none());
    }

    #[test]
    fn rows_survive_a_round_trip_through_a_document() {
        let rows = explode(&document(), "shop.orders", &plan()).unwrap();
        let back = DocumentAssembly {
            collection: "shop.orders".into(),
            table: "shop.orders".into(),
            fields: vec![
                DocField {
                    field: "_id".into(),
                    column: "_id".into(),
                    wrap: Wrap::ObjectId,
                    omit_null: false,
                },
                DocField {
                    field: "total".into(),
                    column: "total".into(),
                    wrap: Wrap::Decimal,
                    omit_null: false,
                },
            ],
            embeds: vec![Embed {
                table: "shop.orders_items".into(),
                field: "items".into(),
                shape: Shape::Array,
                group_by: vec![KeyCopy {
                    column: "orders_id".into(),
                    parent_column: "_id".into(),
                }],
                order_by: vec!["ordinal".into()],
                values_of: None,
                values_wrap: Wrap::AsIs,
                fields: vec![
                    DocField {
                        field: "product_id".into(),
                        column: "product_id".into(),
                        wrap: Wrap::ObjectId,
                        omit_null: false,
                    },
                    DocField {
                        field: "qty".into(),
                        column: "qty".into(),
                        wrap: Wrap::AsIs,
                        omit_null: false,
                    },
                ],
                embeds: vec![],
            }],
        };
        let docs = assemble(&rows, &back).unwrap();
        assert_eq!(docs[0]["_id"], document()["_id"]);
        assert_eq!(docs[0]["total"], document()["total"]);
        assert_eq!(
            docs[0]["items"][1]["product_id"],
            document()["items"][1]["product_id"]
        );
        assert_eq!(docs[0]["items"][0]["qty"], 1);
    }
}
