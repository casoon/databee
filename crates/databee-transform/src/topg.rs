//! MySQL/MariaDB, SQLite and SQL Server to PostgreSQL.

mod mssql;

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{
    BigintUnsigned, CaseInsensitiveUnique, Check, ComputedColumn, DatetimeStrategy, Dialect,
    Entity, EntityKind, EnumStrategy, Expr, Extensions, Field, Fulltext, IdentityKind, Index,
    IndexPart, IntBits, LogicalType, Mapping, MoneyType, PrefixIndex, Project, RowversionType,
    SetStrategy, Spatial, Tinyint1, TinyintRange, TypeDef, TypeKind, ZeroDate,
};
use serde_json::{Map, Value, json};

use crate::ctx::{At, Ctx, derive_id, expr_text, ext_data, ext_of, id_map, quote_literal};
use crate::expr::{ExprOptions, Translated, translate};
use crate::report::{self, Class, Report};
use crate::rules::{ValueRule, ZeroDateAction, is_zero_date};
use crate::{DataPlan, Transformed};

/// Longest identifier PostgreSQL keeps.
const MAX_NAME: usize = 63;

pub(crate) fn to_postgres(source: &Project, mapping: &Mapping) -> Transformed {
    let mut sp = source.clone();
    sp.canonicalize();
    let src = &sp;
    let mut cx = Ctx::new(src, Dialect::Postgres, mapping);
    let from = src.dialect;

    let mut target = Project {
        format_version: src.format_version,
        name: format!("{}-postgres", src.name),
        dialect: Dialect::Postgres,
        extensions: Extensions::default(),
        namespaces: src.namespaces.clone(),
        entities: Vec::new(),
        types: src.types.clone(),
        domains: src.domains.clone(),
        lint: src.lint.clone(),
    };

    project_settings(&mut cx, src);
    for ns in &mut target.namespaces {
        let data = ext_data(&ns.extensions, from);
        if !data.is_empty() {
            let at = At {
                object: ns.name.clone(),
                file: Some("schema/namespaces.json".into()),
                json_path: None,
                id: Some(ns.id),
            };
            let keys: Vec<String> = data.keys().cloned().collect();
            cx.note(
                report::DROPPED,
                Class::Equivalent,
                &at,
                format!(
                    "namespace is a PostgreSQL schema; {} ({}) are not carried, the database setting applies",
                    keys.join(", "),
                    describe(&data, &keys)
                ),
            );
        }
        ns.extensions = Extensions::default();
    }

    for e in &src.entities {
        let te = convert_entity(&mut cx, e, &mut target);
        target.entities.push(te);
    }
    foreign_key_types(&mut cx, &target);
    unique_names(&mut cx, &mut target);
    cx.unused_mapping();

    if !cx.pg_extensions.is_empty() || !cx.pg_collations.is_empty() {
        let mut data = Map::new();
        if !cx.pg_extensions.is_empty() {
            data.insert(
                "extensions".into(),
                json!(cx.pg_extensions.iter().collect::<Vec<_>>()),
            );
        }
        if !cx.pg_collations.is_empty() {
            data.insert(
                "collations".into(),
                Value::Array(
                    cx.pg_collations
                        .iter()
                        .map(|(n, l)| json!({"name": n, "locale": l}))
                        .collect(),
                ),
            );
        }
        target.extensions = ext_of(Dialect::Postgres, data);
    }
    target.canonicalize();

    let report = Report::new(from, Dialect::Postgres, cx.out);
    let data = DataPlan {
        columns: cx.rules,
        sequences: cx.sequences,
        id_map: id_map(&sp, &target),
        documents: Default::default(),
    };
    Transformed {
        project: target,
        report,
        data,
    }
}

pub(crate) fn describe(data: &Map<String, Value>, keys: &[String]) -> String {
    keys.iter()
        .map(|k| {
            let v = &data[k];
            match v {
                Value::String(s) => format!("{k} {s}"),
                other => format!("{k} {other}"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Server settings of the source project that the target model does not carry.
fn project_settings(cx: &mut Ctx<'_>, src: &Project) {
    let data = ext_data(&src.extensions, src.dialect);
    if data.is_empty() {
        return;
    }
    if src.dialect == Dialect::Mssql {
        mssql::project(cx, src, data);
        return;
    }
    let keys: Vec<String> = data.keys().cloned().collect();
    let at = At {
        object: src.name.clone(),
        file: Some("project.toml".into()),
        json_path: Some(format!("/extensions/{}", src.dialect)),
        id: None,
    };
    let mut message = format!(
        "source server settings are not part of the target model: {}",
        keys.join(", ")
    );
    if let Some(mode) = data.get("sql_mode").and_then(Value::as_str) {
        let strict = mode.contains("NO_ZERO_DATE");
        message.push_str(&format!(
            "; sql_mode {} zero dates ({mode})",
            if strict { "forbids" } else { "permits" }
        ));
    }
    cx.note(report::DROPPED, Class::Equivalent, &at, message);
}

fn is_ci(collation: &str) -> bool {
    let c = collation.to_ascii_lowercase();
    c.contains("_ci") || c == "nocase"
}

/// The collation of a column in the source, if it compares text case-insensitively.
fn ci_collation(cx: &Ctx<'_>, e: &Entity, f: &Field) -> Option<String> {
    if cx.source == Dialect::Mssql {
        return mssql::ci_collation(cx, f);
    }
    let own = ext_data(&f.extensions, cx.source);
    let table = ext_data(&e.extensions, cx.source);
    let c = own.get("collation").and_then(Value::as_str).or_else(|| {
        own.get("charset")?;
        table.get("collation").and_then(Value::as_str)
    })?;
    is_ci(c).then(|| c.to_owned())
}

/// What a column became.
struct Typed {
    ty: LogicalType,
    ext: Map<String, Value>,
    rules: Vec<ValueRule>,
    nullable: bool,
    /// Defaults `0` and `1` are `false` and `true`.
    bool_column: bool,
    /// The column holds dates: a zero date default is a decision.
    dates: bool,
    /// The column is a `text[]` made from a SET.
    set_array: bool,
    /// An integer column, so it can be an identity column.
    integer: bool,
    /// A decision about the type is open (the type is a placeholder).
    open: bool,
    /// The column is no longer what the source expressions assume (boolean, array).
    changed_semantics: bool,
    new_type: Option<TypeDef>,
    check: Option<Check>,
    /// The column is left out of the target (decision).
    dropped: bool,
}

impl Typed {
    fn new(ty: LogicalType, nullable: bool) -> Typed {
        let integer = matches!(ty, LogicalType::Int { .. });
        Typed {
            ty,
            ext: Map::new(),
            rules: Vec::new(),
            nullable,
            bool_column: false,
            dates: false,
            set_array: false,
            integer,
            open: false,
            changed_semantics: false,
            new_type: None,
            check: None,
            dropped: false,
        }
    }
}

fn int(bits: u8) -> LogicalType {
    LogicalType::Int {
        bits: IntBits::try_from(bits).expect("valid width"),
    }
}

struct MyType {
    base: String,
    args: Option<String>,
    unsigned: bool,
    zerofill: bool,
}

fn parse_mysql_type(f: &Field, ext: &Map<String, Value>) -> MyType {
    let mut unsigned = ext.get("unsigned") == Some(&Value::Bool(true));
    let mut zerofill = ext.get("zerofill") == Some(&Value::Bool(true));
    if let Some(text) = ext.get("type").and_then(Value::as_str) {
        let end = text.find(['(', ' ']).unwrap_or(text.len());
        let base = text[..end].to_ascii_lowercase();
        let args = text[end..].strip_prefix('(').and_then(|r| {
            let close = r.find(')')?;
            Some(r[..close].to_owned())
        });
        let lower = text.to_ascii_lowercase();
        unsigned |= lower.contains(" unsigned");
        zerofill |= lower.contains("zerofill");
        return MyType {
            base,
            args,
            unsigned,
            zerofill,
        };
    }
    let (base, args) = match &f.ty {
        LogicalType::Int { bits } => (
            match u8::from(*bits) {
                16 => "smallint",
                32 => "int",
                _ => "bigint",
            },
            None,
        ),
        LogicalType::Bool => ("tinyint", Some("1".to_owned())),
        LogicalType::Decimal { .. } => ("decimal", None),
        LogicalType::Float { bits } => (if *bits <= 32 { "float" } else { "double" }, None),
        LogicalType::Text { max_len: Some(_) } => ("varchar", None),
        LogicalType::Text { max_len: None } => ("text", None),
        LogicalType::Bytes => ("blob", None),
        LogicalType::Date => ("date", None),
        LogicalType::Time { .. } => ("time", None),
        LogicalType::Timestamp { tz: false } => ("datetime", None),
        LogicalType::Timestamp { tz: true } => ("timestamp", None),
        LogicalType::Json => ("json", None),
        _ => ("unknown", None),
    };
    MyType {
        base: base.to_owned(),
        args,
        unsigned,
        zerofill,
    }
}

fn values_of(ext: &Map<String, Value>) -> Vec<String> {
    ext.get("values")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn simple_name(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        s.to_owned()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

fn mysql_type(
    cx: &mut Ctx<'_>,
    e: &Entity,
    f: &Field,
    at: &At,
    ext: &mut Map<String, Value>,
) -> Typed {
    let t = parse_mysql_type(f, ext);
    let mut out = Typed::new(f.ty.clone(), f.nullable);
    let set_values = values_of(ext);
    let table = e.name.clone();
    let precision =
        |args: &Option<String>| args.as_deref().and_then(|a| a.trim().parse::<u32>().ok());
    let note = |cx: &mut Ctx<'_>, class: Class, message: String| {
        cx.note(report::TYPE, class, at, message);
    };
    let sql = ext
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| t.base.clone());
    match t.base.as_str() {
        "tinyint" if t.args.as_deref() == Some("1") && !t.unsigned => {
            match cx.decide_field(e, f, |d| d.tinyint1) {
                Some(Tinyint1::Bool) => {
                    out.ty = LogicalType::Bool;
                    out.integer = false;
                    out.bool_column = true;
                    out.changed_semantics = true;
                    out.rules.push(ValueRule::TinyintToBool);
                    cx.note(
                        report::TINYINT1,
                        Class::Equivalent,
                        at,
                        "TINYINT(1) becomes boolean; values 0 and 1 become false and true, any other value stops the transfer",
                    )
                    .decision = Some("tinyint1");
                }
                Some(Tinyint1::Smallint) => {
                    out.ty = int(16);
                    cx.note(
                        report::TINYINT1,
                        Class::Equivalent,
                        at,
                        "TINYINT(1) becomes smallint, the values are kept",
                    )
                    .decision = Some("tinyint1");
                }
                None => {
                    out.ty = int(16);
                    out.open = true;
                    let c = cx.note(
                        report::TINYINT1,
                        Class::Manual,
                        at,
                        "TINYINT(1) is boolean only if the data has boolean meaning (values 0 and 1); smallint is the placeholder",
                    );
                    c.decision = Some("tinyint1");
                    c.options = vec!["bool", "smallint"];
                }
            }
        }
        "tinyint" => {
            out.ty = int(16);
            note(
                cx,
                Class::Equivalent,
                format!("{sql} becomes smallint (wider range)"),
            );
        }
        "smallint" if t.unsigned => {
            out.ty = int(32);
            note(
                cx,
                Class::Equivalent,
                format!("{sql} becomes integer (range 0..65535)"),
            );
        }
        "smallint" => {
            out.ty = int(16);
            note(cx, Class::Exact, "smallint".into());
        }
        "mediumint" => {
            out.ty = int(32);
            note(
                cx,
                Class::Equivalent,
                format!("{sql} becomes integer (wider range)"),
            );
        }
        "int" | "integer" if t.unsigned => {
            out.ty = int(64);
            note(
                cx,
                Class::Equivalent,
                format!("{sql} becomes bigint (range 0..4294967295)"),
            );
        }
        "int" | "integer" => {
            out.ty = int(32);
            note(cx, Class::Exact, "integer".into());
        }
        "bigint" if t.unsigned => match cx.decide_field(e, f, |d| d.bigint_unsigned) {
            Some(BigintUnsigned::Numeric20) => {
                out.ty = LogicalType::Decimal {
                    precision: 20,
                    scale: 0,
                };
                out.integer = false;
                cx.note(
                    report::BIGINT_UNSIGNED,
                    Class::Equivalent,
                    at,
                    "BIGINT UNSIGNED becomes numeric(20,0), the whole range is kept",
                )
                .decision = Some("bigint_unsigned");
            }
            Some(BigintUnsigned::Bigint) => {
                out.ty = int(64);
                out.rules.push(ValueRule::UnsignedToBigint);
                cx.note(
                    report::BIGINT_UNSIGNED,
                    Class::Equivalent,
                    at,
                    "BIGINT UNSIGNED becomes bigint on the confirmed range 0..9223372036854775807; a larger value stops the transfer",
                )
                .decision = Some("bigint_unsigned");
            }
            None => {
                out.ty = LogicalType::Decimal {
                    precision: 20,
                    scale: 0,
                };
                out.integer = false;
                out.open = true;
                let c = cx.note(
                    report::BIGINT_UNSIGNED,
                    Class::Manual,
                    at,
                    "BIGINT UNSIGNED reaches 18446744073709551615, bigint stops at 9223372036854775807; numeric(20,0) is the placeholder (it cannot be an identity column)",
                );
                c.decision = Some("bigint_unsigned");
                c.options = vec!["numeric20", "bigint"];
            }
        },
        "bigint" => {
            out.ty = int(64);
            note(cx, Class::Exact, "bigint".into());
        }
        "decimal" | "numeric" | "dec" | "fixed" => {
            if t.unsigned {
                note(
                    cx,
                    Class::Lossy,
                    "DECIMAL UNSIGNED becomes numeric; the sign restriction is not kept".into(),
                );
            } else {
                note(cx, Class::Exact, "numeric".into());
            }
        }
        "float" | "double" | "real" => {
            if t.unsigned {
                note(
                    cx,
                    Class::Lossy,
                    format!(
                        "{sql} becomes a floating point type; the sign restriction is not kept"
                    ),
                );
            } else {
                note(cx, Class::Exact, "floating point".into());
            }
        }
        "char" => {
            let n = precision(&t.args).unwrap_or(1);
            out.ty = LogicalType::Text { max_len: Some(n) };
            out.ext
                .insert("type".into(), json!(format!("character({n})")));
            note(
                cx,
                Class::Equivalent,
                format!(
                    "CHAR({n}) becomes character({n}); PostgreSQL pads, MySQL strips trailing spaces when reading"
                ),
            );
        }
        "varchar" => note(cx, Class::Exact, "character varying".into()),
        "tinytext" | "text" | "mediumtext" | "longtext" => {
            out.ty = LogicalType::Text { max_len: None };
            let limit = match t.base.as_str() {
                "tinytext" => "255 bytes",
                "text" => "64 KB",
                "mediumtext" => "16 MB",
                _ => "4 GB",
            };
            note(
                cx,
                Class::Equivalent,
                format!(
                    "{} becomes text; the size limit of {limit} is not kept",
                    t.base.to_uppercase()
                ),
            );
        }
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => {
            out.ty = LogicalType::Bytes;
            note(
                cx,
                Class::Equivalent,
                format!(
                    "{} becomes bytea; length limit and padding are not kept",
                    t.base.to_uppercase()
                ),
            );
        }
        "date" => {
            out.dates = true;
            note(cx, Class::Exact, "date".into());
        }
        "time" => {
            out.ty = LogicalType::Time { tz: false };
            note(
                cx,
                Class::Lossy,
                "TIME becomes time; MySQL times reach -838:59:59..838:59:59, time holds 00:00:00..24:00:00".into(),
            );
        }
        "datetime" => {
            out.dates = true;
            let zone_decision = cx.decide_field(e, f, |d| d.datetime);
            if zone_decision == Some(DatetimeStrategy::Timestamptz) {
                let zone = cx
                    .decide_field(e, f, |d| d.source_time_zone.clone())
                    .or_else(|| source_zone(cx));
                match zone {
                    Some(zone) => {
                        out.ty = LogicalType::Timestamp { tz: true };
                        out.rules
                            .push(ValueRule::AssumeTimeZone { zone: zone.clone() });
                        cx.note(
                            report::DATETIME,
                            Class::Equivalent,
                            at,
                            format!("DATETIME becomes timestamptz; the values are read in the time zone {zone}"),
                        )
                        .decision = Some("datetime");
                    }
                    None => {
                        out.ty = LogicalType::Timestamp { tz: false };
                        out.open = true;
                        let c = cx.note(
                            report::DATETIME,
                            Class::Manual,
                            at,
                            "timestamptz needs the time zone of the DATETIME values and the source does not name one (`time_zone` is SYSTEM or unknown); timestamp is the placeholder",
                        );
                        c.decision = Some("source_time_zone");
                        c.options = vec!["IANA name", "+HH:MM"];
                    }
                }
            } else {
                out.ty = LogicalType::Timestamp { tz: false };
                cx.note(
                    report::DATETIME,
                    Class::Equivalent,
                    at,
                    "DATETIME becomes timestamp without time zone, the value is kept as written",
                )
                .decision = Some("datetime");
            }
        }
        "timestamp" => {
            out.ty = LogicalType::Timestamp { tz: true };
            out.dates = true;
            note(
                cx,
                Class::Equivalent,
                "TIMESTAMP becomes timestamptz (read as UTC); the range ends 2038-01-19 in MySQL"
                    .into(),
            );
        }
        "year" => {
            out.ty = int(16);
            out.integer = false;
            note(cx, Class::Equivalent, "YEAR becomes smallint".into());
        }
        "json" => {
            out.ty = LogicalType::Json;
            note(
                cx,
                Class::Equivalent,
                "JSON becomes jsonb; key order, duplicate keys and number formatting are not kept"
                    .into(),
            );
        }
        "bit" => {
            let width = precision(&t.args).unwrap_or(1);
            out.ty = LogicalType::Native;
            out.ext
                .insert("type".into(), json!(format!("bit({width})")));
            out.rules.push(ValueRule::BitToBinaryString { width });
            note(
                cx,
                Class::Equivalent,
                format!("BIT({width}) becomes bit({width}); the number is written as a bit string"),
            );
        }
        "enum" => enum_type(cx, e, f, at, &set_values, &mut out, &table),
        "set" => set_type(cx, e, f, at, &set_values, &mut out, &table),
        "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geometrycollection" => {
            let pg_type = match t.base.as_str() {
                "geometry" => "geometry".to_owned(),
                "geometrycollection" => "geometry(GeometryCollection)".to_owned(),
                other => format!("geometry({})", capitalize(other)),
            };
            out.ty = LogicalType::Native;
            match cx.decide_field(e, f, |d| d.spatial) {
                Some(Spatial::Postgis) => {
                    cx.pg_extensions.insert("postgis".into());
                    out.ext.insert("type".into(), json!(pg_type));
                    cx.note(
                        report::SPATIAL,
                        Class::Equivalent,
                        at,
                        format!(
                            "{} becomes {pg_type} (PostGIS); the values are read as WKT",
                            t.base.to_uppercase()
                        ),
                    )
                    .decision = Some("spatial");
                }
                Some(Spatial::Text) => {
                    out.ty = LogicalType::Text { max_len: None };
                    cx.note(
                        report::SPATIAL,
                        Class::Lossy,
                        at,
                        format!("{} becomes text holding the WKT; spatial functions and indexes are not available", t.base.to_uppercase()),
                    )
                    .decision = Some("spatial");
                }
                None => {
                    out.ty = LogicalType::Text { max_len: None };
                    out.open = true;
                    let c = cx.note(
                        report::SPATIAL,
                        Class::Manual,
                        at,
                        format!("{} needs the PostGIS extension in the target; text (WKT) is the placeholder", t.base.to_uppercase()),
                    );
                    c.decision = Some("spatial");
                    c.options = vec!["postgis", "text"];
                }
            }
        }
        other => unknown_type(cx, e, f, at, &mut out, &format!("type {other}")),
    }
    if t.zerofill {
        cx.note(
            report::DROPPED,
            Class::Lossy,
            at,
            "ZEROFILL (display with leading zeros) is not kept",
        );
    }
    ext.remove("type");
    ext.remove("unsigned");
    ext.remove("zerofill");
    out
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
        .unwrap_or_default()
}

/// The time zone of the source server as a name or offset, if it is one.
fn source_zone(cx: &Ctx<'_>) -> Option<String> {
    let data = ext_data(&cx.src.extensions, cx.source);
    let zone = data.get("time_zone").and_then(Value::as_str)?;
    (zone != "SYSTEM" && (zone.contains('/') || zone == "UTC" || zone.starts_with(['+', '-'])))
        .then(|| zone.to_owned())
}

fn enum_type(
    cx: &mut Ctx<'_>,
    e: &Entity,
    f: &Field,
    at: &At,
    values: &[String],
    out: &mut Typed,
    table: &str,
) {
    let strategy = cx.decide_field(e, f, |d| d.enum_strategy);
    let mut unique: Vec<String> = Vec::new();
    for v in values {
        if !unique.contains(v) {
            unique.push(v.clone());
        }
    }
    let list = unique
        .iter()
        .map(|v| quote_literal(v))
        .collect::<Vec<_>>()
        .join(", ");
    let type_name = fit_name(&format!("{table}_{}", f.name));
    match strategy {
        Some(EnumStrategy::PgEnum) => {
            let id = derive_id(f.id, "enum");
            out.new_type = Some(TypeDef {
                id,
                namespace: e.namespace,
                name: type_name.clone(),
                kind: TypeKind::Enum {
                    values: unique.clone(),
                },
                extensions: Extensions::default(),
            });
            out.ty = LogicalType::Enum { type_id: id };
            cx.note(
                report::ENUM,
                Class::Equivalent,
                at,
                format!(
                    "ENUM becomes the enum type {type_name} with {} values",
                    unique.len()
                ),
            )
            .decision = Some("enum_strategy");
        }
        Some(EnumStrategy::TextCheck) => {
            out.ty = LogicalType::Text { max_len: None };
            out.check = Some(Check {
                id: derive_id(f.id, "enum-check"),
                name: fit_name(&format!("{table}_{}_check", f.name)),
                name_generated: false,
                expr: Expr::new(format!("{} IN ({list})", simple_name(&f.name))),
                extensions: Extensions::default(),
            });
            cx.note(
                report::ENUM,
                Class::Equivalent,
                at,
                "ENUM becomes text with a check that lists the values (the order of the values is not kept)",
            )
            .decision = Some("enum_strategy");
        }
        Some(EnumStrategy::Text) => {
            out.ty = LogicalType::Text { max_len: None };
            cx.note(
                report::ENUM,
                Class::Lossy,
                at,
                "ENUM becomes text without a check; the allowed values and their order are not kept",
            )
            .decision = Some("enum_strategy");
        }
        None => {
            out.ty = LogicalType::Text { max_len: None };
            out.open = true;
            let c = cx.note(
                report::ENUM,
                Class::Manual,
                at,
                format!("ENUM ({list}) has no direct counterpart; text is the placeholder"),
            );
            c.decision = Some("enum_strategy");
            c.options = vec!["pg_enum", "text_check", "text"];
        }
    }
}

fn set_type(
    cx: &mut Ctx<'_>,
    e: &Entity,
    f: &Field,
    at: &At,
    values: &[String],
    out: &mut Typed,
    table: &str,
) {
    let strategy = cx.decide_field(e, f, |d| d.set_strategy);
    out.ty = LogicalType::Text { max_len: None };
    match strategy {
        Some(SetStrategy::TextArray) => {
            let list = values
                .iter()
                .map(|v| quote_literal(v))
                .collect::<Vec<_>>()
                .join(", ");
            out.ty = LogicalType::Array {
                item: Box::new(LogicalType::Text { max_len: None }),
            };
            out.set_array = true;
            out.changed_semantics = true;
            out.integer = false;
            out.rules.push(ValueRule::SetToArray);
            out.check = Some(Check {
                id: derive_id(f.id, "set-check"),
                name: fit_name(&format!("{table}_{}_check", f.name)),
                name_generated: false,
                expr: Expr::new(format!("{} <@ ARRAY[{list}]::text[]", simple_name(&f.name))),
                extensions: Extensions::default(),
            });
            cx.note(
                report::SET,
                Class::Equivalent,
                at,
                "SET becomes text[] with a check that allows the listed members; the member order of a value is not kept",
            )
            .decision = Some("set_strategy");
        }
        Some(SetStrategy::Text) => {
            cx.note(
                report::SET,
                Class::Lossy,
                at,
                "SET becomes text and keeps the comma separated value; the allowed members are not checked",
            )
            .decision = Some("set_strategy");
        }
        None => {
            out.open = true;
            let c = cx.note(
                report::SET,
                Class::Manual,
                at,
                format!(
                    "SET ({}) has no counterpart; text is the placeholder",
                    values.join(", ")
                ),
            );
            c.decision = Some("set_strategy");
            c.options = vec!["text_array", "text"];
        }
    }
}

/// A column whose type has no known counterpart: the decision `target_type`, else open.
fn unknown_type(cx: &mut Ctx<'_>, e: &Entity, f: &Field, at: &At, out: &mut Typed, what: &str) {
    match cx.decide_field(e, f, |d| d.target_type.clone()) {
        Some(t) => {
            out.ty = LogicalType::Native;
            out.integer = false;
            out.ext.insert("type".into(), json!(t));
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                format!(
                    "{what} becomes {t} as the mapping says; the values are transferred as they are"
                ),
            )
            .decision = Some("target_type");
        }
        None => {
            out.ty = LogicalType::Text { max_len: None };
            out.integer = false;
            out.open = true;
            let c = cx.note(
                report::TYPE,
                Class::Manual,
                at,
                format!("{what} has no known counterpart; text is the placeholder"),
            );
            c.decision = Some("target_type");
            c.options = vec!["a PostgreSQL type, e.g. text, numeric, jsonb"];
        }
    }
}

fn sqlite_type(
    cx: &mut Ctx<'_>,
    e: &Entity,
    f: &Field,
    at: &At,
    ext: &mut Map<String, Value>,
) -> Typed {
    let declared = ext.get("type").and_then(Value::as_str).map(str::to_owned);
    let mut out = Typed::new(f.ty.clone(), f.nullable);
    match &f.ty {
        LogicalType::Native => {
            let d = declared.clone().unwrap_or_default();
            if d == "NUMERIC" {
                out.ext.insert("type".into(), json!("numeric"));
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    at,
                    "NUMERIC (numeric affinity) becomes numeric; a value stored as text or integer is converted by the transfer",
                );
            } else {
                let what = if d.is_empty() {
                    "no declared type".to_owned()
                } else {
                    format!("declared type {d}")
                };
                unknown_type(cx, e, f, at, &mut out, &what);
            }
        }
        LogicalType::Int { bits } => {
            let w = u8::from(*bits);
            let declared_name = declared.as_deref().unwrap_or("INTEGER");
            let msg = match (declared_name, w) {
                ("UNSIGNED BIG INT", _) => {
                    "UNSIGNED BIG INT becomes bigint; the sign restriction is not kept".to_owned()
                }
                (_, 64) => "INTEGER becomes bigint (SQLite integers have up to 64 bits)".to_owned(),
                _ => format!(
                    "{declared_name} becomes {}",
                    if w == 16 { "smallint" } else { "integer" }
                ),
            };
            cx.note(
                report::TYPE,
                if matches!(declared_name, "UNSIGNED BIG INT") {
                    Class::Lossy
                } else {
                    Class::Equivalent
                },
                at,
                msg,
            );
        }
        LogicalType::Bool => {
            out.bool_column = true;
            out.changed_semantics = true;
            out.rules.push(ValueRule::TinyintToBool);
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "BOOLEAN (stored as 0 and 1) becomes boolean; any other stored value stops the transfer",
            );
        }
        LogicalType::Decimal { .. } => {
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "DECIMAL becomes numeric; SQLite stores it as a float or integer",
            );
        }
        LogicalType::Float { .. } => {
            cx.note(report::TYPE, Class::Exact, at, "floating point");
        }
        LogicalType::Text { .. } => {
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "text (SQLite does not enforce the declared length)",
            );
        }
        LogicalType::Bytes => {
            cx.note(report::TYPE, Class::Equivalent, at, "BLOB becomes bytea");
        }
        LogicalType::Date => {
            out.dates = true;
            cx.note(report::TYPE, Class::Equivalent, at, "DATE becomes date; SQLite stores it as text, an unparseable value stops the transfer");
        }
        LogicalType::Time { .. } => {
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "TIME becomes time; SQLite stores it as text",
            );
        }
        LogicalType::Timestamp { tz } => {
            out.dates = true;
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                format!(
                    "{} becomes timestamp{}; SQLite stores it as text",
                    if *tz { "TIMESTAMP" } else { "DATETIME" },
                    if *tz { "tz" } else { "" }
                ),
            );
        }
        LogicalType::Json => {
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "JSON becomes jsonb; the text must be valid JSON",
            );
        }
        _ => {
            cx.note(report::TYPE, Class::Equivalent, at, "type kept");
        }
    }
    ext.remove("type");
    ext.remove("affinity");
    out
}

/// The text of an expression and whether it is translated for PostgreSQL; `Manual` results are
/// resolved by `[expressions]` of the mapping.
enum Resolved {
    Done {
        text: String,
        exact: bool,
        decided: bool,
    },
    Dropped,
    Open(String),
}

fn resolve_expression(
    cx: &mut Ctx<'_>,
    at: &At,
    text: &str,
    bool_column: bool,
    changed: &[String],
) -> Resolved {
    let options = ExprOptions {
        bool_column,
        text_columns: Some(&cx.text_columns),
        bool_columns: Some(&cx.bool_columns),
    };
    match translate(text, cx.source, Dialect::Postgres, options) {
        Translated::Ok { text: out, exact } => {
            if let Some(name) = changed.iter().find(|n| mentions(&out, n)) {
                if let Some(r) = decided(cx, at) {
                    return r;
                }
                return Resolved::Open(format!(
                    "the expression uses the column {name}, whose type changed (boolean or array); rewrite it for the new type"
                ));
            }
            Resolved::Done {
                text: out,
                exact,
                decided: false,
            }
        }
        Translated::Manual(reason) => decided(cx, at).unwrap_or(Resolved::Open(reason)),
    }
}

fn decided(cx: &mut Ctx<'_>, at: &At) -> Option<Resolved> {
    let d = cx.expression_decision(at)?;
    if d.drop {
        return Some(Resolved::Dropped);
    }
    d.translate.as_ref().map(|t| Resolved::Done {
        text: t.clone(),
        exact: false,
        decided: true,
    })
}

/// True if `name` appears in `text` as a word.
fn mentions(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(i) = text[from..].find(name) {
        let start = from + i;
        let end = start + name.len();
        let before = start == 0 || !is_word(bytes[start - 1]);
        let after = end >= bytes.len() || !is_word(bytes[end]);
        if before && after {
            return true;
        }
        from = end;
    }
    false
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Names of columns of `e` that are boolean or arrays now.
struct Converted {
    fields: Vec<Field>,
    checks: Vec<Check>,
    types: Vec<TypeDef>,
    changed: Vec<String>,
    /// `(field id, Typed.open)` unused placeholder flags.
    ci: BTreeMap<databee_model::Id, String>,
    /// Columns left out of the target (decision).
    dropped: Vec<databee_model::Id>,
}

fn convert_entity(cx: &mut Ctx<'_>, e: &Entity, target: &mut Project) -> Entity {
    let from = cx.source;
    let at_table = cx.at_table(e);
    let mut te = e.clone();
    if from == Dialect::Mssql {
        cx.text_columns = e
            .fields
            .iter()
            .filter(|f| matches!(f.ty, LogicalType::Text { .. }))
            .map(|f| f.name.to_ascii_lowercase())
            .collect();
        cx.bool_columns = e
            .fields
            .iter()
            .filter(|f| matches!(f.ty, LogicalType::Bool))
            .map(|f| f.name.to_ascii_lowercase())
            .collect();
    }

    if e.kind != EntityKind::Table {
        cx.note(
            report::UNSUPPORTED,
            Class::Unsupported,
            &at_table,
            "only tables have a counterpart in the target",
        );
    }

    // Table properties.
    let mut table_ext = ext_data(&e.extensions, from);
    if !table_ext.is_empty() {
        let keys: Vec<String> = table_ext.keys().cloned().collect();
        let myisam = table_ext
            .get("engine")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.eq_ignore_ascii_case("innodb"));
        let class = if myisam {
            Class::Lossy
        } else {
            Class::Equivalent
        };
        let mut msg = format!(
            "table properties are not carried: {}",
            describe(&table_ext, &keys)
        );
        if myisam {
            msg.push_str("; the engine is not transactional, PostgreSQL tables always are");
        }
        cx.note(report::DROPPED, class, &at_table, msg);
        table_ext.clear();
    }
    te.extensions = Extensions::default();

    // Fields.
    let converted = convert_fields(cx, e);
    te.fields = converted.fields;
    te.checks = Vec::new();
    target.types.extend(converted.types);
    let ci_fields = converted.ci;
    let changed = converted.changed;
    let dropped = converted.dropped;

    // Collation of text comparison.
    let ci_columns: Vec<&str> = e
        .fields
        .iter()
        .filter(|f| ci_fields.contains_key(&f.id))
        .map(|f| f.name.as_str())
        .collect();
    if !ci_columns.is_empty() {
        cx.note(
            report::COLLATION,
            Class::Lossy,
            &at_table,
            format!(
                "{} compare{} text case-insensitively in the source; PostgreSQL compares case-sensitively ({})",
                columns_text(&ci_columns),
                if ci_columns.len() == 1 { "s" } else { "" },
                ci_fields.values().cloned().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ")
            ),
        );
    }

    // Primary key.
    if let Some(pk) = &mut te.primary_key {
        pk.extensions = Extensions::default();
        if !(from == Dialect::Mssql && !pk.name_generated) {
            pk.name = None;
        }
        pk.name_generated = false;
    }

    // Unique keys.
    let mut keys = Vec::new();
    let mut extra_indexes = Vec::new();
    if from == Dialect::Mssql
        && let Some(pk) = &e.primary_key
        && let CiOutcome::LowerIndex(parts) = ci_unique(
            cx,
            e,
            &mut te.fields,
            &at_table.aspect("primary_key"),
            &pk.fields,
            &ci_fields,
            pk.name.as_deref().unwrap_or("primary key"),
            "primary key",
        )
    {
        extra_indexes.push(Index {
            id: derive_id(pk.id, "ci-unique"),
            name: fit_name(&format!(
                "{}_{}_ci_key",
                e.name,
                field_names(e, &pk.fields).join("_")
            )),
            name_generated: false,
            unique: true,
            parts,
            predicate: None,
            extensions: Extensions::default(),
        });
    }
    for (i, k) in e.unique_keys.iter().enumerate() {
        let at = cx.at_unique(e, i);
        if from == Dialect::Mssql {
            mssql::unique_notes(
                cx,
                e,
                &at,
                &k.fields,
                &ext_data(&k.extensions, from),
                k.name.as_deref().unwrap_or("unique key"),
                false,
            );
        }
        let mut key = k.clone();
        key.extensions = Extensions::default();
        if k.name_generated {
            key.name = None;
            key.name_generated = false;
        }
        match ci_unique(
            cx,
            e,
            &mut te.fields,
            &at,
            &k.fields,
            &ci_fields,
            k.name.as_deref().unwrap_or("unique key"),
            "unique key",
        ) {
            CiOutcome::Keep => keys.push(key),
            CiOutcome::LowerIndex(parts) => {
                extra_indexes.push(Index {
                    id: k.id,
                    name: match (&k.name, k.name_generated) {
                        (Some(n), false) => n.clone(),
                        _ => format!("{}_{}_key", e.name, field_names(e, &k.fields).join("_")),
                    },
                    name_generated: false,
                    unique: true,
                    parts,
                    predicate: None,
                    extensions: Extensions::default(),
                });
            }
        }
    }
    te.unique_keys = keys;

    // Foreign keys.
    for fk in &mut te.foreign_keys {
        fk.extensions = Extensions::default();
    }

    // Checks.
    let mut checks: Vec<Check> = Vec::new();
    for (i, c) in e.checks.iter().enumerate() {
        let at = cx.at_check(e, i);
        let mut ext = ext_data(&c.extensions, from);
        if ext.get("enforced") == Some(&Value::Bool(false)) {
            cx.note(
                report::CHECK,
                Class::Lossy,
                &at,
                "the check is not enforced in the source (NOT ENFORCED); PostgreSQL has no such state, so it is left out",
            )
            .original = Some(expr_text(&c.expr).to_owned());
            continue;
        }
        ext.remove("enforced");
        leftovers(cx, &at, &ext);
        match resolve_expression(cx, &at, expr_text(&c.expr), false, &changed) {
            Resolved::Done {
                text,
                exact,
                decided,
            } => {
                let class = if exact && !decided {
                    Class::Exact
                } else {
                    Class::Equivalent
                };
                if class != Class::Exact || decided {
                    let n = cx.note(
                        report::CHECK,
                        class,
                        &at,
                        format!("check translated: {text}"),
                    );
                    if decided {
                        n.decision = Some("expressions");
                    }
                }
                let mut nc = c.clone();
                nc.expr = Expr::new(text);
                nc.extensions = Extensions::default();
                checks.push(nc);
            }
            Resolved::Dropped => {
                cx.note(
                    report::CHECK,
                    Class::Lossy,
                    &at,
                    "check left out as the mapping says",
                )
                .decision = Some("expressions");
            }
            Resolved::Open(reason) => {
                let n = cx.note(
                    report::EXPRESSION,
                    Class::Manual,
                    &at,
                    format!("check cannot be translated ({reason}); it is left out until the mapping gives its translation"),
                );
                n.original = Some(expr_text(&c.expr).to_owned());
                n.decision = Some("expressions");
            }
        }
    }
    checks.extend(converted.checks);
    te.checks = checks;

    // Indexes.
    let mut indexes = Vec::new();
    for (i, ix) in e.indexes.iter().enumerate() {
        let at = cx.at_index(e, i);
        if let Some(gone) = ix.parts.iter().find_map(|p| match p {
            IndexPart::Field(id) if dropped.contains(id) => Some(*id),
            _ => None,
        }) {
            let name = e
                .fields
                .iter()
                .find(|f| f.id == gone)
                .map_or("", |f| f.name.as_str());
            cx.note(
                report::INDEX,
                Class::Lossy,
                &at,
                format!("index is left out because the column {name} is left out"),
            );
            continue;
        }
        if let Some(n) = convert_index(cx, e, &mut te.fields, ix, &at, &ci_fields, &changed) {
            indexes.push(n);
        }
    }
    indexes.extend(extra_indexes);
    // Extra indexes of FULLTEXT and prefix conversions already are in `indexes`.
    te.indexes = indexes;

    // Comments.
    if te.comment.is_none() {
        te.comment = e.comment.clone();
    }
    te
}

pub(crate) fn columns_text(names: &[&str]) -> String {
    match names {
        [one] => format!("column {one}"),
        many if many.len() <= 4 => format!("columns {}", many.join(", ")),
        many => format!("{} columns ({}, ...)", many.len(), many[..3].join(", ")),
    }
}

fn field_names<'a>(e: &'a Entity, ids: &[databee_model::Id]) -> Vec<&'a str> {
    ids.iter()
        .filter_map(|id| {
            e.fields
                .iter()
                .find(|f| f.id == *id)
                .map(|f| f.name.as_str())
        })
        .collect()
}

/// Reports the source properties that nothing handled.
pub(crate) fn leftovers(cx: &mut Ctx<'_>, at: &At, ext: &Map<String, Value>) {
    if ext.is_empty() {
        return;
    }
    let keys: Vec<String> = ext.keys().cloned().collect();
    cx.note(
        report::DROPPED,
        Class::Lossy,
        at,
        format!(
            "native properties are not carried: {}",
            describe(ext, &keys)
        ),
    );
}

fn convert_fields(cx: &mut Ctx<'_>, e: &Entity) -> Converted {
    let from = cx.source;
    let table_ext = ext_data(&e.extensions, from);
    let mut out = Converted {
        fields: Vec::new(),
        checks: Vec::new(),
        types: Vec::new(),
        changed: Vec::new(),
        ci: BTreeMap::new(),
        dropped: Vec::new(),
    };
    let pk_single: Option<databee_model::Id> = match &e.primary_key {
        Some(k) if k.fields.len() == 1 => Some(k.fields[0]),
        _ => None,
    };
    for (fi, f) in e.fields.iter().enumerate() {
        let at = cx.at_field(e, fi);
        let mut src = ext_data(&f.extensions, from);
        if let Some(c) = ci_collation(cx, e, f) {
            out.ci.insert(f.id, c);
        }
        let mut typed = match from {
            Dialect::Mysql => mysql_type(cx, e, f, &at, &mut src),
            Dialect::Mssql => mssql::field_type(cx, e, f, &at, &mut src),
            _ => sqlite_type(cx, e, f, &at, &mut src),
        };
        if typed.dropped {
            out.dropped.push(f.id);
            continue;
        }

        // Character set and collation.
        let charset = src.remove("charset");
        let collation = src.remove("collation");
        if let (Some(cs), Some(co)) = (
            charset.as_ref().and_then(Value::as_str),
            collation.as_ref().and_then(Value::as_str),
        ) {
            let table_co = table_ext.get("collation").and_then(Value::as_str);
            if from == Dialect::Mysql && table_co != Some(co) {
                cx.note(
                    report::DROPPED,
                    Class::Lossy,
                    &at,
                    format!("character set {cs} and collation {co} differ from the table and are not kept"),
                );
            }
        } else if from != Dialect::Mssql
            && let Some(co) = collation.as_ref().and_then(Value::as_str)
        {
            // SQLite: BINARY is the default, NOCASE and RTRIM are reported through ci/leftovers.
            if !co.eq_ignore_ascii_case("nocase") {
                cx.note(
                    report::DROPPED,
                    Class::Lossy,
                    &at,
                    format!("collation {co} is not kept"),
                );
            }
        }

        // Identity.
        let mssql_identity = src.remove("identity");
        let auto = src.remove("auto_increment") == Some(Value::Bool(true))
            || src.remove("autoincrement") == Some(Value::Bool(true))
            || mssql_identity.is_some();
        let identity_name = if mssql_identity.is_some() {
            "IDENTITY"
        } else if auto {
            "AUTO_INCREMENT"
        } else {
            "INTEGER PRIMARY KEY (rowid alias)"
        };
        let rowid_alias = from == Dialect::Sqlite
            && pk_single == Some(f.id)
            && matches!(f.ty, LogicalType::Int { bits: IntBits::B64 })
            && ext_data(&e.extensions, from).get("without_rowid") != Some(&Value::Bool(true));
        let mut pg = std::mem::take(&mut typed.ext);
        if from == Dialect::Mssql
            && let Some(co) = collation.as_ref().and_then(Value::as_str)
        {
            mssql::collation(cx, &at, co, &mut pg);
        }
        if auto || rowid_alias {
            if typed.integer {
                let kind = cx
                    .decide_field(e, f, |d| d.identity)
                    .unwrap_or(IdentityKind::ByDefault);
                pg.insert("identity".into(), json!(kind.as_str()));
                let mut counter = String::new();
                if let Some(id) = &mssql_identity {
                    let seed = id.get("seed").and_then(Value::as_i64).unwrap_or(1);
                    let step = id.get("increment").and_then(Value::as_i64).unwrap_or(1);
                    if seed != 1 {
                        pg.insert("identity_start".into(), json!(seed));
                    }
                    if step != 1 {
                        pg.insert("identity_increment".into(), json!(step));
                    }
                    counter = format!(" (START WITH {seed} INCREMENT BY {step})");
                }
                cx.note(
                    report::IDENTITY,
                    Class::Equivalent,
                    &at,
                    format!(
                        "{identity_name} becomes GENERATED {} AS IDENTITY{counter}; the counter of the source is not read, the sequence is set to the maximum value after the transfer",
                        if kind == IdentityKind::Always { "ALWAYS" } else { "BY DEFAULT" },
                    ),
                );
                cx.sequences.push(crate::ctx::SequenceSync {
                    entity: e.id,
                    field: f.id,
                    table: cx.table_name(e),
                    column: f.name.clone(),
                });
            } else if !typed.open {
                cx.note(
                    report::IDENTITY,
                    Class::Lossy,
                    &at,
                    format!("{identity_name} is not kept: an identity column must be smallint, integer or bigint"),
                );
            }
        }

        // Generated columns.
        let generated = src.remove("generated");
        let storage = src.remove("storage");
        let mut nullable = typed.nullable;
        let mut default = f.default.clone();
        if let Some(g) = generated.as_ref().and_then(Value::as_str) {
            let gat = at.aspect("generated");
            let virtual_src = storage.as_ref().and_then(Value::as_str) == Some("virtual");
            // SQL Server: a computed column that is not PERSISTED is a decision.
            let mut computed = None;
            let mut skip = false;
            if from == Dialect::Mssql && virtual_src {
                computed = cx.decide_field(e, f, |d| d.computed_column);
                match computed {
                    None => {
                        let c = cx.note(
                            report::GENERATED,
                            Class::Manual,
                            &gat,
                            "computed column is not PERSISTED: SQL Server computes it on read, PostgreSQL has stored generated columns only; the column is an ordinary column until the mapping decides",
                        );
                        c.decision = Some("computed_column");
                        c.options = vec!["stored", "drop"];
                        c.original = Some(g.to_owned());
                        nullable = true;
                        skip = true;
                    }
                    Some(ComputedColumn::Drop) => {
                        cx.note(
                            report::GENERATED,
                            Class::Lossy,
                            &gat,
                            "computed column becomes an ordinary column holding the values SQL Server computed at the transfer; the expression is not kept",
                        )
                        .decision = Some("computed_column");
                        skip = true;
                    }
                    Some(ComputedColumn::Stored) => {}
                }
            }
            if !skip {
                match resolve_expression(cx, &gat, g, false, &out.changed) {
                    Resolved::Done {
                        text,
                        exact,
                        decided,
                    } => {
                        pg.insert("generated".into(), json!(text));
                        let virtual_col = virtual_src && from != Dialect::Mssql;
                        let class = if virtual_col {
                            Class::Lossy
                        } else if exact && !decided && computed.is_none() {
                            Class::Exact
                        } else {
                            Class::Equivalent
                        };
                        let mut msg =
                            format!("generated column becomes GENERATED ALWAYS AS ({text}) STORED");
                        if virtual_col {
                            msg.push_str("; PostgreSQL has stored columns only, a virtual column is computed and stored");
                        }
                        let n = cx.note(report::GENERATED, class, &gat, msg);
                        if computed.is_some() {
                            n.decision = Some("computed_column");
                        } else if decided {
                            n.decision = Some("expressions");
                        }
                    }
                    Resolved::Dropped => {
                        cx.note(report::GENERATED, Class::Lossy, &gat, "generated expression left out as the mapping says; the column is an ordinary column").decision = Some("expressions");
                    }
                    Resolved::Open(reason) => {
                        let n = cx.note(
                        report::GENERATED,
                        Class::Manual,
                        &gat,
                        format!("generated expression cannot be translated ({reason}); the column is an ordinary column until the mapping translates it"),
                    );
                        n.original = Some(g.to_owned());
                        n.decision = Some("expressions");
                        nullable = true;
                    }
                }
            }
            default = None;
        }

        // Default.
        if let (Some(d), None) = (&f.default, generated.as_ref()) {
            default = convert_default(cx, e, f, &at, d, &mut typed, &mut nullable);
        }
        if let Some(on_update) = src.remove("on_update") {
            cx.note(
                report::DROPPED,
                Class::Lossy,
                &at,
                format!(
                    "ON UPDATE {} has no counterpart; keep the value current with a trigger",
                    on_update.as_str().unwrap_or("")
                ),
            );
        }
        if src.remove("invisible") == Some(Value::Bool(true)) {
            cx.note(
                report::DROPPED,
                Class::Lossy,
                &at,
                "INVISIBLE column becomes an ordinary column",
            );
        }
        src.remove("values");
        if from == Dialect::Mssql {
            mssql::leftovers(cx, &at, &mut src);
        }
        leftovers(cx, &at, &src);

        if typed.changed_semantics {
            out.changed.push(f.name.clone());
        }
        if typed.dates
            && !typed
                .rules
                .iter()
                .any(|r| matches!(r, ValueRule::ZeroDate(_)))
        {
            // The column may hold zero dates whatever its default is: the decision of the
            // mapping applies to the data, too.
            let action = match cx.decide_field(e, f, |d| d.zero_date) {
                Some(ZeroDate::Null) => Some(ZeroDateAction::Null),
                Some(ZeroDate::Error) => Some(ZeroDateAction::Error),
                Some(ZeroDate::Replace) => cx
                    .decide_field(e, f, |d| d.zero_date_replacement.clone())
                    .map(|value| ZeroDateAction::Replace { value }),
                None => None,
            };
            if let Some(action) = action {
                typed.rules.insert(0, ValueRule::ZeroDate(action));
            }
        }
        cx.rules_for(e, f, typed.rules.clone());
        if let Some(t) = typed.new_type.take() {
            out.types.push(t);
        }
        if let Some(c) = typed.check.take() {
            out.checks.push(c);
        }

        let mut nf = f.clone();
        nf.ty = typed.ty.clone();
        nf.nullable = nullable;
        nf.default = default;
        nf.extensions = ext_of(Dialect::Postgres, pg);
        out.fields.push(nf);
    }
    out
}

fn convert_default(
    cx: &mut Ctx<'_>,
    e: &Entity,
    f: &Field,
    at: &At,
    d: &Expr,
    typed: &mut Typed,
    nullable: &mut bool,
) -> Option<Expr> {
    let mut text = expr_text(d).trim().to_owned();
    if cx.source == Dialect::Mssql {
        text = mssql::default_text(&text);
    }
    if text.eq_ignore_ascii_case("null") {
        return None;
    }
    let dat = at.aspect("default");
    let literal = text
        .strip_prefix('\'')
        .and_then(|t| t.strip_suffix('\''))
        .map(|t| t.replace("''", "'"));

    if typed.dates
        && let Some(inner) = &literal
        && is_zero_date(inner)
    {
        let action = cx.decide_field(e, f, |d| d.zero_date);
        let replacement = cx.decide_field(e, f, |d| d.zero_date_replacement.clone());
        return zero_date_default(cx, e, f, &dat, action, replacement, typed, nullable, &text);
    }
    if typed.set_array
        && let Some(inner) = &literal
    {
        let arr = ValueRule::SetToArray.apply(Some(inner)).ok()??;
        cx.note(
            report::DEFAULT,
            Class::Equivalent,
            &dat,
            format!("default {text} becomes {}", quote_literal(&arr)),
        );
        return Some(Expr::new(quote_literal(&arr)));
    }
    if literal.is_some() && !typed.bool_column {
        return Some(Expr::new(text));
    }
    match resolve_expression(cx, &dat, &text, typed.bool_column, &[]) {
        Resolved::Done {
            text: out,
            exact,
            decided,
        } => {
            if !exact || decided {
                let n = cx.note(
                    report::DEFAULT,
                    Class::Equivalent,
                    &dat,
                    format!("default {text} becomes {out}"),
                );
                if decided {
                    n.decision = Some("expressions");
                }
            }
            Some(Expr::new(out))
        }
        Resolved::Dropped => {
            cx.note(
                report::DEFAULT,
                Class::Lossy,
                &dat,
                "default left out as the mapping says",
            )
            .decision = Some("expressions");
            None
        }
        Resolved::Open(reason) => {
            let n = cx.note(
                report::EXPRESSION,
                Class::Manual,
                &dat,
                format!("default cannot be translated ({reason}); it is left out until the mapping gives its translation"),
            );
            n.original = Some(text);
            n.decision = Some("expressions");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn zero_date_default(
    cx: &mut Ctx<'_>,
    _e: &Entity,
    _f: &Field,
    at: &At,
    action: Option<ZeroDate>,
    replacement: Option<String>,
    typed: &mut Typed,
    nullable: &mut bool,
    text: &str,
) -> Option<Expr> {
    match action {
        Some(ZeroDate::Null) => {
            *nullable = true;
            typed.rules.push(ValueRule::ZeroDate(ZeroDateAction::Null));
            cx.note(
                report::ZERO_DATE,
                Class::Lossy,
                at,
                format!("default {text} is left out and the column becomes nullable; zero dates become NULL"),
            )
            .decision = Some("zero_date");
            None
        }
        Some(ZeroDate::Error) => {
            typed.rules.push(ValueRule::ZeroDate(ZeroDateAction::Error));
            cx.note(
                report::ZERO_DATE,
                Class::Lossy,
                at,
                format!("default {text} is left out; the transfer stops at a zero date"),
            )
            .decision = Some("zero_date");
            None
        }
        Some(ZeroDate::Replace) => match replacement {
            Some(r) => {
                typed
                    .rules
                    .push(ValueRule::ZeroDate(ZeroDateAction::Replace {
                        value: r.clone(),
                    }));
                cx.note(
                    report::ZERO_DATE,
                    Class::Lossy,
                    at,
                    format!("default {text} and zero dates become {r}"),
                )
                .decision = Some("zero_date");
                Some(Expr::new(quote_literal(&r)))
            }
            None => {
                typed.open = true;
                let c = cx.note(
                    report::ZERO_DATE,
                    Class::Manual,
                    at,
                    "zero_date = \"replace\" needs zero_date_replacement",
                );
                c.decision = Some("zero_date_replacement");
                c.options = vec!["a date, e.g. 1970-01-01"];
                None
            }
        },
        None => {
            typed.open = true;
            let c = cx.note(
                report::ZERO_DATE,
                Class::Manual,
                at,
                format!("default {text} is a zero date, which PostgreSQL does not accept; the default is left out until the mapping decides"),
            );
            c.decision = Some("zero_date");
            c.options = vec!["null", "error", "replace"];
            None
        }
    }
}

/// Sets `key` in the `postgres` extension of the converted columns that match `of`.
fn set_pg_key(out: &mut [Field], of: &[&Field], key: &str, value: Value) {
    for f in out.iter_mut().filter(|f| of.iter().any(|o| o.id == f.id)) {
        let mut data = ext_data(&f.extensions, Dialect::Postgres);
        data.insert(key.to_owned(), value.clone());
        f.extensions = ext_of(Dialect::Postgres, data);
    }
}

enum CiOutcome {
    Keep,
    LowerIndex(Vec<IndexPart>),
}

/// Decides a unique key or unique index over case-insensitive columns.
#[allow(clippy::too_many_arguments)]
fn ci_unique(
    cx: &mut Ctx<'_>,
    e: &Entity,
    out_fields: &mut [Field],
    at: &At,
    fields: &[databee_model::Id],
    ci: &BTreeMap<databee_model::Id, String>,
    name: &str,
    what: &str,
) -> CiOutcome {
    let ci_fields: Vec<&Field> = fields
        .iter()
        .filter(|id| ci.contains_key(id))
        .filter_map(|id| e.fields.iter().find(|f| f.id == *id))
        .collect();
    if ci_fields.is_empty() {
        return CiOutcome::Keep;
    }
    let choices: Vec<Option<CaseInsensitiveUnique>> = ci_fields
        .iter()
        .map(|f| cx.decide_field(e, f, |d| d.case_insensitive_unique))
        .collect();
    let names: Vec<&str> = ci_fields.iter().map(|f| f.name.as_str()).collect();
    let collation = ci[&ci_fields[0].id].clone();
    let first = choices[0];
    if choices.iter().any(|c| *c != first) {
        let n = cx.note(
            report::CASE_INSENSITIVE_UNIQUE,
            Class::Manual,
            at,
            format!("the columns of {what} {name} have different decisions for case-insensitive uniqueness; decide them alike"),
        );
        n.decision = Some("case_insensitive_unique");
        return CiOutcome::Keep;
    }
    match first {
        Some(CaseInsensitiveUnique::Citext) => {
            cx.pg_extensions.insert("citext".into());
            set_pg_key(out_fields, &ci_fields, "type", json!("citext"));
            cx.note(
                report::CASE_INSENSITIVE_UNIQUE,
                Class::Equivalent,
                at,
                format!(
                    "{what} {name}: {} becomes citext, so the key stays case-insensitive",
                    columns_text(&names)
                ),
            )
            .decision = Some("case_insensitive_unique");
            CiOutcome::Keep
        }
        Some(CaseInsensitiveUnique::IcuCollation) => {
            cx.pg_collations
                .insert("databee_ci".to_owned(), "und-u-ks-level2".to_owned());
            set_pg_key(out_fields, &ci_fields, "collation", json!("databee_ci"));
            cx.note(
                report::CASE_INSENSITIVE_UNIQUE,
                Class::Equivalent,
                at,
                format!("{what} {name}: {} gets the non-deterministic ICU collation databee_ci, so the key stays case-insensitive", columns_text(&names)),
            )
            .decision = Some("case_insensitive_unique");
            CiOutcome::Keep
        }
        Some(CaseInsensitiveUnique::LowerIndex) => {
            let parts: Vec<IndexPart> = fields
                .iter()
                .map(|id| {
                    let f = e.fields.iter().find(|f| f.id == *id).expect("key field");
                    if ci.contains_key(id) {
                        IndexPart::Expr(Expr::new(format!("lower({})", simple_name(&f.name))))
                    } else {
                        IndexPart::Field(*id)
                    }
                })
                .collect();
            cx.note(
                report::CASE_INSENSITIVE_UNIQUE,
                Class::Equivalent,
                at,
                format!("{what} {name} becomes a unique index on lower({}); queries must compare lower(column) to use it", names.join("), lower(")),
            )
            .decision = Some("case_insensitive_unique");
            CiOutcome::LowerIndex(parts)
        }
        Some(CaseInsensitiveUnique::Ignore) => {
            cx.note(
                report::CASE_INSENSITIVE_UNIQUE,
                Class::Lossy,
                at,
                format!("{what} {name} is case-sensitive in the target: values that differ only in case are distinct now"),
            )
            .decision = Some("case_insensitive_unique");
            CiOutcome::Keep
        }
        None => {
            let c = cx.note(
                report::CASE_INSENSITIVE_UNIQUE,
                Class::Manual,
                at,
                format!("{what} {name} is unique over the case-insensitive collation {collation}: values that differ only in case are duplicates in the source and distinct in PostgreSQL (conflict); the key is kept case-sensitive until the mapping decides"),
            );
            c.decision = Some("case_insensitive_unique");
            c.options = vec!["citext", "lower_index", "icu_collation", "ignore"];
            CiOutcome::Keep
        }
    }
}

fn convert_index(
    cx: &mut Ctx<'_>,
    e: &Entity,
    out_fields: &mut [Field],
    ix: &Index,
    at: &At,
    ci: &BTreeMap<databee_model::Id, String>,
    changed: &[String],
) -> Option<Index> {
    let from = cx.source;
    let mut src = ext_data(&ix.extensions, from);
    let method = src
        .remove("method")
        .and_then(|m| m.as_str().map(str::to_ascii_uppercase))
        .unwrap_or_default();
    let parts_ext: Vec<Value> = src
        .remove("parts")
        .and_then(|p| p.as_array().cloned())
        .unwrap_or_default();
    let visible = src.remove("visible");
    src.remove("comment");
    let clustered = src.remove("clustered");
    let include = src.remove("include");
    let field_ids: Vec<databee_model::Id> = ix
        .parts
        .iter()
        .filter_map(|p| match p {
            IndexPart::Field(id) => Some(*id),
            IndexPart::Expr(_) => None,
        })
        .collect();
    let first_field = field_ids
        .first()
        .and_then(|id| e.fields.iter().find(|f| f.id == *id));

    let mut out = ix.clone();
    out.extensions = Extensions::default();
    let mut pg = Map::new();

    let fulltext = method == "FULLTEXT";
    let spatial = method == "SPATIAL";
    if fulltext {
        let choice = first_field.and_then(|f| cx.decide_field(e, f, |d| d.fulltext));
        match choice {
            Some(Fulltext::Drop) => {
                cx.note(
                    report::FULLTEXT,
                    Class::Lossy,
                    at,
                    "FULLTEXT index is left out",
                )
                .decision = Some("fulltext");
                return None;
            }
            Some(Fulltext::Tsvector) => {
                let config = first_field
                    .and_then(|f| cx.decide_field(e, f, |d| d.fulltext_config.clone()))
                    .unwrap_or_else(|| "simple".to_owned());
                let cols: Vec<String> = field_ids
                    .iter()
                    .filter_map(|id| e.fields.iter().find(|f| f.id == *id))
                    .map(|f| format!("coalesce({}, '')", simple_name(&f.name)))
                    .collect();
                let doc = cols.join(" || ' ' || ");
                out.parts = vec![IndexPart::Expr(Expr::new(format!(
                    "to_tsvector({}, {doc})",
                    quote_literal(&config)
                )))];
                pg.insert("method".into(), json!("gin"));
                out.extensions = ext_of(Dialect::Postgres, pg);
                cx.note(
                    report::FULLTEXT,
                    Class::Lossy,
                    at,
                    format!("FULLTEXT index becomes a GIN index over to_tsvector('{config}', ...); queries MATCH ... AGAINST must be rewritten to use @@"),
                )
                .decision = Some("fulltext");
                return Some(out);
            }
            None => {
                let c = cx.note(
                    report::FULLTEXT,
                    Class::Manual,
                    at,
                    "FULLTEXT search has no direct counterpart (tsvector with a GIN index); the index is left out until the mapping decides",
                );
                c.decision = Some("fulltext");
                c.options = vec!["tsvector", "drop"];
                return None;
            }
        }
    }
    if spatial {
        let choice = first_field.and_then(|f| cx.decide_field(e, f, |d| d.spatial));
        match choice {
            Some(Spatial::Postgis) => {
                cx.pg_extensions.insert("postgis".into());
                pg.insert("method".into(), json!("gist"));
                out.extensions = ext_of(Dialect::Postgres, pg);
                cx.note(
                    report::SPATIAL,
                    Class::Equivalent,
                    at,
                    "SPATIAL index becomes a GiST index",
                )
                .decision = Some("spatial");
                return Some(out);
            }
            Some(Spatial::Text) => {
                cx.note(
                    report::SPATIAL,
                    Class::Lossy,
                    at,
                    "SPATIAL index is left out (the column is text)",
                )
                .decision = Some("spatial");
                return None;
            }
            None => {
                let c = cx.note(
                    report::SPATIAL,
                    Class::Manual,
                    at,
                    "SPATIAL index needs PostGIS (GiST index) in the target; the index is left out until the mapping decides",
                );
                c.decision = Some("spatial");
                c.options = vec!["postgis", "text"];
                return None;
            }
        }
    }

    // Parts: expressions, prefix lengths and directions.
    let mut dirs: Vec<Value> = Vec::new();
    let mut any_desc = false;
    let mut new_parts: Vec<IndexPart> = Vec::new();
    let mut prefix_notes: Vec<String> = Vec::new();
    let mut prefix_open = false;
    for (n, part) in ix.parts.iter().enumerate() {
        let pe = parts_ext.get(n);
        let desc = pe.and_then(|p| p.get("desc")).and_then(Value::as_bool) == Some(true);
        let prefix = pe.and_then(|p| p.get("prefix")).and_then(Value::as_u64);
        any_desc |= desc;
        dirs.push(if desc {
            json!({"desc": true})
        } else {
            json!({})
        });
        match part {
            IndexPart::Field(id) => {
                let f = e.fields.iter().find(|f| f.id == *id).expect("index field");
                match prefix {
                    Some(len) => {
                        let choice = cx.decide_field(e, f, |d| d.prefix_index);
                        match choice {
                            Some(PrefixIndex::Full) => {
                                new_parts.push(part.clone());
                                prefix_notes
                                    .push(format!("{}({len}) indexes the whole column", f.name));
                            }
                            Some(PrefixIndex::Expression) => {
                                let func = if matches!(f.ty, LogicalType::Bytes) {
                                    format!("substring({} from 1 for {len})", simple_name(&f.name))
                                } else {
                                    format!("left({}, {len})", simple_name(&f.name))
                                };
                                new_parts.push(IndexPart::Expr(Expr::new(func.clone())));
                                prefix_notes.push(format!("{}({len}) becomes {func}", f.name));
                            }
                            None => {
                                prefix_open = true;
                                new_parts.push(part.clone());
                            }
                        }
                    }
                    None => new_parts.push(part.clone()),
                }
            }
            IndexPart::Expr(x) => {
                let pat = at.aspect(&format!("part{}", n + 1));
                match resolve_expression(cx, &pat, expr_text(x), false, changed) {
                    Resolved::Done {
                        text,
                        exact,
                        decided,
                    } => {
                        if !exact || decided {
                            let note = cx.note(
                                report::INDEX,
                                Class::Equivalent,
                                &pat,
                                format!("index expression becomes {text}"),
                            );
                            if decided {
                                note.decision = Some("expressions");
                            }
                        }
                        new_parts.push(IndexPart::Expr(Expr::new(text)));
                    }
                    Resolved::Dropped | Resolved::Open(_) => {
                        let reason =
                            match resolve_expression(cx, &pat, expr_text(x), false, changed) {
                                Resolved::Open(r) => r,
                                _ => "left out as the mapping says".to_owned(),
                            };
                        let n2 = cx.note(
                            report::EXPRESSION,
                            Class::Manual,
                            &pat,
                            format!("index expression cannot be translated ({reason}); the index is left out until the mapping gives its translation"),
                        );
                        n2.original = Some(expr_text(x).to_owned());
                        n2.decision = Some("expressions");
                        return None;
                    }
                }
            }
        }
    }
    if prefix_open {
        let prefixed: Vec<String> = ix
            .parts
            .iter()
            .enumerate()
            .filter(|(n, _)| parts_ext.get(*n).and_then(|p| p.get("prefix")).is_some())
            .filter_map(|(_, p)| match p {
                IndexPart::Field(id) => e
                    .fields
                    .iter()
                    .find(|f| f.id == *id)
                    .map(|f| f.name.clone()),
                IndexPart::Expr(_) => None,
            })
            .collect();
        let c = cx.note(
            report::PREFIX_INDEX,
            Class::Manual,
            at,
            format!(
                "index with a prefix length on {}: PostgreSQL indexes whole values; the whole column is the placeholder{}",
                prefixed.join(", "),
                if ix.unique { " (a unique prefix index is stricter than a unique index on the column)" } else { "" }
            ),
        );
        c.decision = Some("prefix_index");
        c.options = vec!["full", "expression"];
    } else if !prefix_notes.is_empty() {
        let full = prefix_notes.iter().any(|n| n.contains("whole column"));
        let class = if full && ix.unique {
            Class::Lossy
        } else {
            Class::Equivalent
        };
        cx.note(
            report::PREFIX_INDEX,
            class,
            at,
            format!(
                "{}{}",
                prefix_notes.join("; "),
                if full && ix.unique {
                    "; a unique index on the whole column is looser than the prefix key"
                } else {
                    ""
                }
            ),
        )
        .decision = Some("prefix_index");
    }
    out.parts = new_parts;
    if any_desc {
        pg.insert("parts".into(), Value::Array(dirs));
    }

    // Predicate (SQLite).
    if let Some(p) = &ix.predicate {
        let pat = at.aspect("predicate");
        match resolve_expression(cx, &pat, expr_text(p), false, changed) {
            Resolved::Done {
                text,
                exact,
                decided,
            } => {
                if !exact || decided {
                    cx.note(
                        report::INDEX,
                        Class::Equivalent,
                        &pat,
                        format!("index predicate becomes {text}"),
                    );
                }
                out.predicate = Some(Expr::new(text));
            }
            _ => {
                let n = cx.note(
                    report::EXPRESSION,
                    Class::Manual,
                    &pat,
                    "index predicate cannot be translated; the index is left out until the mapping gives its translation",
                );
                n.original = Some(expr_text(p).to_owned());
                n.decision = Some("expressions");
                return None;
            }
        }
    }

    // Case-insensitive unique index.
    if ix.unique {
        match ci_unique(
            cx,
            e,
            out_fields,
            at,
            &field_ids,
            ci,
            &ix.name,
            "unique index",
        ) {
            CiOutcome::Keep => {}
            CiOutcome::LowerIndex(_) => {
                out.parts = ix
                    .parts
                    .iter()
                    .zip(&out.parts)
                    .map(|(orig, now)| match orig {
                        IndexPart::Field(id) if ci.contains_key(id) => {
                            let f = e.fields.iter().find(|f| f.id == *id).expect("field");
                            IndexPart::Expr(Expr::new(format!("lower({})", simple_name(&f.name))))
                        }
                        _ => now.clone(),
                    })
                    .collect();
            }
        }
    }

    if method == "HASH" {
        cx.note(
            report::INDEX,
            Class::Equivalent,
            at,
            "HASH index becomes a B-tree index (InnoDB hash indexes are B-trees too)",
        );
    }
    if clustered == Some(Value::Bool(true)) {
        cx.note(
            report::INDEX,
            Class::Equivalent,
            at,
            "clustered index becomes an ordinary index; PostgreSQL has no clustered index (CLUSTER orders the table once and is not kept up to date)",
        );
    }
    if let Some(names) = include.as_ref().and_then(Value::as_array) {
        let quoted: Vec<Value> = names
            .iter()
            .filter_map(Value::as_str)
            .map(|n| json!(simple_name(n)))
            .collect();
        if !quoted.is_empty() {
            pg.insert("include".into(), Value::Array(quoted));
        }
    }
    if from == Dialect::Mssql && ix.unique {
        mssql::unique_notes(
            cx,
            e,
            at,
            &field_ids,
            &Map::new(),
            &ix.name,
            ix.predicate.is_some(),
        );
    }
    if visible == Some(Value::Bool(false)) {
        cx.note(
            report::INDEX,
            Class::Lossy,
            at,
            "INVISIBLE index becomes an ordinary, visible index",
        );
    }
    if any_desc {
        cx.note(
            report::INDEX,
            Class::Equivalent,
            at,
            "descending parts are kept",
        );
    }
    // SQLite part collations.
    let sqlite_collations: Vec<String> = parts_ext
        .iter()
        .filter_map(|p| {
            p.get("collation")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    if !sqlite_collations.is_empty() {
        cx.note(
            report::DROPPED,
            Class::Lossy,
            at,
            format!(
                "index part collation {} is not kept",
                sqlite_collations.join(", ")
            ),
        );
    }
    leftovers(cx, at, &src);
    out.extensions = ext_of(Dialect::Postgres, pg);
    Some(out)
}

/// Shortens `name` to the PostgreSQL limit, keeping it unique with a hash suffix.
pub(crate) fn fit_name(name: &str) -> String {
    if name.len() <= MAX_NAME {
        return name.to_owned();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(name.as_bytes());
    let suffix: String = digest.iter().take(3).map(|b| format!("{b:02x}")).collect();
    let mut cut = MAX_NAME - 7;
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}_{suffix}", &name[..cut])
}

/// Types of foreign key columns must stay compatible after the column decisions.
fn foreign_key_types(cx: &mut Ctx<'_>, target: &Project) {
    let by_id: BTreeMap<_, _> = target.entities.iter().map(|e| (e.id, e)).collect();
    let src_by_id: BTreeMap<_, _> = cx.src.entities.iter().map(|e| (e.id, e)).collect();
    for e in &target.entities {
        for (i, fk) in e.foreign_keys.iter().enumerate() {
            let Some(t) = by_id.get(&fk.target_entity) else {
                continue;
            };
            for (a, b) in fk.fields.iter().zip(&fk.target_fields) {
                let (Some(fa), Some(fb)) = (
                    e.fields.iter().find(|f| f.id == *a),
                    t.fields.iter().find(|f| f.id == *b),
                ) else {
                    continue;
                };
                if type_family(fa) != type_family(fb) {
                    let se = src_by_id[&e.id];
                    let at = cx.at_foreign_key(se, i);
                    let c = cx.note(
                        report::FOREIGN_KEY,
                        Class::Manual,
                        &at,
                        format!(
                            "column {} and the referenced column {}.{} have different types after the conversion ({} and {}); PostgreSQL refuses the key. Give both columns the same decisions",
                            fa.name,
                            t.name,
                            fb.name,
                            type_family(fa),
                            type_family(fb)
                        ),
                    );
                    c.decision = Some("bigint_unsigned");
                }
            }
        }
    }
}

fn type_family(f: &Field) -> String {
    let custom = ext_data(&f.extensions, Dialect::Postgres)
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match &f.ty {
        LogicalType::Int { .. } => "integer".into(),
        LogicalType::Text { .. } => custom
            .filter(|t| t == "citext")
            .unwrap_or_else(|| "text".into()),
        LogicalType::Decimal { .. } => "numeric".into(),
        LogicalType::Enum { type_id } => format!("enum {type_id}"),
        other => custom.unwrap_or_else(|| {
            serde_json::to_value(other)
                .ok()
                .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default()
        }),
    }
}

/// Index and unique key names are unique per schema in PostgreSQL (MySQL: per table) and
/// at most 63 bytes long.
fn unique_names(cx: &mut Ctx<'_>, target: &mut Project) {
    let mut used: BTreeMap<databee_model::Id, BTreeSet<String>> = BTreeMap::new();
    for e in &target.entities {
        used.entry(e.namespace).or_default().insert(e.name.clone());
    }
    let order: Vec<usize> = (0..target.entities.len()).collect();
    for ei in order {
        let ns = target.entities[ei].namespace;
        let table = target.entities[ei].name.clone();
        let table_id = target.entities[ei].id;
        let src_entity = cx.src.entities.iter().find(|e| e.id == table_id);
        let mut rename = |cx: &mut Ctx<'_>, name: &str, what: &str, at: At| -> String {
            let set = used.entry(ns).or_default();
            let mut candidate = fit_name(name);
            if set.contains(&candidate) {
                let mut base = fit_name(&format!("{table}_{name}"));
                let mut n = 2;
                while set.contains(&base) {
                    base = fit_name(&format!("{table}_{name}_{n}"));
                    n += 1;
                }
                candidate = base;
            }
            set.insert(candidate.clone());
            if candidate != name {
                cx.note(
                    report::RENAMED,
                    Class::Equivalent,
                    &at,
                    format!(
                        "{what} {name} is renamed to {candidate}: {}",
                        if name.len() > MAX_NAME {
                            "PostgreSQL names are at most 63 bytes long"
                        } else {
                            "PostgreSQL index names are unique per schema"
                        }
                    ),
                );
            }
            candidate
        };
        let mut keys = std::mem::take(&mut target.entities[ei].unique_keys);
        keys.sort_by(|a, b| a.name.cmp(&b.name));
        for k in &mut keys {
            if let (Some(name), Some(se)) = (k.name.clone(), src_entity) {
                let si = se
                    .unique_keys
                    .iter()
                    .position(|s| s.id == k.id)
                    .unwrap_or(0);
                let at = cx.at_unique(se, si);
                k.name = Some(rename(cx, &name, "unique key", at));
            }
        }
        target.entities[ei].unique_keys = keys;
        let mut idx = std::mem::take(&mut target.entities[ei].indexes);
        idx.sort_by(|a, b| a.name.cmp(&b.name));
        for k in &mut idx {
            let name = k.name.clone();
            if let Some(se) = src_entity {
                let at = se
                    .indexes
                    .iter()
                    .position(|s| s.id == k.id)
                    .map(|i| cx.at_index(se, i))
                    .or_else(|| {
                        se.unique_keys
                            .iter()
                            .position(|s| s.id == k.id)
                            .map(|i| cx.at_unique(se, i))
                    })
                    .unwrap_or_else(|| cx.at_table(se));
                k.name = rename(cx, &name, "index", at);
            }
        }
        target.entities[ei].indexes = idx;
        // Check and foreign key names: unique per table, only the length matters.
        for c in &mut target.entities[ei].checks {
            c.name = fit_name(&c.name);
        }
        for f in &mut target.entities[ei].foreign_keys {
            f.name = fit_name(&f.name);
        }
    }
}
