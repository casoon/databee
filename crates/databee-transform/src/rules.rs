//! Value transformation rules: what the data transfer does to the values of a column.
//!
//! A rule works on the text form of a value as the source reader delivers it (`None` is NULL)
//! and returns the text form the target type reads as input (PostgreSQL text input, before
//! the escaping of the `COPY` text format). The rules of a column apply in the listed order.

use serde::{Deserialize, Serialize};

/// What happens to a zero date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ZeroDateAction {
    /// The value becomes NULL.
    Null,
    /// The transfer fails.
    Error,
    /// The value becomes `value`.
    Replace { value: String },
}

/// One value transformation of the data transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum ValueRule {
    /// `0` becomes `f`, `1` becomes `t`; any other value fails.
    TinyintToBool,
    /// A date, datetime or timestamp with a zero year, month or day (`0000-00-00 00:00:00`,
    /// `2020-00-15`) is handled by `action`; other values pass.
    ZeroDate(ZeroDateAction),
    /// `t`/`true` becomes `1`, `f`/`false` becomes `0` (PostgreSQL boolean to an integer column).
    BoolToInt,
    /// A `SET` value (`a,b`, empty for the empty set) becomes an array literal (`{a,b}`).
    SetToArray,
    /// A `BIT(width)` value, delivered as a number, becomes a bit string of `width` digits.
    BitToBinaryString { width: u32 },
    /// An unsigned 64-bit value must fit a signed one (at most 9223372036854775807); a larger
    /// one fails.
    UnsignedToBigint,
    /// A datetime without zone is read in `zone`. A fixed offset (`+02:00`) is appended to
    /// the value; for a zone name the value is unchanged and the writer must set the
    /// session time zone to it (`ValueRule::session_time_zone`).
    AssumeTimeZone { zone: String },
    /// Fractional seconds beyond `digits` places are cut off (SQL Server `datetime2(7)` and
    /// `time(7)` into PostgreSQL's microseconds).
    TruncateFraction { digits: u32 },
    /// A `rowversion` as `\x` and 16 hex digits becomes the number it spells (big endian).
    HexToBigint,
}

/// A value a rule refuses; the transfer reports it and stops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RuleError {
    pub rule: &'static str,
    pub value: String,
    pub message: String,
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} (value `{}`)",
            self.rule, self.message, self.value
        )
    }
}

impl std::error::Error for RuleError {}

impl ValueRule {
    pub fn name(&self) -> &'static str {
        match self {
            ValueRule::TinyintToBool => "tinyint_to_bool",
            ValueRule::ZeroDate(_) => "zero_date",
            ValueRule::BoolToInt => "bool_to_int",
            ValueRule::SetToArray => "set_to_array",
            ValueRule::BitToBinaryString { .. } => "bit_to_binary_string",
            ValueRule::UnsignedToBigint => "unsigned_to_bigint",
            ValueRule::AssumeTimeZone { .. } => "assume_time_zone",
            ValueRule::TruncateFraction { .. } => "truncate_fraction",
            ValueRule::HexToBigint => "hex_to_bigint",
        }
    }

    /// The time zone name the writer has to set for the session (`SET TIME ZONE`), if the
    /// rule needs it.
    pub fn session_time_zone(&self) -> Option<&str> {
        match self {
            ValueRule::AssumeTimeZone { zone } if parse_offset(zone).is_none() => Some(zone),
            _ => None,
        }
    }

    /// Applies the rule to one value.
    pub fn apply(&self, value: Option<&str>) -> Result<Option<String>, RuleError> {
        let Some(v) = value else { return Ok(None) };
        let fail = |message: String| RuleError {
            rule: self.name(),
            value: v.to_owned(),
            message,
        };
        match self {
            ValueRule::TinyintToBool => match v.trim() {
                "0" => Ok(Some("f".into())),
                "1" => Ok(Some("t".into())),
                _ => Err(fail("expected 0 or 1".into())),
            },
            ValueRule::ZeroDate(action) => {
                if !is_zero_date(v) {
                    return Ok(Some(v.to_owned()));
                }
                match action {
                    ZeroDateAction::Null => Ok(None),
                    ZeroDateAction::Replace { value } => Ok(Some(value.clone())),
                    ZeroDateAction::Error => Err(fail("zero date".into())),
                }
            }
            ValueRule::BoolToInt => match v.trim().to_ascii_lowercase().as_str() {
                "t" | "true" | "1" => Ok(Some("1".into())),
                "f" | "false" | "0" => Ok(Some("0".into())),
                _ => Err(fail("expected a boolean".into())),
            },
            ValueRule::SetToArray => Ok(Some(set_to_array(v))),
            ValueRule::BitToBinaryString { width } => {
                let n: u64 = v
                    .trim()
                    .parse()
                    .map_err(|_| fail("expected the number of a BIT value".into()))?;
                if *width > 64 || (*width < 64 && n >> width != 0) {
                    return Err(fail(format!("does not fit {width} bits")));
                }
                Ok(Some(format!("{n:0w$b}", w = *width as usize)))
            }
            ValueRule::UnsignedToBigint => {
                let n: u128 = v
                    .trim()
                    .parse()
                    .map_err(|_| fail("expected an unsigned integer".into()))?;
                if n > i64::MAX as u128 {
                    return Err(fail("larger than 9223372036854775807".into()));
                }
                Ok(Some(v.trim().to_owned()))
            }
            ValueRule::AssumeTimeZone { zone } => Ok(Some(match parse_offset(zone) {
                Some(offset) if !has_offset(v) => format!("{v}{offset}"),
                _ => v.to_owned(),
            })),
            ValueRule::TruncateFraction { digits } => Ok(Some(truncate_fraction(v, *digits))),
            ValueRule::HexToBigint => {
                let hex = v.trim().strip_prefix("\\x").unwrap_or(v.trim());
                let n = u64::from_str_radix(hex, 16)
                    .map_err(|_| fail("expected `\\x` and up to 16 hex digits".into()))?;
                if n > i64::MAX as u64 {
                    return Err(fail("larger than 9223372036854775807".into()));
                }
                Ok(Some(n.to_string()))
            }
        }
    }
}

/// Applies `rules` in order; stops at the first error or when a value became NULL.
pub fn apply_all(rules: &[ValueRule], value: Option<&str>) -> Result<Option<String>, RuleError> {
    let mut current = value.map(str::to_owned);
    for rule in rules {
        current = rule.apply(current.as_deref())?;
        if current.is_none() {
            break;
        }
    }
    Ok(current)
}

/// True for a date or datetime text with a zero year, month or day.
pub fn is_zero_date(text: &str) -> bool {
    let date = text.trim().split([' ', 'T']).next().unwrap_or("");
    let mut parts = date.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let zero = |p: &str| !p.is_empty() && p.chars().all(|c| c == '0');
    let digits = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    digits(y) && digits(m) && digits(d) && (zero(y) || zero(m) || zero(d))
}

fn set_to_array(value: &str) -> String {
    if value.is_empty() {
        return "{}".into();
    }
    let members: Vec<String> = value
        .split(',')
        .map(|m| {
            let plain = !m.is_empty()
                && !m.eq_ignore_ascii_case("null")
                && !m
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '{' | '}' | ','));
            if plain {
                m.to_owned()
            } else {
                format!("\"{}\"", m.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect();
    format!("{{{}}}", members.join(","))
}

/// Cuts the fractional seconds of a time or timestamp text (with or without an offset after
/// them) to `digits` places.
fn truncate_fraction(value: &str, digits: u32) -> String {
    let Some(dot) = value.find('.') else {
        return value.to_owned();
    };
    let rest = &value[dot + 1..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end <= digits as usize {
        return value.to_owned();
    }
    let kept = digits as usize;
    let mut out = value[..dot].to_owned();
    if kept > 0 {
        out.push('.');
        out.push_str(&rest[..kept]);
    }
    out.push_str(&rest[end..]);
    out
}

/// `+02:00`, `-0530` or `+02` as the suffix to append, `None` for anything else.
fn parse_offset(zone: &str) -> Option<String> {
    let z = zone.trim();
    let sign = z.chars().next().filter(|c| matches!(c, '+' | '-'))?;
    let rest = &z[1..];
    let (h, m) = match rest.split_once(':') {
        Some((h, m)) => (h, m),
        None if rest.len() == 4 => rest.split_at(2),
        None => (rest, "00"),
    };
    let valid = |p: &str| p.len() == 2 && p.chars().all(|c| c.is_ascii_digit());
    (valid(h) && valid(m)).then(|| format!("{sign}{h}:{m}"))
}

/// True if a datetime text already ends in a zone offset (`+00`, `+02:00`).
fn has_offset(value: &str) -> bool {
    let Some(time) = value.trim().split([' ', 'T']).nth(1) else {
        return false;
    };
    time.rfind(['+', '-']).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rule: ValueRule, v: Option<&str>) -> Result<Option<String>, RuleError> {
        rule.apply(v)
    }

    #[test]
    fn tinyint_to_bool() {
        assert_eq!(
            run(ValueRule::TinyintToBool, Some("1")).unwrap().unwrap(),
            "t"
        );
        assert_eq!(
            run(ValueRule::TinyintToBool, Some("0")).unwrap().unwrap(),
            "f"
        );
        assert_eq!(run(ValueRule::TinyintToBool, None).unwrap(), None);
        let e = run(ValueRule::TinyintToBool, Some("2")).unwrap_err();
        assert_eq!(e.rule, "tinyint_to_bool");
        assert_eq!(e.value, "2");
    }

    #[test]
    fn bool_to_int() {
        let r = ValueRule::BoolToInt;
        assert_eq!(run(r.clone(), Some("t")).unwrap().unwrap(), "1");
        assert_eq!(run(r.clone(), Some("false")).unwrap().unwrap(), "0");
        assert!(run(r, Some("x")).is_err());
    }

    #[test]
    fn zero_dates() {
        for v in [
            "0000-00-00",
            "0000-00-00 00:00:00",
            "2020-00-15",
            "2020-05-00 10:00:00",
        ] {
            assert!(is_zero_date(v), "{v}");
        }
        for v in [
            "2020-01-01",
            "2020-01-01 00:00:00",
            "1000-01-01",
            "abc",
            "10:00:00",
        ] {
            assert!(!is_zero_date(v), "{v}");
        }
        let null = ValueRule::ZeroDate(ZeroDateAction::Null);
        assert_eq!(run(null.clone(), Some("0000-00-00")).unwrap(), None);
        assert_eq!(
            run(null, Some("2020-01-01")).unwrap().as_deref(),
            Some("2020-01-01")
        );
        let replace = ValueRule::ZeroDate(ZeroDateAction::Replace {
            value: "1970-01-01 00:00:00".into(),
        });
        assert_eq!(
            run(replace, Some("0000-00-00 00:00:00"))
                .unwrap()
                .as_deref(),
            Some("1970-01-01 00:00:00")
        );
        let error = ValueRule::ZeroDate(ZeroDateAction::Error);
        assert!(run(error, Some("0000-00-00")).is_err());
    }

    #[test]
    fn set_to_array_quotes_members() {
        let r = ValueRule::SetToArray;
        assert_eq!(run(r.clone(), Some("")).unwrap().unwrap(), "{}");
        assert_eq!(
            run(r.clone(), Some("vip,beta")).unwrap().unwrap(),
            "{vip,beta}"
        );
        assert_eq!(
            run(r.clone(), Some("a b,NULL,x\"y")).unwrap().unwrap(),
            r#"{"a b","NULL","x\"y"}"#
        );
    }

    #[test]
    fn bit_to_binary_string() {
        let r = ValueRule::BitToBinaryString { width: 8 };
        assert_eq!(run(r.clone(), Some("5")).unwrap().unwrap(), "00000101");
        assert!(run(r, Some("256")).is_err());
        let one = ValueRule::BitToBinaryString { width: 1 };
        assert_eq!(run(one, Some("1")).unwrap().unwrap(), "1");
        let wide = ValueRule::BitToBinaryString { width: 64 };
        assert_eq!(
            run(wide, Some("18446744073709551615"))
                .unwrap()
                .unwrap()
                .len(),
            64
        );
    }

    #[test]
    fn unsigned_to_bigint() {
        let r = ValueRule::UnsignedToBigint;
        assert_eq!(
            run(r.clone(), Some("9223372036854775807"))
                .unwrap()
                .unwrap(),
            "9223372036854775807"
        );
        assert!(run(r.clone(), Some("9223372036854775808")).is_err());
        assert!(run(r, Some("-1")).is_err());
    }

    #[test]
    fn assume_time_zone() {
        let fixed = ValueRule::AssumeTimeZone {
            zone: "+02:00".into(),
        };
        assert_eq!(
            run(fixed.clone(), Some("2020-01-01 10:00:00"))
                .unwrap()
                .unwrap(),
            "2020-01-01 10:00:00+02:00"
        );
        assert_eq!(
            run(fixed.clone(), Some("2020-01-01 10:00:00+00"))
                .unwrap()
                .unwrap(),
            "2020-01-01 10:00:00+00"
        );
        assert_eq!(fixed.session_time_zone(), None);
        let named = ValueRule::AssumeTimeZone {
            zone: "Europe/Berlin".into(),
        };
        assert_eq!(
            run(named.clone(), Some("2020-01-01 10:00:00"))
                .unwrap()
                .unwrap(),
            "2020-01-01 10:00:00"
        );
        assert_eq!(named.session_time_zone(), Some("Europe/Berlin"));
    }

    #[test]
    fn fractions_are_cut_and_rowversions_become_numbers() {
        let cut = ValueRule::TruncateFraction { digits: 6 };
        assert_eq!(
            run(cut.clone(), Some("2024-12-31 23:59:59.1234567"))
                .unwrap()
                .unwrap(),
            "2024-12-31 23:59:59.123456"
        );
        assert_eq!(
            run(cut.clone(), Some("23:59:59.1234567+05:30"))
                .unwrap()
                .unwrap(),
            "23:59:59.123456+05:30"
        );
        assert_eq!(
            run(cut.clone(), Some("2024-12-31 23:59:59.12"))
                .unwrap()
                .unwrap(),
            "2024-12-31 23:59:59.12"
        );
        assert_eq!(
            run(cut, Some("2024-12-31 23:59:59")).unwrap().unwrap(),
            "2024-12-31 23:59:59"
        );
        let r = ValueRule::HexToBigint;
        assert_eq!(
            run(r.clone(), Some("\\x00000000000007d1"))
                .unwrap()
                .unwrap(),
            "2001"
        );
        assert!(run(r, Some("\\xffffffffffffffff")).is_err());
    }

    #[test]
    fn rules_apply_in_order_and_serialize() {
        let rules = vec![
            ValueRule::ZeroDate(ZeroDateAction::Null),
            ValueRule::AssumeTimeZone {
                zone: "+01:00".into(),
            },
        ];
        assert_eq!(
            apply_all(&rules, Some("0000-00-00 00:00:00")).unwrap(),
            None
        );
        assert_eq!(
            apply_all(&rules, Some("2020-01-01 10:00:00"))
                .unwrap()
                .unwrap(),
            "2020-01-01 10:00:00+01:00"
        );
        let json = serde_json::to_value(&rules).unwrap();
        assert_eq!(
            json,
            serde_json::json!([
                {"rule": "zero_date", "action": "null"},
                {"rule": "assume_time_zone", "zone": "+01:00"}
            ])
        );
        assert_eq!(
            serde_json::from_value::<Vec<ValueRule>>(json).unwrap(),
            rules
        );
    }
}
