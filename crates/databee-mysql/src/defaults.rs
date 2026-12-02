//! Column defaults as the DDL needs them. Pure.
//!
//! MySQL prints a literal default without quotes (`DE`) and an expression default with the
//! flag `DEFAULT_GENERATED`; MariaDB prints SQL (`'DE'`, `current_timestamp()`). The model
//! stores the text that follows `DEFAULT` in a `CREATE TABLE`.

use crate::Flavor;

/// MySQL 8 reports check clauses, generation expressions and expression defaults in
/// `information_schema` with one more layer of escapes than `SHOW CREATE TABLE`
/// (`_utf8mb4\'a\'` for `_utf8mb4'a'`); the server does not accept that form back.
/// Removes the layer: `\'` becomes `'` and `\\` becomes `\`, other escapes stay.
pub fn unescape_mysql8_expr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some('\'' | '\\')) {
            out.push(chars.next().expect("peeked"));
        } else {
            out.push(c);
        }
    }
    out
}

/// `CURRENT_TIMESTAMP`, `now()`, `CURRENT_TIMESTAMP(6)` and their synonyms need no parentheses.
pub fn is_timestamp_function(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let (name, rest) = match lower.find('(') {
        Some(i) => (&lower[..i], &lower[i..]),
        None => (lower.as_str(), ""),
    };
    let known = matches!(
        name.trim(),
        "current_timestamp" | "now" | "localtime" | "localtimestamp"
    );
    let args_ok = rest.is_empty()
        || (rest.starts_with('(')
            && rest.ends_with(')')
            && rest[1..rest.len() - 1].chars().all(|c| c.is_ascii_digit()));
    known && args_ok
}

fn is_number(text: &str) -> bool {
    let t = text.strip_prefix(['-', '+']).unwrap_or(text);
    !t.is_empty()
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
}

fn is_quoted(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() < 2 || b[0] != b'\'' || b[b.len() - 1] != b'\'' {
        return false;
    }
    let inner = &text[1..text.len() - 1];
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
            }
            '\'' => return false,
            _ => {}
        }
    }
    true
}

/// A default that needs no parentheses.
fn is_plain(text: &str) -> bool {
    let t = text.trim();
    t.eq_ignore_ascii_case("null")
        || is_number(t)
        || is_quoted(t)
        || is_timestamp_function(t)
        || t.starts_with("b'")
        || t.starts_with("x'")
        || t.starts_with("0x")
}

pub fn quote_literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

/// Data types whose literal default is written without quotes.
fn is_numeric_type(data_type: &str) -> bool {
    matches!(
        data_type,
        "tinyint"
            | "smallint"
            | "mediumint"
            | "int"
            | "integer"
            | "bigint"
            | "decimal"
            | "numeric"
            | "float"
            | "double"
            | "real"
            | "year"
            | "bit"
    )
}

/// The default as SQL, or `None` for no default. `column_default` is the value of
/// `COLUMN_DEFAULT` (`None` for SQL NULL), `extra` the value of `EXTRA`.
pub fn default_sql(
    flavor: Flavor,
    data_type: &str,
    column_default: Option<&str>,
    extra: &str,
) -> Option<String> {
    let value = column_default?;
    match flavor {
        Flavor::Mysql => {
            if extra.to_ascii_uppercase().contains("DEFAULT_GENERATED") {
                return Some(if is_timestamp_function(value) {
                    value.to_owned()
                } else {
                    format!("({})", unescape_mysql8_expr(value))
                });
            }
            if is_numeric_type(data_type) {
                Some(value.to_owned())
            } else {
                Some(quote_literal(value))
            }
        }
        Flavor::Mariadb => {
            if value.eq_ignore_ascii_case("null") {
                return None;
            }
            if is_plain(value) {
                Some(value.to_owned())
            } else {
                Some(format!("({value})"))
            }
        }
    }
}

/// True for a zero date or datetime literal (`'0000-00-00'`, `'0000-00-00 00:00:00'`).
pub fn is_zero_date(default: &str) -> bool {
    let t = default.trim().trim_matches('\'');
    t.starts_with("0000-00-00")
}

#[cfg(test)]
mod tests {
    #[test]
    fn mysql8_expressions_lose_one_layer_of_escapes() {
        use super::unescape_mysql8_expr as u;
        assert_eq!(
            u(r"(`s` in (_latin1\'a\',_latin1\'b\'))"),
            "(`s` in (_latin1'a',_latin1'b'))"
        );
        assert_eq!(u(r"`n` <> _latin1\'it\\\'s\'"), r"`n` <> _latin1'it\'s'");
        assert_eq!(u(r"_latin1\'back\\\\slash\'"), r"_latin1'back\\slash'");
        assert_eq!(u("`price` >= 0"), "`price` >= 0");
    }

    use super::*;

    #[test]
    fn timestamp_functions() {
        for t in [
            "CURRENT_TIMESTAMP",
            "current_timestamp()",
            "CURRENT_TIMESTAMP(6)",
            "now()",
        ] {
            assert!(is_timestamp_function(t), "{t}");
        }
        assert!(!is_timestamp_function("uuid()"));
        assert!(!is_timestamp_function("current_timestamp(a)"));
    }

    #[test]
    fn mysql_literals_are_quoted_by_type() {
        let d = |ty, v: &str, extra| default_sql(Flavor::Mysql, ty, Some(v), extra);
        assert_eq!(d("char", "DE", "").as_deref(), Some("'DE'"));
        assert_eq!(d("char", "it's", "").as_deref(), Some("'it''s'"));
        assert_eq!(d("int", "1", "").as_deref(), Some("1"));
        assert_eq!(d("decimal", "0.00", "").as_deref(), Some("0.00"));
        assert_eq!(
            d("datetime", "0000-00-00 00:00:00", "").as_deref(),
            Some("'0000-00-00 00:00:00'")
        );
        assert_eq!(
            d("timestamp", "CURRENT_TIMESTAMP", "DEFAULT_GENERATED").as_deref(),
            Some("CURRENT_TIMESTAMP")
        );
        assert_eq!(
            d("varchar", "uuid()", "DEFAULT_GENERATED").as_deref(),
            Some("(uuid())")
        );
        assert_eq!(default_sql(Flavor::Mysql, "int", None, ""), None);
    }

    #[test]
    fn mariadb_defaults_are_sql_already() {
        let d = |v: &str| default_sql(Flavor::Mariadb, "varchar", Some(v), "");
        assert_eq!(d("'DE'").as_deref(), Some("'DE'"));
        assert_eq!(
            d("current_timestamp()").as_deref(),
            Some("current_timestamp()")
        );
        assert_eq!(d("NULL"), None);
        assert_eq!(d("uuid()").as_deref(), Some("(uuid())"));
        assert_eq!(d("0.00").as_deref(), Some("0.00"));
        assert_eq!(default_sql(Flavor::Mariadb, "int", None, ""), None);
    }

    #[test]
    fn zero_dates() {
        assert!(is_zero_date("'0000-00-00 00:00:00'"));
        assert!(is_zero_date("'0000-00-00'"));
        assert!(!is_zero_date("'2024-01-01'"));
    }
}
