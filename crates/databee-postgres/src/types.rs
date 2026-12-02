//! Mapping of PostgreSQL types (as printed by `format_type`) to `LogicalType`.

use databee_model::{Id, IntBits, LogicalType};
use serde_json::{Value, json};

/// Logical type plus the `postgres` extension data, if the logical type alone
/// does not identify the PostgreSQL type.
#[derive(Clone, Debug, PartialEq)]
pub struct MappedType {
    pub ty: LogicalType,
    pub extension: Option<Value>,
}

fn plain(ty: LogicalType) -> MappedType {
    MappedType {
        ty,
        extension: None,
    }
}

fn with_type(ty: LogicalType, formatted: &str) -> MappedType {
    MappedType {
        ty,
        extension: Some(json!({ "type": formatted })),
    }
}

fn native(formatted: &str) -> MappedType {
    with_type(LogicalType::Native, formatted)
}

/// Maps the output of `format_type(oid, typmod)`. `enums` resolves a type name
/// exactly as `format_type` prints it to the model ID of an enum type.
pub fn map_type(formatted: &str, enums: &dyn Fn(&str) -> Option<Id>) -> MappedType {
    if let Some(item) = formatted.strip_suffix("[]") {
        let item = map_type(item, enums);
        return MappedType {
            ty: LogicalType::Array {
                item: Box::new(item.ty),
            },
            extension: item.extension.map(|e| json!({ "item": e })),
        };
    }
    match formatted {
        "boolean" => return plain(LogicalType::Bool),
        "smallint" => return plain(LogicalType::Int { bits: IntBits::B16 }),
        "integer" => return plain(LogicalType::Int { bits: IntBits::B32 }),
        "bigint" => return plain(LogicalType::Int { bits: IntBits::B64 }),
        "numeric" => return native("numeric"),
        "real" => return plain(LogicalType::Float { bits: 32 }),
        "double precision" => return plain(LogicalType::Float { bits: 64 }),
        "text" => return plain(LogicalType::Text { max_len: None }),
        "character varying" => {
            return with_type(LogicalType::Text { max_len: None }, formatted);
        }
        "citext" | "name" => return native(formatted),
        "bytea" => return plain(LogicalType::Bytes),
        "uuid" => return plain(LogicalType::Uuid),
        "date" => return plain(LogicalType::Date),
        "interval" => return plain(LogicalType::Interval),
        "jsonb" => return plain(LogicalType::Json),
        "json" => return with_type(LogicalType::Json, formatted),
        _ => {}
    }
    if let Some(mapped) = map_parameterized(formatted) {
        return mapped;
    }
    match enums(formatted) {
        Some(type_id) => plain(LogicalType::Enum { type_id }),
        None => native(formatted),
    }
}

/// Splits `base(args)rest`; `None` if there is no parenthesis.
fn split_args(s: &str) -> Option<(&str, &str, &str)> {
    let open = s.find('(')?;
    let close = open + s[open..].find(')')?;
    Some((&s[..open], &s[open + 1..close], &s[close + 1..]))
}

fn map_parameterized(formatted: &str) -> Option<MappedType> {
    if let Some((base, args, rest)) = split_args(formatted) {
        return match (base, rest) {
            ("numeric", "") => {
                let (p, s) = match args.split_once(',') {
                    Some((p, s)) => (p.trim().parse().ok()?, s.trim().parse().ok()?),
                    None => (args.trim().parse().ok()?, 0),
                };
                Some(plain(LogicalType::Decimal {
                    precision: p,
                    scale: s,
                }))
            }
            ("character varying", "") => Some(plain(LogicalType::Text {
                max_len: Some(args.parse().ok()?),
            })),
            ("character", "") => Some(with_type(
                LogicalType::Text {
                    max_len: Some(args.parse().ok()?),
                },
                formatted,
            )),
            ("time", _) | ("timestamp", _) => {
                let tz = match rest {
                    " with time zone" => true,
                    " without time zone" => false,
                    _ => return None,
                };
                let precision: u32 = args.parse().ok()?;
                let ty = if base == "time" {
                    LogicalType::Time { tz }
                } else {
                    LogicalType::Timestamp { tz }
                };
                Some(MappedType {
                    ty,
                    extension: Some(json!({ "precision": precision })),
                })
            }
            ("interval", _) => Some(native_interval(formatted)),
            _ => None,
        };
    }
    match formatted {
        "time without time zone" => Some(plain(LogicalType::Time { tz: false })),
        "time with time zone" => Some(plain(LogicalType::Time { tz: true })),
        "timestamp without time zone" => Some(plain(LogicalType::Timestamp { tz: false })),
        "timestamp with time zone" => Some(plain(LogicalType::Timestamp { tz: true })),
        s if s.starts_with("interval ") => Some(native_interval(s)),
        _ => None,
    }
}

/// `interval` with fields or precision keeps the exact type.
fn native_interval(formatted: &str) -> MappedType {
    with_type(LogicalType::Interval, formatted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use databee_model::{IdGen, SeqIdGen};

    fn no_enums(_: &str) -> Option<Id> {
        None
    }

    fn map(s: &str) -> MappedType {
        map_type(s, &no_enums)
    }

    fn assert_plain(s: &str, ty: LogicalType) {
        assert_eq!(map(s), plain(ty), "{s}");
    }

    fn assert_ext(s: &str, ty: LogicalType, ext: Value) {
        assert_eq!(
            map(s),
            MappedType {
                ty,
                extension: Some(ext)
            },
            "{s}"
        );
    }

    #[test]
    fn boolean_and_integers() {
        assert_plain("boolean", LogicalType::Bool);
        assert_plain("smallint", LogicalType::Int { bits: IntBits::B16 });
        assert_plain("integer", LogicalType::Int { bits: IntBits::B32 });
        assert_plain("bigint", LogicalType::Int { bits: IntBits::B64 });
    }

    #[test]
    fn numeric_with_and_without_precision() {
        assert_plain(
            "numeric(12,2)",
            LogicalType::Decimal {
                precision: 12,
                scale: 2,
            },
        );
        assert_plain(
            "numeric(10,0)",
            LogicalType::Decimal {
                precision: 10,
                scale: 0,
            },
        );
        assert_ext("numeric", LogicalType::Native, json!({"type": "numeric"}));
    }

    #[test]
    fn floats() {
        assert_plain("real", LogicalType::Float { bits: 32 });
        assert_plain("double precision", LogicalType::Float { bits: 64 });
    }

    #[test]
    fn text_family() {
        assert_plain("text", LogicalType::Text { max_len: None });
        assert_plain(
            "character varying(200)",
            LogicalType::Text { max_len: Some(200) },
        );
        assert_ext(
            "character varying",
            LogicalType::Text { max_len: None },
            json!({"type": "character varying"}),
        );
        assert_ext(
            "character(3)",
            LogicalType::Text { max_len: Some(3) },
            json!({"type": "character(3)"}),
        );
        assert_ext("citext", LogicalType::Native, json!({"type": "citext"}));
        assert_ext("name", LogicalType::Native, json!({"type": "name"}));
    }

    #[test]
    fn simple_types() {
        assert_plain("bytea", LogicalType::Bytes);
        assert_plain("uuid", LogicalType::Uuid);
        assert_plain("date", LogicalType::Date);
        assert_plain("interval", LogicalType::Interval);
        assert_plain("jsonb", LogicalType::Json);
        assert_ext("json", LogicalType::Json, json!({"type": "json"}));
    }

    #[test]
    fn interval_with_fields_keeps_exact_type() {
        assert_ext(
            "interval year to month",
            LogicalType::Interval,
            json!({"type": "interval year to month"}),
        );
        assert_ext(
            "interval(3)",
            LogicalType::Interval,
            json!({"type": "interval(3)"}),
        );
    }

    #[test]
    fn time_and_timestamp() {
        assert_plain("time without time zone", LogicalType::Time { tz: false });
        assert_plain("time with time zone", LogicalType::Time { tz: true });
        assert_plain(
            "timestamp without time zone",
            LogicalType::Timestamp { tz: false },
        );
        assert_plain(
            "timestamp with time zone",
            LogicalType::Timestamp { tz: true },
        );
        assert_ext(
            "time(3) without time zone",
            LogicalType::Time { tz: false },
            json!({"precision": 3}),
        );
        assert_ext(
            "timestamp(6) with time zone",
            LogicalType::Timestamp { tz: true },
            json!({"precision": 6}),
        );
    }

    #[test]
    fn arrays_carry_the_element_extension() {
        let int = LogicalType::Int { bits: IntBits::B32 };
        assert_plain(
            "integer[]",
            LogicalType::Array {
                item: Box::new(int),
            },
        );
        assert_ext(
            "citext[]",
            LogicalType::Array {
                item: Box::new(LogicalType::Native),
            },
            json!({"item": {"type": "citext"}}),
        );
        assert_plain(
            "numeric(5,2)[]",
            LogicalType::Array {
                item: Box::new(LogicalType::Decimal {
                    precision: 5,
                    scale: 2,
                }),
            },
        );
    }

    #[test]
    fn enums_resolve_by_formatted_name() {
        let id = SeqIdGen::new().next_id();
        let lookup = |s: &str| (s == "order_status").then_some(id);
        assert_eq!(
            map_type("order_status", &lookup),
            plain(LogicalType::Enum { type_id: id })
        );
        assert_eq!(
            map_type("order_status[]", &lookup).ty,
            LogicalType::Array {
                item: Box::new(LogicalType::Enum { type_id: id })
            }
        );
    }

    #[test]
    fn everything_else_is_native_with_the_exact_type() {
        for s in [
            "inet",
            "money",
            "bit(8)",
            "tsvector",
            "other.mood",
            "\"Odd Type\"",
            "point",
        ] {
            assert_ext(s, LogicalType::Native, json!({"type": s}));
        }
    }
}
