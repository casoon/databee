//! Mapping of SQLite declared column types to `LogicalType` and back. Pure.
//!
//! SQLite stores whatever it is given; the declared type only decides the affinity. The
//! extension key `type` holds the declared type (uppercase, single spaces) exactly when the
//! logical type alone would not emit it; `affinity` is always there.

use databee_model::{IntBits, LogicalType};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq)]
pub struct MappedType {
    pub ty: LogicalType,
    pub extension: Map<String, Value>,
}

/// Uppercase with single spaces.
pub fn normalize_type(declared: &str) -> String {
    declared
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase()
}

/// The type affinity by the five rules of SQLite, in their order.
pub fn affinity(declared: &str) -> &'static str {
    let t = declared.to_ascii_uppercase();
    if t.contains("INT") {
        "integer"
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        "text"
    } else if t.trim().is_empty() || t.contains("BLOB") {
        "blob"
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        "real"
    } else {
        "numeric"
    }
}

/// The declared type a logical type is emitted as when the extension has no `type`.
pub fn default_type_sql(ty: &LogicalType, strict: bool) -> Option<String> {
    if strict {
        return Some(
            match ty {
                LogicalType::Bool => "INTEGER",
                LogicalType::Int { bits } => match u8::from(*bits) {
                    32 => "INT",
                    _ => "INTEGER",
                },
                LogicalType::Float { .. } => "REAL",
                LogicalType::Bytes => "BLOB",
                LogicalType::Interval
                | LogicalType::Array { .. }
                | LogicalType::Object
                | LogicalType::Union { .. }
                | LogicalType::Native => return None,
                _ => "TEXT",
            }
            .into(),
        );
    }
    Some(match ty {
        LogicalType::Bool => "BOOLEAN".into(),
        LogicalType::Int { bits } => match u8::from(*bits) {
            16 => "SMALLINT",
            32 => "INT",
            _ => "INTEGER",
        }
        .into(),
        LogicalType::Decimal { precision, scale } => format!("DECIMAL({precision},{scale})"),
        LogicalType::Float { bits } => if *bits <= 32 { "FLOAT" } else { "REAL" }.into(),
        LogicalType::Text { max_len: None } => "TEXT".into(),
        LogicalType::Text { max_len: Some(n) } => format!("VARCHAR({n})"),
        LogicalType::Bytes => "BLOB".into(),
        LogicalType::Uuid | LogicalType::Enum { .. } => "TEXT".into(),
        LogicalType::Date => "DATE".into(),
        LogicalType::Time { .. } => "TIME".into(),
        LogicalType::Timestamp { tz: false } => "DATETIME".into(),
        LogicalType::Timestamp { tz: true } => "TIMESTAMP".into(),
        LogicalType::Json => "JSON".into(),
        LogicalType::Interval
        | LogicalType::Array { .. }
        | LogicalType::Object
        | LogicalType::Union { .. }
        | LogicalType::Native => return None,
    })
}

fn split(text: &str) -> (&str, Vec<u32>) {
    match text.find('(') {
        Some(open) => {
            let close = text.rfind(')').unwrap_or(text.len());
            let nums = text[open + 1..close]
                .split(',')
                .filter_map(|p| p.trim().parse().ok())
                .collect();
            (text[..open].trim(), nums)
        }
        None => (text.trim(), Vec::new()),
    }
}

/// Maps a declared type; `strict` is true inside a `STRICT` table.
pub fn map_type(declared: &str, strict: bool) -> MappedType {
    let norm = normalize_type(declared);
    let (base, nums) = split(&norm);
    let ty = match base {
        "INTEGER" | "BIGINT" | "INT8" | "UNSIGNED BIG INT" => {
            LogicalType::Int { bits: IntBits::B64 }
        }
        "INT" | "MEDIUMINT" => LogicalType::Int { bits: IntBits::B32 },
        "SMALLINT" | "INT2" | "TINYINT" => LogicalType::Int { bits: IntBits::B16 },
        "BOOLEAN" | "BOOL" => LogicalType::Bool,
        "REAL" | "DOUBLE" | "DOUBLE PRECISION" => LogicalType::Float { bits: 64 },
        "FLOAT" => LogicalType::Float { bits: 32 },
        "TEXT" | "CLOB" => LogicalType::Text { max_len: None },
        "VARCHAR" | "CHAR" | "CHARACTER" | "NCHAR" | "NVARCHAR" | "VARYING CHARACTER"
        | "NATIVE CHARACTER" => LogicalType::Text {
            max_len: nums.first().copied(),
        },
        "BLOB" => LogicalType::Bytes,
        "DATE" => LogicalType::Date,
        "TIME" => LogicalType::Time { tz: false },
        "DATETIME" => LogicalType::Timestamp { tz: false },
        "TIMESTAMP" => LogicalType::Timestamp { tz: true },
        "JSON" => LogicalType::Json,
        "DECIMAL" | "NUMERIC" if nums.len() == 2 => LogicalType::Decimal {
            precision: nums[0],
            scale: nums[1],
        },
        _ => LogicalType::Native,
    };
    let mut extension = Map::new();
    if default_type_sql(&ty, strict).as_deref() != Some(norm.as_str()) {
        extension.insert("type".into(), json!(norm));
    }
    extension.insert("affinity".into(), json!(affinity(&norm)));
    MappedType { ty, extension }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapped(t: &str) -> (LogicalType, Value) {
        let m = map_type(t, false);
        (m.ty, Value::Object(m.extension))
    }

    #[test]
    fn affinity_rules() {
        assert_eq!(affinity("INT"), "integer");
        assert_eq!(affinity("UNSIGNED BIG INT"), "integer");
        assert_eq!(affinity("VARCHAR(20)"), "text");
        assert_eq!(affinity("CLOB"), "text");
        assert_eq!(affinity(""), "blob");
        assert_eq!(affinity("BLOB"), "blob");
        assert_eq!(affinity("DOUBLE PRECISION"), "real");
        assert_eq!(affinity("DECIMAL(10,2)"), "numeric");
        assert_eq!(affinity("BOOLEAN"), "numeric");
        // INT is checked first, so a POINT is an integer.
        assert_eq!(affinity("POINT"), "integer");
    }

    #[test]
    fn declared_types() {
        assert_eq!(
            mapped("integer"),
            (
                LogicalType::Int { bits: IntBits::B64 },
                json!({"affinity": "integer"})
            )
        );
        assert_eq!(
            mapped("INT"),
            (
                LogicalType::Int { bits: IntBits::B32 },
                json!({"affinity": "integer"})
            )
        );
        assert_eq!(
            mapped("varchar( 20 )"),
            (
                LogicalType::Text { max_len: Some(20) },
                json!({"type": "VARCHAR( 20 )", "affinity": "text"})
            )
        );
        assert_eq!(
            mapped("VARCHAR(20)").0,
            LogicalType::Text { max_len: Some(20) }
        );
        assert_eq!(mapped("VARCHAR(20)").1, json!({"affinity": "text"}));
        assert_eq!(
            mapped("NUMERIC"),
            (
                LogicalType::Native,
                json!({"type": "NUMERIC", "affinity": "numeric"})
            )
        );
        assert_eq!(
            mapped(""),
            (LogicalType::Native, json!({"type": "", "affinity": "blob"}))
        );
        assert_eq!(
            mapped("decimal(10, 2)").0,
            LogicalType::Decimal {
                precision: 10,
                scale: 2
            }
        );
    }

    #[test]
    fn default_text_roundtrips() {
        for t in [
            "BOOLEAN",
            "SMALLINT",
            "INT",
            "INTEGER",
            "DECIMAL(10,2)",
            "FLOAT",
            "REAL",
            "TEXT",
            "VARCHAR(5)",
            "BLOB",
            "DATE",
            "TIME",
            "DATETIME",
            "TIMESTAMP",
            "JSON",
        ] {
            let m = map_type(t, false);
            assert!(!m.extension.contains_key("type"), "{t}");
            assert_eq!(default_type_sql(&m.ty, false).as_deref(), Some(t));
        }
        assert_eq!(
            default_type_sql(&LogicalType::Bool, true).as_deref(),
            Some("INTEGER")
        );
    }
}
