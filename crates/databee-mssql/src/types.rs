//! Mapping of SQL Server column types (`sys.columns` joined with `sys.types`) to
//! `LogicalType` and back. Pure.
//!
//! The extension key `type` holds the normalized T-SQL type exactly when the logical type
//! alone would not emit it; the DDL emitter uses `default_type_sql` for the rest.

use databee_model::{IntBits, LogicalType};
use serde_json::{Map, Value, json};

/// Logical type plus the `mssql` extension keys that describe the column type.
#[derive(Clone, Debug, PartialEq)]
pub struct MappedType {
    pub ty: LogicalType,
    pub extension: Map<String, Value>,
}

/// The largest length of a non-`max` `nvarchar`.
const NVARCHAR_LIMIT: u32 = 4000;

/// The SQL type the logical type is emitted as when the extension has no `type`.
pub fn default_type_sql(ty: &LogicalType) -> Option<String> {
    Some(match ty {
        LogicalType::Bool => "bit".into(),
        LogicalType::Int { bits } => match u8::from(*bits) {
            16 => "smallint",
            32 => "int",
            _ => "bigint",
        }
        .into(),
        LogicalType::Decimal { precision, scale } => format!("decimal({precision},{scale})"),
        LogicalType::Float { bits } => if *bits <= 32 { "real" } else { "float" }.into(),
        LogicalType::Text { max_len } => match max_len {
            Some(n) if *n <= NVARCHAR_LIMIT => format!("nvarchar({n})"),
            _ => "nvarchar(max)".into(),
        },
        LogicalType::Bytes => "varbinary(max)".into(),
        LogicalType::Uuid => "uniqueidentifier".into(),
        LogicalType::Date => "date".into(),
        LogicalType::Time { tz: false } => "time(7)".into(),
        LogicalType::Timestamp { tz: false } => "datetime2(7)".into(),
        LogicalType::Timestamp { tz: true } => "datetimeoffset(7)".into(),
        LogicalType::Json => "nvarchar(max)".into(),
        _ => return None,
    })
}

/// True for the types that carry a collation.
pub fn is_character_type(name: &str) -> bool {
    matches!(
        name,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext"
    )
}

fn sized(name: &str, length: i64, wide: bool) -> (String, Option<u32>) {
    if length < 0 {
        return (format!("{name}(max)"), None);
    }
    let n = if wide { length / 2 } else { length } as u32;
    (format!("{name}({n})"), Some(n))
}

/// Maps one column. `max_length` is the length in bytes as `sys.columns` reports it (`-1` for
/// `max`), `precision` and `scale` as reported; `name` is the system type.
pub fn map_type(name: &str, max_length: i64, precision: i64, scale: i64) -> MappedType {
    let name = name.to_ascii_lowercase();
    let (ty, native): (LogicalType, String) = match name.as_str() {
        "bit" => (LogicalType::Bool, "bit".into()),
        "tinyint" => (LogicalType::Int { bits: IntBits::B16 }, "tinyint".into()),
        "smallint" => (LogicalType::Int { bits: IntBits::B16 }, "smallint".into()),
        "int" => (LogicalType::Int { bits: IntBits::B32 }, "int".into()),
        "bigint" => (LogicalType::Int { bits: IntBits::B64 }, "bigint".into()),
        "decimal" | "numeric" => (
            LogicalType::Decimal {
                precision: precision as u32,
                scale: scale as u32,
            },
            format!("{name}({precision},{scale})"),
        ),
        "money" => (
            LogicalType::Decimal {
                precision: 19,
                scale: 4,
            },
            "money".into(),
        ),
        "smallmoney" => (
            LogicalType::Decimal {
                precision: 10,
                scale: 4,
            },
            "smallmoney".into(),
        ),
        "real" => (LogicalType::Float { bits: 32 }, "real".into()),
        "float" => (LogicalType::Float { bits: 64 }, "float".into()),
        "char" | "varchar" => {
            let (native, max_len) = sized(&name, max_length, false);
            (LogicalType::Text { max_len }, native)
        }
        "nchar" | "nvarchar" => {
            let (native, max_len) = sized(&name, max_length, true);
            (LogicalType::Text { max_len }, native)
        }
        "text" | "ntext" => (LogicalType::Text { max_len: None }, name.clone()),
        "binary" | "varbinary" => (LogicalType::Bytes, sized(&name, max_length, false).0),
        "image" => (LogicalType::Bytes, "image".into()),
        "date" => (LogicalType::Date, "date".into()),
        "time" => (LogicalType::Time { tz: false }, format!("time({scale})")),
        "datetime2" => (
            LogicalType::Timestamp { tz: false },
            format!("datetime2({scale})"),
        ),
        "datetimeoffset" => (
            LogicalType::Timestamp { tz: true },
            format!("datetimeoffset({scale})"),
        ),
        "datetime" | "smalldatetime" => (LogicalType::Timestamp { tz: false }, name.clone()),
        "uniqueidentifier" => (LogicalType::Uuid, "uniqueidentifier".into()),
        // `timestamp` is the old name of `rowversion`.
        "timestamp" => (LogicalType::Native, "rowversion".into()),
        _ => (LogicalType::Native, name.clone()),
    };
    let mut extension = Map::new();
    if default_type_sql(&ty).as_deref() != Some(native.as_str()) {
        extension.insert("type".into(), json!(native));
    }
    MappedType { ty, extension }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext_type(m: &MappedType) -> Option<&str> {
        m.extension.get("type").and_then(Value::as_str)
    }

    #[test]
    fn defaults_need_no_extension() {
        for (name, len, p, s) in [
            ("int", 4, 10, 0),
            ("bigint", 8, 19, 0),
            ("bit", 1, 1, 0),
            ("nvarchar", 200, 0, 0),
            ("nvarchar", -1, 0, 0),
            ("varbinary", -1, 0, 0),
            ("datetime2", 8, 27, 7),
            ("datetimeoffset", 10, 34, 7),
            ("time", 5, 16, 7),
            ("date", 3, 10, 0),
            ("decimal", 9, 12, 2),
            ("float", 8, 53, 0),
            ("real", 4, 24, 0),
            ("uniqueidentifier", 16, 0, 0),
        ] {
            let m = map_type(name, len, p, s);
            assert!(m.extension.is_empty(), "{name}: {:?}", m.extension);
        }
    }

    #[test]
    fn other_widths_and_flavors_keep_the_native_type() {
        let m = map_type("nvarchar", 200, 0, 0);
        assert_eq!(m.ty, LogicalType::Text { max_len: Some(100) });
        let m = map_type("varchar", 50, 0, 0);
        assert_eq!(m.ty, LogicalType::Text { max_len: Some(50) });
        assert_eq!(ext_type(&m), Some("varchar(50)"));
        assert_eq!(
            ext_type(&map_type("varchar", -1, 0, 0)),
            Some("varchar(max)")
        );
        assert_eq!(ext_type(&map_type("nchar", 20, 0, 0)), Some("nchar(10)"));
        assert_eq!(ext_type(&map_type("ntext", 16, 0, 0)), Some("ntext"));
        assert_eq!(ext_type(&map_type("tinyint", 1, 3, 0)), Some("tinyint"));
        assert_eq!(ext_type(&map_type("money", 8, 19, 4)), Some("money"));
        assert_eq!(
            ext_type(&map_type("numeric", 5, 9, 2)),
            Some("numeric(9,2)")
        );
        assert_eq!(
            ext_type(&map_type("datetime2", 6, 24, 3)),
            Some("datetime2(3)")
        );
        assert_eq!(ext_type(&map_type("datetime", 8, 23, 3)), Some("datetime"));
        assert_eq!(ext_type(&map_type("binary", 16, 0, 0)), Some("binary(16)"));
        assert_eq!(
            ext_type(&map_type("varbinary", 64, 0, 0)),
            Some("varbinary(64)")
        );
        assert_eq!(ext_type(&map_type("image", 16, 0, 0)), Some("image"));
        assert_eq!(
            map_type("money", 8, 19, 4).ty,
            LogicalType::Decimal {
                precision: 19,
                scale: 4
            }
        );
    }

    #[test]
    fn native_types_have_no_logical_equivalent() {
        for (name, expected) in [
            ("hierarchyid", "hierarchyid"),
            ("sql_variant", "sql_variant"),
            ("geography", "geography"),
            ("geometry", "geometry"),
            ("xml", "xml"),
            ("timestamp", "rowversion"),
        ] {
            let m = map_type(name, 8, 0, 0);
            assert_eq!(m.ty, LogicalType::Native, "{name}");
            assert_eq!(ext_type(&m), Some(expected), "{name}");
        }
    }

    #[test]
    fn long_text_defaults_to_max() {
        assert_eq!(
            default_type_sql(&LogicalType::Text {
                max_len: Some(5000)
            })
            .as_deref(),
            Some("nvarchar(max)")
        );
        assert_eq!(default_type_sql(&LogicalType::Interval), None);
        assert_eq!(default_type_sql(&LogicalType::Time { tz: true }), None);
    }
}
