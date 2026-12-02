//! JSON Schema (Draft 2020-12) of the exported rows: one schema per entity.
//!
//! The schema describes the `ndjson` data export: integers and booleans are JSON values,
//! `numeric` is a string, timestamps are RFC 3339 strings, binary data is base64, arrays are
//! JSON arrays and `json`/`jsonb` are embedded as they are.
//!
//! For a MongoDB project the schema describes the `ndjson` export of the document reader
//! (relaxed Extended JSON): an `ObjectId` is `{"$oid": …}`, a date `{"$date": …}`, a `Decimal128`
//! `{"$numberDecimal": …}` and binary data `{"$binary": {…}}`. A sample is not a closed schema,
//! so a document schema allows additional properties.

use std::collections::BTreeMap;

use databee_model::{
    Diagnostic, Entity, Field, Id, IntBits, LogicalType, Project, Severity, TypeKind, file_stem,
};
use serde_json::{Map, Value, json};

use crate::pgtype::pg;

/// A detail of an entity the JSON Schema cannot carry.
pub const LOSS_RULE: &str = "DB-EXP-003";

const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

/// One generated file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaFile {
    /// `<namespace>.<entity>.schema.json`
    pub name: String,
    pub content: String,
}

struct Ctx<'a> {
    /// A MongoDB project: relaxed Extended JSON values.
    doc: bool,
    enums: BTreeMap<Id, &'a [String]>,
    entity_file: String,
    diagnostics: Vec<Diagnostic>,
}

/// Native types the export writes as plain strings without losing anything worth reporting.
fn plain_native(ty: &str) -> bool {
    ty == "citext" || ty == "name" || ty.starts_with("character") || ty.starts_with("char(")
}

fn loss(ctx: &mut Ctx, message: String, path: &str, target: Id) {
    ctx.diagnostics.push(
        Diagnostic::new(LOSS_RULE, Severity::Warning, message)
            .with_target(target)
            .with_file(ctx.entity_file.clone())
            .with_json_path(path),
    );
}

fn schema_of(ctx: &mut Ctx, f: &Field, path: &str) -> Value {
    let mut s = type_schema(ctx, f, &f.ty, path);
    if let Some(c) = &f.comment
        && let Value::Object(m) = &mut s
    {
        m.insert("description".into(), json!(c));
    }
    if f.nullable {
        s = nullable(s);
    }
    s
}

fn nullable(s: Value) -> Value {
    match s {
        Value::Object(mut m) => {
            if m.is_empty() {
                return Value::Object(m);
            }
            match m.get("type").cloned() {
                Some(Value::String(t)) if !m.contains_key("anyOf") => {
                    m.insert("type".into(), json!([t, "null"]));
                    if let Some(Value::Array(e)) = m.get_mut("enum") {
                        e.push(Value::Null);
                    }
                    Value::Object(m)
                }
                _ => {
                    // Keep the description next to the wrapper.
                    let description = m.remove("description");
                    let mut out = Map::new();
                    if let Some(d) = description {
                        out.insert("description".into(), d);
                    }
                    out.insert(
                        "anyOf".into(),
                        json!([Value::Object(m), { "type": "null" }]),
                    );
                    Value::Object(out)
                }
            }
        }
        other => other,
    }
}

fn wrapped(key: &str, inner: Value) -> Value {
    json!({
        "type": "object",
        "properties": { key: inner },
        "required": [key],
        "additionalProperties": false,
    })
}

fn bson_type_of(f: &Field) -> Option<&str> {
    f.extensions
        .0
        .get("mongodb")
        .and_then(|e| e.data.get("bson_type"))
        .and_then(Value::as_str)
}

/// The schema of one BSON type name in relaxed Extended JSON.
fn bson_schema(ctx: &mut Ctx, f: &Field, name: &str, path: &str) -> Value {
    match name {
        "objectId" => wrapped(
            "$oid",
            json!({"type": "string", "pattern": "^[0-9a-fA-F]{24}$"}),
        ),
        "decimal" => wrapped(
            "$numberDecimal",
            json!({"type": "string", "pattern": "^(-?\\d+(\\.\\d+)?([eE][+-]?\\d+)?|-?Infinity|NaN)$"}),
        ),
        "date" => wrapped("$date", json!({"type": "string", "format": "date-time"})),
        "binData" | "uuid" => wrapped(
            "$binary",
            json!({
                "type": "object",
                "properties": {
                    "base64": {"type": "string", "contentEncoding": "base64"},
                    "subType": {"type": "string"},
                },
                "required": ["base64", "subType"],
            }),
        ),
        "string" => json!({"type": "string"}),
        "bool" => json!({"type": "boolean"}),
        "int" => json!({"type": "integer", "minimum": i32::MIN, "maximum": i32::MAX}),
        "long" => json!({"type": "integer", "minimum": i64::MIN, "maximum": i64::MAX}),
        "double" => json!({
            "anyOf": [
                {"type": "number"},
                wrapped("$numberDouble", json!({"enum": ["NaN", "Infinity", "-Infinity"]})),
            ]
        }),
        "object" => {
            let (properties, required) = properties(ctx, &f.children, path);
            let mut m = Map::new();
            m.insert("type".into(), json!("object"));
            m.insert("properties".into(), Value::Object(properties));
            if !required.is_empty() {
                m.insert("required".into(), json!(required));
            }
            Value::Object(m)
        }
        "array" => json!({"type": "array"}),
        "null" => json!({"type": "null"}),
        other => {
            if other != "unknown" {
                loss(
                    ctx,
                    format!(
                        "field `{}`: BSON type `{other}` is exported as an Extended JSON value and described as any value",
                        f.name
                    ),
                    &format!("{path}.type"),
                    f.id,
                );
            }
            json!({})
        }
    }
}

/// A union or native field of a document: the schema of its BSON types.
fn bson_names_schema(ctx: &mut Ctx, f: &Field, names: &str, path: &str) -> Value {
    let list: Vec<Value> = names
        .split('|')
        .map(|n| if n.starts_with("array<") { "array" } else { n })
        .map(|n| bson_schema(ctx, f, n, path))
        .collect();
    if list.len() == 1 {
        list.into_iter().next().expect("one")
    } else {
        json!({ "anyOf": list })
    }
}

fn type_schema(ctx: &mut Ctx, f: &Field, ty: &LogicalType, path: &str) -> Value {
    if ctx.doc {
        match ty {
            LogicalType::Timestamp { .. } => return bson_schema(ctx, f, "date", path),
            LogicalType::Bytes | LogicalType::Uuid => return bson_schema(ctx, f, "binData", path),
            LogicalType::Native | LogicalType::Union { .. } => {
                if let Some(names) = bson_type_of(f) {
                    return bson_names_schema(ctx, f, names, path);
                }
            }
            LogicalType::Array { item } => {
                // The element types of an array of natives and unions come from `array<…>`.
                let element = bson_type_of(f)
                    .and_then(|b| b.strip_prefix("array<"))
                    .and_then(|b| b.strip_suffix('>'));
                let items = match (element, &**item) {
                    (Some(names), LogicalType::Native | LogicalType::Union { .. }) => {
                        bson_names_schema(ctx, f, names, path)
                    }
                    _ => type_schema(ctx, f, item, path),
                };
                return json!({"type": "array", "items": nullable(items)});
            }
            _ => {}
        }
    }
    match ty {
        LogicalType::Bool => json!({"type": "boolean"}),
        LogicalType::Int { bits } => {
            let (min, max): (i64, i64) = match bits {
                IntBits::B16 => (i16::MIN.into(), i16::MAX.into()),
                IntBits::B32 => (i32::MIN.into(), i32::MAX.into()),
                IntBits::B64 => (i64::MIN, i64::MAX),
            };
            json!({"type": "integer", "minimum": min, "maximum": max})
        }
        LogicalType::Decimal { precision, scale } => {
            let int_digits = precision.saturating_sub(*scale).max(1);
            let fraction = if *scale > 0 {
                format!("(\\.\\d{{{scale}}})?")
            } else {
                String::new()
            };
            json!({
                "type": "string",
                "pattern": format!("^(-?\\d{{1,{int_digits}}}{fraction}|NaN)$"),
            })
        }
        LogicalType::Float { .. } => json!({
            "anyOf": [{"type": "number"}, {"enum": ["NaN", "Infinity", "-Infinity"]}]
        }),
        LogicalType::Text { max_len: None } => json!({"type": "string"}),
        LogicalType::Text { max_len: Some(n) } => json!({"type": "string", "maxLength": n}),
        LogicalType::Bytes => json!({"type": "string", "contentEncoding": "base64"}),
        LogicalType::Uuid => json!({"type": "string", "format": "uuid"}),
        LogicalType::Date => json!({"type": "string", "format": "date"}),
        LogicalType::Time { .. } => json!({"type": "string"}),
        LogicalType::Timestamp { tz: true } => json!({"type": "string", "format": "date-time"}),
        LogicalType::Timestamp { tz: false } => json!({
            "type": "string",
            "pattern": "^\\d{4}-\\d{2}-\\d{2}T\\d{2}:\\d{2}:\\d{2}(\\.\\d+)?$",
        }),
        LogicalType::Interval => json!({"type": "string", "format": "duration"}),
        LogicalType::Json => json!({}),
        LogicalType::Array { item } => {
            let items = type_schema(ctx, f, item, path);
            json!({"type": "array", "items": nullable(items)})
        }
        LogicalType::Enum { type_id } => match ctx.enums.get(type_id) {
            Some(values) => json!({"type": "string", "enum": values}),
            None => json!({"type": "string"}),
        },
        LogicalType::Object => {
            let (properties, required) = properties(ctx, &f.children, path);
            let mut m = Map::new();
            m.insert("type".into(), json!("object"));
            m.insert("properties".into(), Value::Object(properties));
            if !required.is_empty() {
                m.insert("required".into(), json!(required));
            }
            Value::Object(m)
        }
        LogicalType::Union { variants } => {
            let any: Vec<Value> = variants
                .iter()
                .map(|v| type_schema(ctx, f, v, path))
                .collect();
            json!({ "anyOf": any })
        }
        LogicalType::Native => {
            let native = pg(&f.extensions)
                .and_then(|e| e.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("native");
            if native == "numeric" {
                json!({"type": "string", "pattern": "^(-?\\d+(\\.\\d+)?|-?Infinity|NaN)$"})
            } else {
                if !plain_native(native) {
                    loss(
                        ctx,
                        format!(
                            "field `{}`: type `{native}` is exported as text and described as a string only",
                            f.name
                        ),
                        &format!("{path}.type"),
                        f.id,
                    );
                }
                json!({"type": "string"})
            }
        }
    }
}

fn properties(ctx: &mut Ctx, fields: &[Field], path: &str) -> (Map<String, Value>, Vec<String>) {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        let field_path = if path.is_empty() {
            format!("$.fields[{i}]")
        } else {
            format!("{path}.children[{i}]")
        };
        properties.insert(f.name.clone(), schema_of(ctx, f, &field_path));
        // A nullable column is still always present in a row; an optional field of a
        // document may be missing.
        if !f.optional {
            required.push(f.name.clone());
        }
    }
    (properties, required)
}

fn entity_schema(ctx: &mut Ctx, project: &Project, e: &Entity, file: &str) -> Value {
    let ns = project
        .namespaces
        .iter()
        .find(|n| n.id == e.namespace)
        .map_or("", |n| n.name.as_str());
    let (properties, required) = properties(ctx, &e.fields, "");
    for (i, c) in e.checks.iter().enumerate() {
        loss(
            ctx,
            format!(
                "check constraint `{}` is not part of the schema; the database still enforces it",
                c.name
            ),
            &format!("$.checks[{i}]"),
            c.id,
        );
    }
    let mut m = Map::new();
    m.insert("$schema".into(), json!(DRAFT));
    m.insert("$id".into(), json!(file));
    m.insert("title".into(), json!(format!("{ns}.{}", e.name)));
    if let Some(c) = &e.comment {
        m.insert("description".into(), json!(c));
    }
    m.insert("type".into(), json!("object"));
    m.insert("properties".into(), Value::Object(properties));
    m.insert("required".into(), json!(required));
    if !ctx.doc {
        m.insert("additionalProperties".into(), json!(false));
    }
    Value::Object(m)
}

/// One schema file per entity, plus a `DB-EXP-003` warning for everything the schema cannot carry.
pub fn to_json_schemas(project: &Project) -> (Vec<SchemaFile>, Vec<Diagnostic>) {
    let enums: BTreeMap<Id, &[String]> = project
        .types
        .iter()
        .filter_map(|t| match &t.kind {
            TypeKind::Enum { values } => Some((t.id, values.as_slice())),
            TypeKind::Domain { .. } => None,
        })
        .collect();
    let mut files = Vec::new();
    let mut diagnostics = Vec::new();
    for e in &project.entities {
        let ns = project
            .namespaces
            .iter()
            .find(|n| n.id == e.namespace)
            .map_or("", |n| n.name.as_str());
        let name = format!("{}.{}.schema.json", file_stem(ns), file_stem(&e.name));
        let mut ctx = Ctx {
            doc: project.dialect == databee_model::Dialect::Mongodb,
            enums: enums.clone(),
            entity_file: format!("schema/{}/{}.json", file_stem(ns), file_stem(&e.name)),
            diagnostics: Vec::new(),
        };
        let schema = entity_schema(&mut ctx, project, e, &name);
        diagnostics.append(&mut ctx.diagnostics);
        let mut content = serde_json::to_string_pretty(&databee_model::sort_keys(schema))
            .expect("JSON serializes");
        content.push('\n');
        files.push(SchemaFile { name, content });
    }
    (files, diagnostics)
}
