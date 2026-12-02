//! Normalization of values and the checksum of a table.
//!
//! The source delivers the value after its value rules (what the target reads as input), the
//! target delivers what PostgreSQL prints. `normalize` makes both the same text when they
//! mean the same value: numbers lose zeros and spellings, timestamps get one layout (with a
//! zone in UTC), JSON gets sorted keys, arrays one canonical form, floats compare as the
//! floating-point number the column holds.
//!
//! `TableDigest` combines the rows without regard to their order: PostgreSQL and MySQL sort
//! text keys differently, so an ordered hash would differ on identical data. The hash of each
//! row is SHA-256 over its normalized values (NULL and the empty string differ); the row
//! hashes are added as 256-bit numbers. Equal row sets give equal checksums, a changed,
//! missing or extra row (also a duplicate) changes it.

use databee_model::{Field, LogicalType};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Norm {
    /// As is.
    Text,
    /// `character(n)`: trailing blanks do not count.
    Char,
    Int,
    Decimal,
    /// PostgreSQL `money`: the currency symbol and the grouping are not part of the value.
    Money,
    Float32,
    Float64,
    Bool,
    Json,
    Bytes,
    Uuid,
    Date,
    Time,
    Timestamp,
    TimestampTz,
    Array,
}

impl Norm {
    /// The normalization for a column of the target model.
    pub fn of(field: &Field) -> Norm {
        let native = field
            .extensions
            .0
            .get("postgres")
            .and_then(|e| e.data.get("type"))
            .and_then(|t| t.as_str())
            .map(str::to_ascii_lowercase);
        let native = native.as_deref().unwrap_or("");
        match &field.ty {
            LogicalType::Bool => Norm::Bool,
            LogicalType::Int { .. } => Norm::Int,
            LogicalType::Decimal { .. } => Norm::Decimal,
            LogicalType::Float { bits } if *bits <= 32 => Norm::Float32,
            LogicalType::Float { .. } => Norm::Float64,
            LogicalType::Text { .. } => {
                if native.starts_with("character(")
                    || native.starts_with("char(")
                    || native == "bpchar"
                {
                    Norm::Char
                } else {
                    Norm::Text
                }
            }
            LogicalType::Bytes => Norm::Bytes,
            LogicalType::Uuid => Norm::Uuid,
            LogicalType::Date => Norm::Date,
            LogicalType::Time { .. } => Norm::Time,
            LogicalType::Timestamp { tz: false } => Norm::Timestamp,
            LogicalType::Timestamp { tz: true } => Norm::TimestampTz,
            LogicalType::Json => Norm::Json,
            LogicalType::Array { .. } => Norm::Array,
            LogicalType::Native => match native {
                "json" | "jsonb" => Norm::Json,
                n if n.starts_with("character(") || n.starts_with("char(") => Norm::Char,
                "money" => Norm::Money,
                _ => Norm::Text,
            },
            _ => Norm::Text,
        }
    }
}

/// The normalized form of `value`; a value that does not parse is returned as it is.
pub fn normalize(norm: Norm, value: &str) -> String {
    match norm {
        Norm::Text => value.to_owned(),
        Norm::Char => value.trim_end_matches(' ').to_owned(),
        Norm::Int => value
            .trim()
            .parse::<i128>()
            .map_or_else(|_| value.to_owned(), |n| n.to_string()),
        Norm::Decimal => decimal(value),
        Norm::Money => money(value),
        Norm::Float32 => value
            .trim()
            .parse::<f32>()
            .map_or_else(|_| value.to_owned(), |f| format!("f32:{:08x}", f.to_bits())),
        Norm::Float64 => value.trim().parse::<f64>().map_or_else(
            |_| value.to_owned(),
            |f| format!("f64:{:016x}", f.to_bits()),
        ),
        Norm::Bool => match value.trim().to_ascii_lowercase().as_str() {
            "t" | "true" | "1" | "y" | "yes" | "on" => "t".to_owned(),
            "f" | "false" | "0" | "n" | "no" | "off" => "f".to_owned(),
            _ => value.to_owned(),
        },
        Norm::Json => serde_json::from_str::<serde_json::Value>(value).map_or_else(
            |_| value.to_owned(),
            |v| {
                let mut out = String::new();
                sorted_json(&v, &mut out);
                out
            },
        ),
        Norm::Bytes | Norm::Uuid => value.trim().to_ascii_lowercase(),
        Norm::Date => value.trim().to_owned(),
        Norm::Time => trim_fraction(value.trim()),
        Norm::Timestamp => timestamp(value, false),
        Norm::TimestampTz => timestamp(value, true),
        Norm::Array => array(value),
    }
}

/// The JSON text with the keys of every object sorted. `serde_json` keeps the order of
/// insertion when any crate of the build asks for `preserve_order` (the MongoDB driver does),
/// so the order cannot be left to its maps.
fn sorted_json(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String(k.clone()).to_string());
                out.push(':');
                sorted_json(&map[k], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                sorted_json(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// `$1,234.50`, `-$1,234.50` and `($1,234.50)` as the decimal they spell.
fn money(value: &str) -> String {
    let v = value.trim();
    let negative = v.starts_with('(') || v.contains('-');
    let digits: String = v
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    decimal(&format!("{}{digits}", if negative { "-" } else { "" }))
}

fn decimal(value: &str) -> String {
    let v = value.trim();
    let (negative, digits) = match v.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, v.strip_prefix('+').unwrap_or(v)),
    };
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let plain = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if digits.is_empty() || !plain(int) || !plain(frac) {
        return value.to_owned();
    }
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let zero = int == "0" && frac.is_empty();
    let sign = if negative && !zero { "-" } else { "" };
    if frac.is_empty() {
        format!("{sign}{int}")
    } else {
        format!("{sign}{int}.{frac}")
    }
}

/// `12:00:00.500000` to `12:00:00.5`, `12:00:00.000` to `12:00:00`.
fn trim_fraction(time: &str) -> String {
    let Some((head, rest)) = time.split_once('.') else {
        return time.to_owned();
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let (frac, tail) = rest.split_at(digits);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        format!("{head}{tail}")
    } else {
        format!("{head}.{frac}{tail}")
    }
}

struct Parts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    fraction: String,
    /// Offset east of UTC in seconds.
    offset: Option<i64>,
}

fn parse_timestamp(text: &str) -> Option<Parts> {
    let t = text.trim();
    let (date, time) = t.split_once([' ', 'T'])?;
    let mut d = date.split('-');
    let (year, month, day) = (d.next()?, d.next()?, d.next()?);
    if d.next().is_some() {
        return None;
    }
    let (clock, offset) = match time.strip_suffix('Z') {
        Some(c) => (c, Some(0)),
        None => match time.rfind(['+', '-']) {
            Some(i) if i > 0 => (&time[..i], Some(parse_offset(&time[i..])?)),
            _ => (time, None),
        },
    };
    let (hms, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    if !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut c = hms.split(':');
    let (hour, minute, second) = (c.next()?, c.next()?, c.next().unwrap_or("0"));
    if c.next().is_some() {
        return None;
    }
    Some(Parts {
        year: year.parse().ok()?,
        month: month.parse().ok()?,
        day: day.parse().ok()?,
        hour: hour.parse().ok()?,
        minute: minute.parse().ok()?,
        second: second.parse().ok()?,
        fraction: fraction.trim_end_matches('0').to_owned(),
        offset,
    })
}

fn parse_offset(text: &str) -> Option<i64> {
    let sign = match text.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let rest = &text[1..];
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m, s) = match digits.len() {
        2 => (&digits[0..2], "0", "0"),
        4 => (&digits[0..2], &digits[2..4], "0"),
        6 => (&digits[0..2], &digits[2..4], &digits[4..6]),
        _ => return None,
    };
    Some(
        sign * (h.parse::<i64>().ok()? * 3600
            + m.parse::<i64>().ok()? * 60
            + s.parse::<i64>().ok()?),
    )
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn timestamp(value: &str, with_zone: bool) -> String {
    let Some(p) = parse_timestamp(value) else {
        return value.trim().to_owned();
    };
    let (mut y, mut mo, mut d) = (p.year, p.month, p.day);
    let mut seconds = p.hour * 3600 + p.minute * 60 + p.second;
    if with_zone {
        let total = days_from_civil(y, mo, d) * 86_400 + seconds - p.offset.unwrap_or(0);
        let days = total.div_euclid(86_400);
        seconds = total.rem_euclid(86_400);
        (y, mo, d) = civil_from_days(days);
    }
    let frac = if p.fraction.is_empty() {
        String::new()
    } else {
        format!(".{}", p.fraction)
    };
    format!(
        "{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}{frac}{}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60,
        if with_zone { "+00" } else { "" }
    )
}

/// A one-dimensional PostgreSQL array literal as a JSON array of strings (`null` for NULL).
fn array(value: &str) -> String {
    let v = value.trim();
    let Some(inner) = v.strip_prefix('{').and_then(|r| r.strip_suffix('}')) else {
        return value.to_owned();
    };
    let mut items: Vec<Option<String>> = Vec::new();
    let mut chars = inner.chars().peekable();
    if inner.trim().is_empty() {
        return "[]".to_owned();
    }
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut item = String::new();
        let quoted = chars.peek() == Some(&'"');
        if quoted {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => item.extend(chars.next()),
                    '"' => break,
                    c => item.push(c),
                }
            }
            while chars.peek().is_some_and(|c| *c != ',') {
                chars.next();
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                item.push(c);
                chars.next();
            }
            item = item.trim().to_owned();
        }
        items.push(if !quoted && item.eq_ignore_ascii_case("null") {
            None
        } else {
            Some(item)
        });
        match chars.next() {
            Some(',') => {}
            _ => break,
        }
    }
    serde_json::to_string(&items).expect("strings serialize")
}

/// Row count, NULL counts and the order-independent checksum of one table.
#[derive(Clone, Debug)]
pub struct TableDigest {
    include: Vec<bool>,
    rows: u64,
    nulls: Vec<u64>,
    sum: [u64; 4],
}

impl TableDigest {
    /// `include[i]` is false for a column that stays out of the checksum.
    pub fn new(include: Vec<bool>) -> Self {
        TableDigest {
            nulls: vec![0; include.len()],
            include,
            rows: 0,
            sum: [0; 4],
        }
    }

    /// Adds a row of normalized values (`None` is NULL).
    pub fn add_row(&mut self, values: &[Option<String>]) {
        debug_assert_eq!(values.len(), self.include.len());
        let mut hash = Sha256::new();
        for (i, value) in values.iter().enumerate() {
            if value.is_none() {
                self.nulls[i] += 1;
            }
            if !self.include[i] {
                continue;
            }
            match value {
                None => hash.update([0u8]),
                Some(v) => {
                    hash.update([1u8]);
                    hash.update((v.len() as u64).to_le_bytes());
                    hash.update(v.as_bytes());
                }
            }
        }
        let digest = hash.finalize();
        let mut carry = 0u128;
        for (limb, chunk) in self.sum.iter_mut().zip(digest.as_chunks::<8>().0) {
            let add = u64::from_be_bytes(*chunk);
            let total = u128::from(*limb) + u128::from(add) + carry;
            *limb = total as u64;
            carry = total >> 64;
        }
        self.rows += 1;
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// NULLs per column, in column order.
    pub fn nulls(&self) -> &[u64] {
        &self.nulls
    }

    /// Hex SHA-256 over the row count and the sum of the row hashes.
    pub fn checksum(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.rows.to_le_bytes());
        for limb in self.sum {
            h.update(limb.to_le_bytes());
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(norm: Norm, v: &str) -> String {
        normalize(norm, v)
    }

    #[test]
    fn numbers_lose_their_spelling() {
        assert_eq!(n(Norm::Int, "+007"), "7");
        assert_eq!(n(Norm::Int, "18446744073709551615"), "18446744073709551615");
        assert_eq!(n(Norm::Decimal, "12.500"), "12.5");
        assert_eq!(n(Norm::Decimal, "-0.00"), "0");
        assert_eq!(n(Norm::Decimal, "007.10"), "7.1");
        assert_eq!(n(Norm::Decimal, "x"), "x");
        assert_eq!(n(Norm::Float64, "1e-7"), n(Norm::Float64, "1e-07"));
        assert_eq!(n(Norm::Float32, "0.1"), n(Norm::Float32, "0.100000"));
        assert_ne!(n(Norm::Float32, "0.1"), n(Norm::Float32, "0.2"));
    }

    #[test]
    fn bool_json_bytes_char() {
        assert_eq!(n(Norm::Bool, "1"), n(Norm::Bool, "t"));
        assert_eq!(
            n(Norm::Json, r#"{"b": 1, "a": [1, 2]}"#),
            n(Norm::Json, r#"{"a":[1,2],"b":1}"#)
        );
        assert_eq!(n(Norm::Bytes, "\\xCAFE"), "\\xcafe");
        assert_eq!(n(Norm::Char, "DE  "), "DE");
    }

    #[test]
    fn timestamps_get_one_layout() {
        assert_eq!(
            n(Norm::Timestamp, "2024-03-10 07:00:45.123456"),
            "2024-03-10 07:00:45.123456"
        );
        assert_eq!(
            n(Norm::Timestamp, "2024-03-10 07:00:45.500000"),
            "2024-03-10 07:00:45.5"
        );
        assert_eq!(
            n(Norm::Timestamp, "2024-03-10T07:00:45+02"),
            "2024-03-10 07:00:45"
        );
        // With a zone the value is the instant in UTC.
        assert_eq!(
            n(Norm::TimestampTz, "2024-03-10 07:00:45+02:00"),
            "2024-03-10 05:00:45+00"
        );
        assert_eq!(
            n(Norm::TimestampTz, "2024-03-10 00:30:00+01"),
            "2024-03-09 23:30:00+00"
        );
        assert_eq!(
            n(Norm::TimestampTz, "2024-01-02 03:04:05+00"),
            n(Norm::TimestampTz, "2024-01-02 03:04:05.000000+00:00")
        );
        assert_eq!(n(Norm::TimestampTz, "not a date"), "not a date");
        assert_eq!(n(Norm::Time, "12:34:56.500000"), "12:34:56.5");
        assert_eq!(n(Norm::Time, "-12:34:56.000"), "-12:34:56");
    }

    #[test]
    fn arrays_have_one_form() {
        assert_eq!(n(Norm::Array, "{a,b}"), n(Norm::Array, r#"{"a","b"}"#));
        assert_eq!(n(Norm::Array, "{}"), "[]");
        assert_eq!(
            n(Norm::Array, r#"{"a b",NULL,"x\"y"}"#),
            r#"["a b",null,"x\"y"]"#
        );
        // A quoted NULL is the text.
        assert_ne!(n(Norm::Array, r#"{"NULL"}"#), n(Norm::Array, "{NULL}"));
    }

    #[test]
    fn digest_ignores_the_order_and_sees_every_change() {
        let row = |a: &str, b: Option<&str>| vec![Some(a.to_owned()), b.map(str::to_owned)];
        let mut x = TableDigest::new(vec![true, true]);
        x.add_row(&row("1", Some("a")));
        x.add_row(&row("2", None));
        let mut y = TableDigest::new(vec![true, true]);
        y.add_row(&row("2", None));
        y.add_row(&row("1", Some("a")));
        assert_eq!(x.checksum(), y.checksum());
        assert_eq!(x.rows(), 2);
        assert_eq!(x.nulls(), &[0, 1]);

        let mut changed = TableDigest::new(vec![true, true]);
        changed.add_row(&row("1", Some("a")));
        changed.add_row(&row("2", Some("")));
        assert_ne!(x.checksum(), changed.checksum(), "NULL differs from empty");

        let mut duplicate = TableDigest::new(vec![true, true]);
        for _ in 0..2 {
            duplicate.add_row(&row("1", Some("a")));
        }
        let mut single = TableDigest::new(vec![true, true]);
        single.add_row(&row("1", Some("a")));
        assert_ne!(duplicate.checksum(), single.checksum());

        let mut left_out = TableDigest::new(vec![true, false]);
        left_out.add_row(&row("1", Some("a")));
        let mut other = TableDigest::new(vec![true, false]);
        other.add_row(&row("1", Some("b")));
        assert_eq!(left_out.checksum(), other.checksum());
    }
}
