//! PostgreSQL type text of a field, as `format_type` would print it.

use std::collections::BTreeMap;

use databee_model::{Extensions, Id, IntBits, LogicalType, Project};
use serde_json::Value;

/// Enum type IDs mapped to their display name (`name` in `public`, else `schema.name`).
pub(crate) fn enum_names(project: &Project) -> BTreeMap<Id, String> {
    let ns: BTreeMap<Id, &str> = project
        .namespaces
        .iter()
        .map(|n| (n.id, n.name.as_str()))
        .collect();
    project
        .types
        .iter()
        .map(|t| {
            let schema = ns.get(&t.namespace).copied().unwrap_or("?");
            let name = if schema == "public" {
                t.name.clone()
            } else {
                format!("{schema}.{}", t.name)
            };
            (t.id, name)
        })
        .collect()
}

pub(crate) fn pg(ext: &Extensions) -> Option<&Value> {
    ext.0.get("postgres").map(|e| &e.data)
}

pub(crate) fn pg_type(
    ty: &LogicalType,
    ext: Option<&Value>,
    enums: &BTreeMap<Id, String>,
) -> String {
    if let Some(t) = ext.and_then(|e| e.get("type")).and_then(Value::as_str) {
        return t.to_owned();
    }
    let precision = ext
        .and_then(|e| e.get("precision"))
        .and_then(Value::as_u64)
        .map(|p| format!("({p})"))
        .unwrap_or_default();
    let zone = |tz: &bool| if *tz { "with" } else { "without" };
    match ty {
        LogicalType::Bool => "boolean".into(),
        LogicalType::Int { bits } => match bits {
            IntBits::B16 => "smallint",
            IntBits::B32 => "integer",
            IntBits::B64 => "bigint",
        }
        .into(),
        LogicalType::Decimal { precision, scale } => format!("numeric({precision},{scale})"),
        LogicalType::Float { bits } => if *bits <= 32 {
            "real"
        } else {
            "double precision"
        }
        .into(),
        LogicalType::Text { max_len: None } => "text".into(),
        LogicalType::Text { max_len: Some(n) } => format!("character varying({n})"),
        LogicalType::Bytes => "bytea".into(),
        LogicalType::Uuid => "uuid".into(),
        LogicalType::Date => "date".into(),
        LogicalType::Time { tz } => format!("time{precision} {} time zone", zone(tz)),
        LogicalType::Timestamp { tz } => format!("timestamp{precision} {} time zone", zone(tz)),
        LogicalType::Interval => "interval".into(),
        LogicalType::Json => "jsonb".into(),
        LogicalType::Array { item } => {
            format!(
                "{}[]",
                pg_type(item, ext.and_then(|e| e.get("item")), enums)
            )
        }
        LogicalType::Enum { type_id } => enums
            .get(type_id)
            .cloned()
            .unwrap_or_else(|| "enum".to_owned()),
        LogicalType::Object => "object".into(),
        LogicalType::Union { .. } => "union".into(),
        LogicalType::Native => "native".into(),
    }
}

/// Shorter spelling for display and DBML; the reverse is the alias table of the DBML import.
pub(crate) fn short_type(text: &str) -> String {
    if let Some(item) = text.strip_suffix("[]") {
        return format!("{}[]", short_type(item));
    }
    if let Some(n) = text
        .strip_prefix("character varying(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return format!("varchar({n})");
    }
    match text {
        "timestamp with time zone" => "timestamptz",
        "timestamp without time zone" => "timestamp",
        "time with time zone" => "timetz",
        "time without time zone" => "time",
        "double precision" => "float8",
        "real" => "float4",
        other => other,
    }
    .to_owned()
}
