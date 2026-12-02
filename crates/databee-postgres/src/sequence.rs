//! Sequences owned by a column (`serial`, `bigserial`, `smallserial`, `OWNED BY`) as they
//! are kept in the `postgres` extension of the field, under `sequence`:
//!
//! ```json
//! {"schema": "public", "name": "t_id_seq", "as": "integer", "start": 100, "cache": 5}
//! ```
//!
//! `schema`, `name` and `as` (`smallint`, `integer`, `bigint`) are always present; `start`,
//! `increment`, `min`, `max`, `cache` and `cycle` only if they differ from the PostgreSQL
//! default for that type and increment.

use databee_model::Field;
use serde_json::{Map, Value, json};

use crate::ddl::{pg, quote};

/// The parameters of a sequence as read from the catalog.
pub(crate) struct Catalog<'a> {
    pub schema: &'a str,
    pub name: &'a str,
    pub ty: &'a str,
    pub start: i64,
    pub increment: i64,
    pub min: i64,
    pub max: i64,
    pub cache: i64,
    pub cycle: bool,
}

fn type_range(ty: &str) -> (i64, i64) {
    match ty {
        "smallint" => (i64::from(i16::MIN), i64::from(i16::MAX)),
        "integer" => (i64::from(i32::MIN), i64::from(i32::MAX)),
        _ => (i64::MIN, i64::MAX),
    }
}

/// `(min, max)` PostgreSQL picks when the clauses are left out.
fn defaults(ty: &str, increment: i64) -> (i64, i64) {
    let (lo, hi) = type_range(ty);
    if increment > 0 { (1, hi) } else { (lo, -1) }
}

/// The extension value for a catalog sequence; only non-default parameters are kept.
pub(crate) fn to_value(c: &Catalog<'_>) -> Value {
    let mut m = Map::new();
    m.insert("schema".into(), json!(c.schema));
    m.insert("name".into(), json!(c.name));
    m.insert("as".into(), json!(c.ty));
    let (min, max) = defaults(c.ty, c.increment);
    // The default start is the minimum (ascending) or maximum (descending) value.
    let start_default = if c.increment > 0 { c.min } else { c.max };
    if c.start != start_default {
        m.insert("start".into(), json!(c.start));
    }
    if c.increment != 1 {
        m.insert("increment".into(), json!(c.increment));
    }
    if c.min != min {
        m.insert("min".into(), json!(c.min));
    }
    if c.max != max {
        m.insert("max".into(), json!(c.max));
    }
    if c.cache != 1 {
        m.insert("cache".into(), json!(c.cache));
    }
    if c.cycle {
        m.insert("cycle".into(), json!(true));
    }
    Value::Object(m)
}

/// The owned sequence of a field, if it has one.
pub(crate) fn owned(f: &Field) -> Option<&Value> {
    pg(&f.extensions)?.get("sequence").filter(|v| v.is_object())
}

fn text<'a>(seq: &'a Value, key: &str) -> &'a str {
    seq.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `schema.name` of the sequence a field owns, unquoted.
pub fn owned_sequence_name(f: &Field) -> Option<String> {
    owned(f).map(|s| format!("{}.{}", text(s, "schema"), text(s, "name")))
}

/// `"schema"."name"`.
pub(crate) fn qualified(seq: &Value) -> String {
    format!(
        "{}.{}",
        quote(text(seq, "schema")),
        quote(text(seq, "name"))
    )
}

/// `CREATE SEQUENCE` with the stored parameters; the bigint type and every default are left out.
pub(crate) fn create_sql(seq: &Value) -> String {
    let mut sql = format!("CREATE SEQUENCE {}", qualified(seq));
    let ty = seq.get("as").and_then(Value::as_str).unwrap_or("bigint");
    if ty != "bigint" {
        sql.push_str(&format!(" AS {ty}"));
    }
    let num = |key: &str| seq.get(key).and_then(Value::as_i64);
    if let Some(v) = num("increment") {
        sql.push_str(&format!(" INCREMENT BY {v}"));
    }
    if let Some(v) = num("min") {
        sql.push_str(&format!(" MINVALUE {v}"));
    }
    if let Some(v) = num("max") {
        sql.push_str(&format!(" MAXVALUE {v}"));
    }
    if let Some(v) = num("start") {
        sql.push_str(&format!(" START WITH {v}"));
    }
    if let Some(v) = num("cache") {
        sql.push_str(&format!(" CACHE {v}"));
    }
    if seq.get("cycle").and_then(Value::as_bool) == Some(true) {
        sql.push_str(" CYCLE");
    }
    sql
}

/// `ALTER SEQUENCE … OWNED BY table.column`; `table` is the quoted qualified table name.
pub(crate) fn owned_by_sql(seq: &Value, table: &str, f: &Field) -> String {
    format!(
        "ALTER SEQUENCE {} OWNED BY {table}.{}",
        qualified(seq),
        quote(&f.name)
    )
}

/// Name `nextval('…')` refers to, as written: `nextval('s.n'::regclass)` gives `s.n`.
/// Quotes around parts are removed. `None` if the expression is not a plain `nextval` call.
pub fn nextval_target(expr: &str) -> Option<String> {
    let rest = expr.trim().strip_prefix("nextval(")?;
    let rest = rest.strip_prefix('\'')?;
    let end = rest.find('\'')?;
    let name = &rest[..end];
    let tail = rest[end + 1..].trim_start();
    if !(tail == ")" || tail.starts_with("::regclass")) {
        return None;
    }
    Some(name.replace('"', ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat<'a>(ty: &'a str, start: i64, increment: i64, min: i64, max: i64) -> Catalog<'a> {
        Catalog {
            schema: "public",
            name: "s",
            ty,
            start,
            increment,
            min,
            max,
            cache: 1,
            cycle: false,
        }
    }

    #[test]
    fn serial_defaults_are_not_stored() {
        let v = to_value(&cat("integer", 1, 1, 1, i64::from(i32::MAX)));
        assert_eq!(v, json!({"schema": "public", "name": "s", "as": "integer"}));
        assert_eq!(
            create_sql(&v),
            "CREATE SEQUENCE \"public\".\"s\" AS integer"
        );
    }

    #[test]
    fn custom_parameters_roundtrip_into_sql() {
        let mut c = cat("bigint", 100, 5, 10, 1000);
        c.cache = 3;
        c.cycle = true;
        let v = to_value(&c);
        assert_eq!(
            create_sql(&v),
            "CREATE SEQUENCE \"public\".\"s\" INCREMENT BY 5 MINVALUE 10 MAXVALUE 1000 START WITH 100 CACHE 3 CYCLE"
        );
    }

    #[test]
    fn descending_defaults() {
        let v = to_value(&cat("bigint", -1, -1, i64::MIN, -1));
        assert_eq!(v["increment"], -1);
        assert!(v.get("start").is_none() && v.get("min").is_none() && v.get("max").is_none());
    }

    #[test]
    fn nextval_targets() {
        assert_eq!(
            nextval_target("nextval('t_id_seq'::regclass)").as_deref(),
            Some("t_id_seq")
        );
        assert_eq!(
            nextval_target("nextval('\"app\".\"t_seq\"'::regclass)").as_deref(),
            Some("app.t_seq")
        );
        assert_eq!(nextval_target("now()"), None);
    }
}
