//! Masking: replaces the values of a column by derived ones. Pure.
//!
//! Every strategy is deterministic. The derivation is HMAC-SHA-256 over the strategy, the
//! original value and a secret key, so the same value gives the same output in every column
//! and table (masked keys keep joining) while nobody can compute the original from the
//! output without the key. Outputs keep the type and fit the length of the column. Keys and
//! values never appear in messages.

use databee_model::{ConstantValue, FakeKind, LogicalType, MaskRule};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::fake;

type HmacSha256 = Hmac<Sha256>;

/// The secret behind every masked value.
#[derive(Clone)]
pub struct MaskKey(Vec<u8>);

impl std::fmt::Debug for MaskKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MaskKey(..)")
    }
}

impl MaskKey {
    pub fn new(secret: &[u8]) -> Self {
        MaskKey(secret.to_vec())
    }

    /// HMAC-SHA-256 over `parts`, each prefixed by its length so that no two part lists give
    /// the same input.
    pub fn mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = HmacSha256::new_from_slice(&self.0).expect("HMAC takes any key length");
        for part in parts {
            mac.update(&(part.len() as u32).to_be_bytes());
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
}

/// The seed of a row, for strategies that act per row (`shift_date`): every column of one row
/// moves by the same amount.
pub fn row_seed(key: &MaskKey, table: &str, identity: &[Option<&str>]) -> [u8; 32] {
    let mut parts: Vec<&[u8]> = vec![b"row", table.as_bytes()];
    for v in identity {
        match v {
            Some(v) => parts.push(v.as_bytes()),
            None => parts.push(b"\0null"),
        }
    }
    key.mac(&parts)
}

/// What a column holds, as far as masking cares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    Bool,
    Int {
        bits: u8,
    },
    Decimal {
        precision: u32,
        scale: u32,
    },
    Float,
    Text {
        max_len: Option<usize>,
    },
    Uuid,
    Date,
    Timestamp,
    /// Everything else: only `null` applies.
    Other,
}

impl Shape {
    pub fn of(ty: &LogicalType) -> Shape {
        match ty {
            LogicalType::Bool => Shape::Bool,
            LogicalType::Int { bits } => Shape::Int {
                bits: u8::from(*bits),
            },
            LogicalType::Decimal { precision, scale } => Shape::Decimal {
                precision: *precision,
                scale: *scale,
            },
            LogicalType::Float { .. } => Shape::Float,
            LogicalType::Text { max_len } => Shape::Text {
                max_len: max_len.map(|n| n as usize),
            },
            LogicalType::Uuid => Shape::Uuid,
            LogicalType::Date => Shape::Date,
            LogicalType::Timestamp { .. } => Shape::Timestamp,
            _ => Shape::Other,
        }
    }

    /// Columns of one family can reference each other.
    pub fn family(&self) -> &'static str {
        match self {
            Shape::Bool => "boolean",
            Shape::Int { .. } => "integer",
            Shape::Decimal { .. } => "decimal",
            Shape::Float => "float",
            Shape::Text { .. } => "text",
            Shape::Uuid => "uuid",
            Shape::Date => "date",
            Shape::Timestamp => "timestamp",
            Shape::Other => "other",
        }
    }

    /// The shape of columns that must mask alike: the widest integer, the shortest text.
    pub fn unify(&self, other: &Shape) -> Shape {
        match (self, other) {
            (Shape::Int { bits: a }, Shape::Int { bits: b }) => Shape::Int { bits: *a.max(b) },
            (Shape::Text { max_len: a }, Shape::Text { max_len: b }) => Shape::Text {
                max_len: match (a, b) {
                    (Some(a), Some(b)) => Some(*a.min(b)),
                    (a, b) => a.or(*b),
                },
            },
            _ => self.clone(),
        }
    }
}

/// A rule bound to the column it masks.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnMask {
    pub rule: MaskRule,
    pub shape: Shape,
    /// The column is (or is derived like) a key: no two values may come out equal.
    pub unique: bool,
}

/// A value the strategy cannot handle; the message never contains the value.
#[derive(Debug, PartialEq, Eq)]
pub struct MaskError(pub String);

impl std::fmt::Display for MaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

const SUFFIX_LEN: usize = 12;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn truncate(text: &str, max: Option<usize>) -> String {
    match max {
        Some(n) if text.chars().count() > n => text.chars().take(n).collect(),
        _ => text.to_owned(),
    }
}

impl ColumnMask {
    /// Why the rule cannot apply to a column of this shape, if it cannot.
    pub fn check(&self, nullable: bool) -> Result<(), String> {
        let family = self.shape.family();
        let applies = |families: &[&str]| {
            if families.contains(&family) {
                Ok(())
            } else {
                Err(format!(
                    "`{}` applies to {} columns, not {family}",
                    self.rule.strategy(),
                    families.join(", ")
                ))
            }
        };
        match &self.rule {
            MaskRule::Null => {
                if nullable {
                    Ok(())
                } else {
                    Err("`null` needs a nullable column".to_owned())
                }
            }
            MaskRule::Hash => applies(&["text", "integer", "uuid"]),
            MaskRule::KeepFormat => applies(&["text"]),
            MaskRule::Fake(_) => applies(&["text"]),
            MaskRule::ShiftDate(0) => Err("`shift_date` needs at least 1 day".to_owned()),
            MaskRule::ShiftDate(_) => applies(&["date", "timestamp"]),
            MaskRule::Round(0) => Err("`round` needs a step above 0".to_owned()),
            MaskRule::Round(_) => applies(&["integer", "decimal", "float"]),
            MaskRule::Constant(value) => match (&self.shape, value) {
                (Shape::Bool, ConstantValue::Bool(_)) => Ok(()),
                (Shape::Int { bits }, ConstantValue::Int(n)) => {
                    let limit = 1i128 << (bits - 1);
                    if (-limit..limit).contains(&i128::from(*n)) {
                        Ok(())
                    } else {
                        Err("the `constant` does not fit the integer type".to_owned())
                    }
                }
                (
                    Shape::Decimal { .. } | Shape::Float,
                    ConstantValue::Int(_) | ConstantValue::Float(_),
                ) => Ok(()),
                (Shape::Text { max_len }, v) => {
                    let text = constant_text(v);
                    match max_len {
                        Some(n) if text.chars().count() > *n => {
                            Err(format!("the `constant` is longer than the column ({n})"))
                        }
                        _ => Ok(()),
                    }
                }
                (Shape::Uuid | Shape::Date | Shape::Timestamp, ConstantValue::Text(_)) => Ok(()),
                _ => Err(format!(
                    "the `constant` does not have the type of the {family} column"
                )),
            },
        }
    }

    /// Whether outputs of different values are different (up to the length of the column),
    /// which a key needs.
    pub fn keeps_keys_apart(&self) -> bool {
        matches!(
            self.rule,
            MaskRule::Hash | MaskRule::Fake(_) | MaskRule::KeepFormat
        )
    }

    /// The masked text of `value` (`None`: NULL, which stays NULL; the `null` rule makes every
    /// value NULL). `row` is the seed of the row.
    pub fn apply(
        &self,
        key: &MaskKey,
        value: Option<&str>,
        row: &[u8; 32],
    ) -> Result<Option<String>, MaskError> {
        if matches!(self.rule, MaskRule::Null) {
            return Ok(None);
        }
        let Some(value) = value else { return Ok(None) };
        let out = match &self.rule {
            MaskRule::Null => unreachable!("handled above"),
            MaskRule::Hash => self.hash(key, value)?,
            MaskRule::KeepFormat => keep_format(key, value),
            MaskRule::Fake(kind) => self.fake(key, *kind, value),
            MaskRule::Constant(v) => constant_text(v),
            MaskRule::ShiftDate(days) => shift_date(row, value, *days),
            MaskRule::Round(step) => round(&self.shape, value, *step),
        };
        Ok(Some(out))
    }

    fn hash(&self, key: &MaskKey, value: &str) -> Result<String, MaskError> {
        match &self.shape {
            Shape::Int { bits } => {
                let v: i128 = value
                    .parse()
                    .map_err(|_| MaskError("an integer value cannot be read".to_owned()))?;
                let width = u32::from(*bits) - 1;
                let limit = 1i128 << width;
                if !(-limit..limit).contains(&v) {
                    return Err(MaskError(
                        "an integer value is outside the range of its column".to_owned(),
                    ));
                }
                Ok(if v >= 0 {
                    permute(key, width, v as u64).to_string()
                } else {
                    let m = (-(v + 1)) as u64;
                    (-(i128::from(permute(key, width, m)) + 1)).to_string()
                })
            }
            Shape::Uuid => {
                let d = key.mac(&[b"hash", b"uuid", value.as_bytes()]);
                let mut b = [0u8; 16];
                b.copy_from_slice(&d[..16]);
                b[6] = (b[6] & 0x0f) | 0x40;
                b[8] = (b[8] & 0x3f) | 0x80;
                let h = hex(&b);
                Ok(format!(
                    "{}-{}-{}-{}-{}",
                    &h[0..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..32]
                ))
            }
            Shape::Text { max_len } => {
                let d = key.mac(&[b"hash", b"text", value.as_bytes()]);
                let len = max_len.map_or(32, |n| n.min(64)).max(1);
                Ok(hex(&d)[..len].to_owned())
            }
            _ => Err(MaskError("`hash` does not apply to this column".to_owned())),
        }
    }

    fn fake(&self, key: &MaskKey, kind: FakeKind, value: &str) -> String {
        let max_len = match &self.shape {
            Shape::Text { max_len } => *max_len,
            _ => None,
        };
        let digest = key.mac(&[b"fake", kind.name().as_bytes(), value.as_bytes()]);
        let text = fake::generate(kind, &digest);
        if !self.unique {
            return truncate(&text, max_len);
        }
        // A key must stay one: the suffix comes from a second digest of the original value.
        let suffix = hex(&key.mac(&[b"unique", kind.name().as_bytes(), value.as_bytes()]))
            [..SUFFIX_LEN]
            .to_owned();
        if kind == FakeKind::Email {
            let (local, domain) = text.split_once('@').unwrap_or((&text, ""));
            let tail = format!(".{suffix}@{domain}");
            let keep = max_len.map_or(local.len(), |m| m.saturating_sub(tail.len()));
            let joined = format!("{}{tail}", truncate(local, Some(keep)));
            if max_len.is_none_or(|m| joined.chars().count() <= m) {
                return joined;
            }
            return truncate(&format!("{suffix}@{domain}"), max_len);
        }
        let room = max_len.map_or(text.chars().count(), |m| m.saturating_sub(SUFFIX_LEN + 1));
        let base = truncate(&text, Some(room));
        truncate(&format!("{base}-{suffix}"), max_len)
    }
}

fn constant_text(v: &ConstantValue) -> String {
    match v {
        ConstantValue::Bool(true) => "t".to_owned(),
        ConstantValue::Bool(false) => "f".to_owned(),
        ConstantValue::Int(n) => n.to_string(),
        ConstantValue::Float(f) => f.to_string(),
        ConstantValue::Text(t) => t.clone(),
    }
}

/// Digits stay digits, letters stay letters (with their case), everything else stays.
fn keep_format(key: &MaskKey, value: &str) -> String {
    let mut block = key.mac(&[b"keep_format", value.as_bytes()]);
    let (mut i, mut counter) = (0usize, 0u32);
    let mut next = |block: &mut [u8; 32]| {
        if i == 32 {
            counter += 1;
            *block = key.mac(&[b"keep_format", value.as_bytes(), &counter.to_be_bytes()]);
            i = 0;
        }
        i += 1;
        u32::from(block[i - 1])
    };
    value
        .chars()
        .map(|c| {
            if c.is_ascii_digit() {
                char::from(b'0' + (next(&mut block) % 10) as u8)
            } else if c.is_alphabetic() {
                let letter = (next(&mut block) % 26) as u8;
                if c.is_uppercase() {
                    char::from(b'A' + letter)
                } else {
                    char::from(b'a' + letter)
                }
            } else {
                c
            }
        })
        .collect()
}

/// A keyed permutation of `0 .. 2^width`: a Feistel network over the next even width with
/// cycle walking, so different inputs always give different outputs.
fn permute(key: &MaskKey, width: u32, x: u64) -> u64 {
    let total = (width + 1) & !1;
    let half = total / 2;
    let mask = if half == 64 {
        u64::MAX
    } else {
        (1u64 << half) - 1
    };
    let limit = 1u128 << width;
    let mut v = x;
    loop {
        let (mut l, mut r) = (v >> half, v & mask);
        for round in 0..6u8 {
            let f = key.mac(&[b"feistel", &[round], &r.to_be_bytes()]);
            let f = u64::from_be_bytes(f[..8].try_into().expect("8 bytes")) & mask;
            (l, r) = (r, l ^ f);
        }
        v = (l << half) | r;
        if u128::from(v) < limit {
            return v;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Dates

pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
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

/// Moves the date at the start of `value` (`YYYY-MM-DD`, then anything: time, offset) by the
/// amount of the row. Values that do not start with a plain date (`infinity`, zero dates, BC
/// dates) stay as they are.
fn shift_date(row: &[u8; 32], value: &str, days: u32) -> String {
    let b = value.as_bytes();
    let plain = b.len() >= 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4]
            .iter()
            .chain(&b[5..7])
            .chain(&b[8..10])
            .all(u8::is_ascii_digit)
        && !value.ends_with(" BC");
    if !plain {
        return value.to_owned();
    }
    let num = |r: std::ops::Range<usize>| value[r].parse::<i64>().expect("digits");
    let (y, m, d) = (num(0..4), num(5..7), num(8..10));
    if y == 0 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return value.to_owned();
    }
    let n = i64::from(days);
    let raw = u64::from_be_bytes(row[8..16].try_into().expect("8 bytes")) % (2 * n as u64);
    let mut shift = raw as i64 - n;
    if shift >= 0 {
        shift += 1;
    }
    let base = days_from_civil(y, m, d);
    let (mut ny, mut nm, mut nd) = civil_from_days(base + shift);
    if !(1..=9999).contains(&ny) {
        (ny, nm, nd) = civil_from_days(base - shift);
    }
    format!("{ny:04}-{nm:02}-{nd:02}{}", &value[10..])
}

// ---------------------------------------------------------------------------------------------
// Rounding

fn round_int(v: i128, step: i128) -> i128 {
    let magnitude = (v.abs() + step / 2) / step * step;
    if v < 0 { -magnitude } else { magnitude }
}

fn round(shape: &Shape, value: &str, step: u32) -> String {
    let step = i128::from(step);
    match shape {
        Shape::Int { bits } => match value.parse::<i128>() {
            Ok(v) => {
                let limit = 1i128 << (bits - 1);
                let r = round_int(v, step);
                if (-limit..limit).contains(&r) {
                    r.to_string()
                } else {
                    (r - step * r.signum()).to_string()
                }
            }
            Err(_) => value.to_owned(),
        },
        Shape::Decimal { .. } => round_decimal(value, step).unwrap_or_else(|| value.to_owned()),
        _ => match value.parse::<f64>() {
            Ok(v) if v.is_finite() => {
                let s = step as f64;
                ((v / s).round() * s).to_string()
            }
            _ => value.to_owned(),
        },
    }
}

fn round_decimal(value: &str, step: i128) -> Option<String> {
    let (negative, digits) = match value.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, value),
    };
    let (int_part, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if int_part.is_empty()
        || !int_part
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
        || int_part.len() + frac.len() > 36
    {
        return None;
    }
    let scale = frac.len() as u32;
    let scaled: i128 = format!("{int_part}{frac}").parse().ok()?;
    let unit = 10i128.checked_pow(scale)?;
    let r = round_int(
        if negative { -scaled } else { scaled },
        step.checked_mul(unit)?,
    );
    let sign = if r < 0 { "-" } else { "" };
    let r = r.abs();
    Some(if scale == 0 {
        format!("{sign}{r}")
    } else {
        format!(
            "{sign}{}.{:0width$}",
            r / unit,
            r % unit,
            width = scale as usize
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> MaskKey {
        MaskKey::new(b"test key")
    }

    fn mask(rule: MaskRule, shape: Shape, unique: bool) -> ColumnMask {
        ColumnMask {
            rule,
            shape,
            unique,
        }
    }

    fn run(m: &ColumnMask, v: &str) -> String {
        m.apply(&key(), Some(v), &[7; 32]).unwrap().unwrap()
    }

    #[test]
    fn hmac_matches_the_published_test_vector() {
        // RFC 4231 test case 2, through the same primitive (without our length prefixes).
        let mut mac = HmacSha256::new_from_slice(b"Jefe").unwrap();
        mac.update(b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac.finalize().into_bytes()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn integer_hashes_are_a_permutation_that_keeps_the_sign() {
        let m = mask(MaskRule::Hash, Shape::Int { bits: 32 }, true);
        let mut seen = std::collections::BTreeSet::new();
        for v in -300i64..700 {
            let out: i64 = run(&m, &v.to_string()).parse().unwrap();
            assert_eq!(out >= 0, v >= 0, "{v} -> {out}");
            assert!(seen.insert(out), "{v} collides");
            assert!((-(1i64 << 31)..(1i64 << 31)).contains(&out));
        }
        assert_eq!(run(&m, "42"), run(&m, "42"));
        let small = mask(MaskRule::Hash, Shape::Int { bits: 16 }, true);
        let mut all = std::collections::BTreeSet::new();
        for v in 0..2000 {
            assert!(all.insert(run(&small, &v.to_string())));
        }
        let big = mask(MaskRule::Hash, Shape::Int { bits: 64 }, true);
        assert_ne!(run(&big, "1"), run(&big, "2"));
    }

    #[test]
    fn text_hashes_fit_the_column() {
        let m = mask(MaskRule::Hash, Shape::Text { max_len: Some(10) }, false);
        let out = run(&m, "ann@example.com");
        assert_eq!(out.len(), 10);
        assert_ne!(out, run(&m, "bob@example.com"));
        let any = mask(MaskRule::Hash, Shape::Text { max_len: None }, false);
        assert_eq!(run(&any, "x").len(), 32);
        let uuid = mask(MaskRule::Hash, Shape::Uuid, true);
        let u = run(&uuid, "6f1c2a52-0b0e-4a53-a5d5-52d0a3a1d1b1");
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }

    #[test]
    fn fakes_fit_and_unique_ones_stay_apart() {
        let text = Shape::Text { max_len: Some(254) };
        let plain = mask(MaskRule::Fake(FakeKind::Email), text.clone(), false);
        let uniq = mask(MaskRule::Fake(FakeKind::Email), text, true);
        let a = run(&uniq, "ann@example.com");
        let b = run(&uniq, "bob@example.com");
        assert_ne!(a, b);
        assert!(a.len() > run(&plain, "ann@example.com").len());
        let tight = mask(
            MaskRule::Fake(FakeKind::Name),
            Shape::Text { max_len: Some(8) },
            false,
        );
        assert!(run(&tight, "Ann Lee").chars().count() <= 8);
        let tight_unique = mask(
            MaskRule::Fake(FakeKind::Name),
            Shape::Text { max_len: Some(20) },
            true,
        );
        assert!(run(&tight_unique, "Ann Lee").chars().count() <= 20);
    }

    #[test]
    fn keep_format_keeps_classes_and_length() {
        let m = mask(MaskRule::KeepFormat, Shape::Text { max_len: None }, false);
        let out = run(&m, "AB-1234 xy+5");
        assert_eq!(out.len(), 12);
        for (a, b) in "AB-1234 xy+5".chars().zip(out.chars()) {
            assert_eq!(a.is_ascii_digit(), b.is_ascii_digit(), "{out}");
            assert_eq!(a.is_ascii_uppercase(), b.is_ascii_uppercase(), "{out}");
            assert_eq!(a.is_ascii_lowercase(), b.is_ascii_lowercase(), "{out}");
            if !a.is_alphanumeric() {
                assert_eq!(a, b);
            }
        }
        assert_ne!(out, "AB-1234 xy+5");
        let long = "x".repeat(100);
        assert_eq!(run(&m, &long).len(), 100);
    }

    #[test]
    fn dates_move_by_the_amount_of_the_row() {
        let m = mask(MaskRule::ShiftDate(30), Shape::Timestamp, false);
        let out = run(&m, "2024-03-10 07:00:45+00");
        assert!(out.ends_with(" 07:00:45+00"), "{out}");
        assert_ne!(&out[..10], "2024-03-10");
        let day = |s: &str| {
            days_from_civil(
                s[0..4].parse().unwrap(),
                s[5..7].parse().unwrap(),
                s[8..10].parse().unwrap(),
            )
        };
        assert!((day(&out) - day("2024-03-10")).abs() <= 30);
        let same_row = mask(MaskRule::ShiftDate(30), Shape::Date, false);
        assert_eq!(&run(&same_row, "2024-03-10")[..10], &out[..10]);
        assert_eq!(run(&m, "infinity"), "infinity");
        assert_eq!(run(&m, "0000-00-00 00:00:00"), "0000-00-00 00:00:00");
        for (y, m_, d) in [(2024, 2, 29), (1999, 12, 31), (2000, 1, 1)] {
            assert_eq!(civil_from_days(days_from_civil(y, m_, d)), (y, m_, d));
        }
    }

    #[test]
    fn numbers_round_to_steps() {
        let int = mask(MaskRule::Round(10), Shape::Int { bits: 32 }, false);
        assert_eq!(run(&int, "1234"), "1230");
        assert_eq!(run(&int, "1235"), "1240");
        assert_eq!(run(&int, "-1234"), "-1230");
        let dec = mask(
            MaskRule::Round(5),
            Shape::Decimal {
                precision: 10,
                scale: 2,
            },
            false,
        );
        assert_eq!(run(&dec, "19.99"), "20.00");
        assert_eq!(run(&dec, "-12.50"), "-15.00");
        assert_eq!(run(&dec, "NaN"), "NaN");
        let float = mask(MaskRule::Round(2), Shape::Float, false);
        assert_eq!(run(&float, "7.2"), "8");
    }

    #[test]
    fn constants_nulls_and_fit_checks() {
        let text5 = Shape::Text { max_len: Some(5) };
        let c = mask(
            MaskRule::Constant(ConstantValue::Text("n/a".into())),
            text5.clone(),
            false,
        );
        assert_eq!(run(&c, "x"), "n/a");
        assert_eq!(c.apply(&key(), None, &[0; 32]).unwrap(), None);
        assert!(c.check(false).is_ok());
        let too_long = mask(
            MaskRule::Constant(ConstantValue::Text("far too long".into())),
            text5,
            false,
        );
        assert!(too_long.check(false).is_err());
        let n = mask(MaskRule::Null, Shape::Text { max_len: None }, false);
        assert_eq!(n.apply(&key(), Some("x"), &[0; 32]).unwrap(), None);
        assert!(n.check(false).is_err());
        assert!(n.check(true).is_ok());
        let text = Shape::Text { max_len: None };
        assert!(
            mask(MaskRule::ShiftDate(3), text, false)
                .check(true)
                .is_err()
        );
        assert!(
            mask(MaskRule::Round(0), Shape::Int { bits: 32 }, false)
                .check(true)
                .is_err()
        );
        assert!(
            mask(MaskRule::Hash, Shape::Bool, false)
                .check(true)
                .is_err()
        );
    }
}
