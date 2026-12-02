//! Mapping of MySQL/MariaDB column types (`information_schema.COLUMNS.COLUMN_TYPE`) to
//! `LogicalType` and back. Pure.
//!
//! The extension key `type` holds the normalized column type exactly when the logical
//! type alone would not emit it; the DDL emitter uses `default_type_sql` for the rest.

use databee_model::{IntBits, LogicalType};
use serde_json::{Map, Value, json};

/// Logical type plus the `mysql` extension keys that describe the column type.
#[derive(Clone, Debug, PartialEq)]
pub struct MappedType {
    pub ty: LogicalType,
    pub extension: Map<String, Value>,
}

const INTEGERS: &[&str] = &[
    "tinyint",
    "smallint",
    "mediumint",
    "int",
    "integer",
    "bigint",
];

/// Splits `base(args) rest`.
fn split(text: &str) -> (&str, Option<&str>, &str) {
    let end = text.find(['(', ' ']).unwrap_or(text.len());
    let base = &text[..end];
    let rest = &text[end..];
    if let Some(inner) = rest.strip_prefix('(') {
        // The closing parenthesis of the argument list: enum values can contain one.
        let close = closing_paren(inner).unwrap_or(inner.len());
        let args = &inner[..close];
        let rest = inner.get(close + 1..).unwrap_or("");
        return (base, Some(args), rest.trim_start());
    }
    (base, None, rest.trim_start())
}

/// Index of the `)` that ends the argument list, skipping quoted strings.
fn closing_paren(text: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, c) in text.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            ')' if !quoted => return Some(i),
            _ => {}
        }
    }
    None
}

/// Lowercases the type words and drops the display width of integers (MariaDB prints
/// `int(11)`, MySQL 8 prints `int`), except for `tinyint(1)` and `zerofill` columns.
pub fn normalize_column_type(column_type: &str) -> String {
    let text = column_type.trim();
    let (base, args, rest) = split(text);
    let base = base.to_ascii_lowercase();
    if INTEGERS.contains(&base.as_str()) || base == "year" {
        let rest = rest.to_ascii_lowercase();
        let zerofill = rest.contains("zerofill");
        let width = args.and_then(|a| a.trim().parse::<u32>().ok());
        let keep = zerofill || (base == "tinyint" && width == Some(1));
        let mut out = base;
        if let (true, Some(w)) = (keep, width) {
            out.push_str(&format!("({w})"));
        }
        for flag in ["unsigned", "zerofill"] {
            if rest.contains(flag) {
                out.push(' ');
                out.push_str(flag);
            }
        }
        return out;
    }
    let mut out = base;
    if let Some(a) = args {
        out.push_str(&format!("({a})"));
    }
    if !rest.is_empty() {
        out.push(' ');
        out.push_str(&rest.to_ascii_lowercase());
    }
    out
}

/// The values of `enum('a','b')` or `set('a','b')` (text with the type name in front).
pub fn parse_values(column_type: &str) -> Vec<String> {
    let Some(open) = column_type.find('(') else {
        return Vec::new();
    };
    let inner = &column_type[open + 1..];
    let mut values = Vec::new();
    let mut chars = inner.chars().peekable();
    loop {
        // Skip to the opening quote of the next value.
        loop {
            match chars.next() {
                Some('\'') => break,
                Some(_) => {}
                None => return values,
            }
        }
        let mut value = String::new();
        loop {
            match chars.next() {
                Some('\'') if chars.peek() == Some(&'\'') => {
                    chars.next();
                    value.push('\'');
                }
                Some('\'') | None => break,
                Some(c) => value.push(c),
            }
        }
        values.push(value);
    }
}

fn int_args(args: Option<&str>) -> Vec<u32> {
    args.map(|a| {
        a.split(',')
            .filter_map(|p| p.trim().parse::<u32>().ok())
            .collect()
    })
    .unwrap_or_default()
}

/// The SQL type the logical type is emitted as when the extension has no `type`.
pub fn default_type_sql(ty: &LogicalType) -> Option<String> {
    Some(match ty {
        LogicalType::Bool => "tinyint(1)".into(),
        LogicalType::Int { bits } => match u8::from(*bits) {
            16 => "smallint",
            32 => "int",
            _ => "bigint",
        }
        .into(),
        LogicalType::Decimal { precision, scale } => format!("decimal({precision},{scale})"),
        LogicalType::Float { bits } => if *bits <= 32 { "float" } else { "double" }.into(),
        LogicalType::Text { max_len: None } => "text".into(),
        LogicalType::Text { max_len: Some(n) } => format!("varchar({n})"),
        LogicalType::Bytes => "blob".into(),
        LogicalType::Uuid => "char(36)".into(),
        LogicalType::Date => "date".into(),
        LogicalType::Time { .. } => "time".into(),
        LogicalType::Timestamp { tz: false } => "datetime".into(),
        LogicalType::Timestamp { tz: true } => "timestamp".into(),
        LogicalType::Json => "json".into(),
        LogicalType::Interval
        | LogicalType::Array { .. }
        | LogicalType::Object
        | LogicalType::Enum { .. }
        | LogicalType::Union { .. }
        | LogicalType::Native => return None,
    })
}

/// Maps a column type as printed by the server.
pub fn map_type(column_type: &str) -> MappedType {
    let norm = normalize_column_type(column_type);
    let (base, args, rest) = split(&norm);
    let nums = int_args(args);
    let mut extension = Map::new();
    if rest.contains("unsigned") {
        extension.insert("unsigned".into(), json!(true));
    }
    if rest.contains("zerofill") {
        extension.insert("zerofill".into(), json!(true));
    }
    let ty = match base {
        "tinyint" | "smallint" => LogicalType::Int { bits: IntBits::B16 },
        "mediumint" | "int" | "integer" => LogicalType::Int { bits: IntBits::B32 },
        "bigint" => LogicalType::Int { bits: IntBits::B64 },
        "decimal" | "numeric" | "dec" | "fixed" => LogicalType::Decimal {
            precision: nums.first().copied().unwrap_or(10),
            scale: nums.get(1).copied().unwrap_or(0),
        },
        "float" => LogicalType::Float { bits: 32 },
        "double" | "real" => LogicalType::Float { bits: 64 },
        "char" | "varchar" => LogicalType::Text {
            max_len: nums.first().copied(),
        },
        "tinytext" | "text" | "mediumtext" | "longtext" => LogicalType::Text { max_len: None },
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => {
            LogicalType::Bytes
        }
        "date" => LogicalType::Date,
        "time" => LogicalType::Time { tz: false },
        "datetime" => LogicalType::Timestamp { tz: false },
        "timestamp" => LogicalType::Timestamp { tz: true },
        "json" => LogicalType::Json,
        "enum" | "set" => {
            extension.insert("values".into(), json!(parse_values(&norm)));
            LogicalType::Native
        }
        _ => LogicalType::Native,
    };
    if default_type_sql(&ty).as_deref() != Some(norm.as_str()) {
        extension.insert("type".into(), json!(norm));
    }
    MappedType { ty, extension }
}

/// True for the column types that carry a character set and collation.
pub fn is_character_type(column_type: &str) -> bool {
    let (base, _, _) = split(column_type);
    matches!(
        base,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapped(t: &str) -> (LogicalType, Value) {
        let m = map_type(t);
        (m.ty, Value::Object(m.extension))
    }

    #[test]
    fn mariadb_display_widths_are_dropped() {
        assert_eq!(normalize_column_type("int(11)"), "int");
        assert_eq!(
            normalize_column_type("bigint(20) unsigned"),
            "bigint unsigned"
        );
        assert_eq!(normalize_column_type("tinyint(1)"), "tinyint(1)");
        assert_eq!(normalize_column_type("tinyint(4)"), "tinyint");
        assert_eq!(normalize_column_type("year(4)"), "year");
        assert_eq!(
            normalize_column_type("int(10) unsigned zerofill"),
            "int(10) unsigned zerofill"
        );
        assert_eq!(normalize_column_type("varchar(190)"), "varchar(190)");
    }

    #[test]
    fn plain_types_need_no_extension() {
        assert_eq!(
            mapped("int"),
            (LogicalType::Int { bits: IntBits::B32 }, json!({}))
        );
        assert_eq!(
            mapped("bigint"),
            (LogicalType::Int { bits: IntBits::B64 }, json!({}))
        );
        assert_eq!(
            mapped("varchar(40)"),
            (LogicalType::Text { max_len: Some(40) }, json!({}))
        );
        assert_eq!(
            mapped("decimal(12,2)"),
            (
                LogicalType::Decimal {
                    precision: 12,
                    scale: 2
                },
                json!({})
            )
        );
        assert_eq!(
            mapped("datetime"),
            (LogicalType::Timestamp { tz: false }, json!({}))
        );
        assert_eq!(mapped("json"), (LogicalType::Json, json!({})));
    }

    #[test]
    fn integer_variants_keep_the_exact_type() {
        assert_eq!(
            mapped("bigint unsigned"),
            (
                LogicalType::Int { bits: IntBits::B64 },
                json!({"type": "bigint unsigned", "unsigned": true})
            )
        );
        assert_eq!(
            mapped("tinyint(1)"),
            (
                LogicalType::Int { bits: IntBits::B16 },
                json!({"type": "tinyint(1)"})
            )
        );
        assert_eq!(
            mapped("int(10) unsigned zerofill"),
            (
                LogicalType::Int { bits: IntBits::B32 },
                json!({"type": "int(10) unsigned zerofill", "unsigned": true, "zerofill": true})
            )
        );
        assert_eq!(
            mapped("mediumint"),
            (
                LogicalType::Int { bits: IntBits::B32 },
                json!({"type": "mediumint"})
            )
        );
    }

    #[test]
    fn text_and_binary_variants() {
        assert_eq!(
            mapped("char(2)"),
            (
                LogicalType::Text { max_len: Some(2) },
                json!({"type": "char(2)"})
            )
        );
        assert_eq!(
            mapped("longtext"),
            (
                LogicalType::Text { max_len: None },
                json!({"type": "longtext"})
            )
        );
        assert_eq!(
            mapped("text"),
            (LogicalType::Text { max_len: None }, json!({}))
        );
        assert_eq!(
            mapped("binary(16)"),
            (LogicalType::Bytes, json!({"type": "binary(16)"}))
        );
        assert_eq!(mapped("blob"), (LogicalType::Bytes, json!({})));
        assert_eq!(
            mapped("time(3)"),
            (LogicalType::Time { tz: false }, json!({"type": "time(3)"}))
        );
        assert_eq!(
            mapped("datetime(6)"),
            (
                LogicalType::Timestamp { tz: false },
                json!({"type": "datetime(6)"})
            )
        );
    }

    #[test]
    fn enum_and_set_keep_their_values() {
        let (ty, ext) = mapped("enum('x','y z','it''s')");
        assert_eq!(ty, LogicalType::Native);
        assert_eq!(ext["values"], json!(["x", "y z", "it's"]));
        assert_eq!(ext["type"], "enum('x','y z','it''s')");
        let (_, ext) = mapped("set('a','b')");
        assert_eq!(ext["values"], json!(["a", "b"]));
    }

    #[test]
    fn everything_else_is_native() {
        assert_eq!(
            mapped("point"),
            (LogicalType::Native, json!({"type": "point"}))
        );
        assert_eq!(
            mapped("bit(8)"),
            (LogicalType::Native, json!({"type": "bit(8)"}))
        );
        assert_eq!(
            mapped("year"),
            (LogicalType::Native, json!({"type": "year"}))
        );
    }

    #[test]
    fn default_type_text_roundtrips() {
        for t in [
            "int",
            "bigint",
            "smallint",
            "decimal(10,2)",
            "float",
            "double",
            "text",
            "varchar(12)",
            "blob",
            "date",
            "time",
            "datetime",
            "timestamp",
            "json",
        ] {
            let m = map_type(t);
            assert!(m.extension.is_empty(), "{t}: {:?}", m.extension);
            assert_eq!(default_type_sql(&m.ty).as_deref(), Some(t));
        }
    }

    #[test]
    fn character_types() {
        assert!(is_character_type("varchar(3)"));
        assert!(is_character_type("enum('a')"));
        assert!(!is_character_type("int"));
        assert!(!is_character_type("blob"));
    }
}
