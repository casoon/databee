//! Synthetic, reference-preserving test data made from the model alone (package 13 B).
//!
//! Pure: no I/O, no database. The caller gives the entities in load order with a row plan and
//! a seed, then pulls the rows of one table after the other. Values come out in the text form
//! the readers produce for the project's dialect (what the `TableWriter` expects). The same
//! model, plan and seed always give the same rows: every value derives from a SHA-256 of the
//! seed and the stable ids of entity and column, the row number and the attempt.

use std::collections::{BTreeMap, HashSet};

use databee_model::{
    ColumnGen, ConstantValue, Diagnostic, Dialect, Entity, FakeKind, Field, Id, IntBits,
    LogicalType, Project, Severity, TypeKind, file_stem,
};
use sha2::{Digest, Sha256};

use crate::fake;
use crate::genchecks::{Bounds, parse_check};
use crate::mask::{civil_from_days, days_from_civil};
use crate::profile::{CYCLE, GEN_CHECK, GEN_NATIVE, GEN_OVERRIDE, GEN_REFERENCE, GEN_UNIQUE};

/// Default share of NULL in nullable columns, in percent.
pub const DEFAULT_NULL_SHARE: f64 = 10.0;
/// Tries per row to find a value combination that no earlier row has.
const ATTEMPTS: u32 = 200;
/// Spread of numbers without a range.
const SPAN: i128 = 10_000;

/// Receives the values of one generated row (the written columns, in order).
pub type RowSink<'a> = dyn FnMut(&[Option<String>]) -> Result<(), String> + 'a;

/// How many rows an entity gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowPlan {
    Fixed(u64),
    /// For each row of the parent (the first required foreign key to a generated table), a
    /// number of rows between `min` and `max`.
    PerParent {
        min: u64,
        max: u64,
    },
}

/// One entity to generate.
pub struct TablePlan<'a> {
    pub entity: &'a Entity,
    pub namespace: &'a str,
    pub qualified: String,
    pub rows: RowPlan,
    pub seed: u64,
    /// Percent of NULL in nullable columns.
    pub null_share: f64,
    /// Rules per column name.
    pub columns: BTreeMap<String, ColumnGen>,
    /// JSON path of the profile entry (`$.data[0]`), for diagnostics.
    pub path: String,
}

// ---------------------------------------------------------------------------------------------
// Randomness

fn digest(seed: u64, parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(seed.to_le_bytes());
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().into()
}

struct Rng(u64);

impl Rng {
    fn from_digest(d: &[u8; 32]) -> Rng {
        let a = u64::from_le_bytes(d[..8].try_into().expect("8 bytes"));
        let b = u64::from_le_bytes(d[8..16].try_into().expect("8 bytes"));
        Rng(a ^ b.rotate_left(32))
    }

    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        if n <= 1 { 0 } else { self.next() % n }
    }

    fn range(&mut self, lo: i128, hi: i128) -> i128 {
        let span = (hi - lo + 1) as u128;
        let wide = (u128::from(self.next()) << 64) | u128::from(self.next());
        lo + (wide % span) as i128
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The randomness of one cell.
struct Cell<'a> {
    digest: [u8; 32],
    rng: Rng,
    row: u64,
    name: &'a str,
}

impl<'a> Cell<'a> {
    fn new(seed: u64, entity: &Id, field: &Id, row: u64, attempt: u32, name: &'a str) -> Self {
        let d = digest(
            seed,
            &[
                entity.to_string().as_bytes(),
                field.to_string().as_bytes(),
                &row.to_le_bytes(),
                &attempt.to_le_bytes(),
            ],
        );
        Cell {
            rng: Rng::from_digest(&d),
            digest: d,
            row,
            name,
        }
    }

    fn item(&self, index: u64) -> Cell<'a> {
        let d = digest(0, &[&self.digest, &index.to_le_bytes()]);
        Cell {
            rng: Rng::from_digest(&d),
            digest: d,
            row: self.row,
            name: self.name,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Values

#[derive(Clone, Debug)]
enum Gen {
    /// Always NULL (a native type that cannot be made).
    Null,
    Bool,
    Int {
        lo: i128,
        hi: i128,
    },
    Decimal {
        scale: u32,
        lo: i128,
        hi: i128,
    },
    Float {
        lo: f64,
        hi: f64,
    },
    Text {
        max: Option<usize>,
        kind: Option<FakeKind>,
        unique: bool,
    },
    Bytes,
    Uuid,
    Date {
        lo: i64,
        hi: i64,
    },
    Time {
        tz: bool,
    },
    Timestamp {
        tz: bool,
        lo: i64,
        hi: i64,
    },
    Interval,
    Json,
    Inet,
    Macaddr,
    Array(Box<Gen>),
    Values(Vec<String>),
    Constant(String),
}

fn date_text(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn time_text(rng: &mut Rng) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        rng.below(24),
        rng.below(60),
        rng.below(60)
    )
}

fn decimal_text(unscaled: i128, scale: u32) -> String {
    if scale == 0 {
        return unscaled.to_string();
    }
    let unit = 10i128.pow(scale);
    let sign = if unscaled < 0 { "-" } else { "" };
    let abs = unscaled.abs();
    format!(
        "{sign}{}.{:0width$}",
        abs / unit,
        abs % unit,
        width = scale as usize
    )
}

fn array_quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Gen {
    fn render(&self, cell: &mut Cell) -> Result<String, String> {
        Ok(match self {
            Gen::Null => unreachable!("NULL columns are never rendered"),
            Gen::Bool => if cell.rng.below(2) == 0 { "t" } else { "f" }.to_owned(),
            Gen::Int { lo, hi } => cell.rng.range(*lo, *hi).to_string(),
            Gen::Decimal { scale, lo, hi } => decimal_text(cell.rng.range(*lo, *hi), *scale),
            Gen::Float { lo, hi } => format!("{:.2}", lo + cell.rng.unit() * (hi - lo)),
            Gen::Text { max, kind, unique } => text_value(cell, *max, *kind, *unique)?,
            Gen::Bytes => {
                let mut s = String::from("\\x");
                for _ in 0..8 {
                    s.push_str(&format!("{:02x}", cell.rng.below(256)));
                }
                s
            }
            Gen::Uuid => {
                let mut b: [u8; 16] = cell.digest[..16].try_into().expect("16 bytes");
                b[6] = (b[6] & 0x0f) | 0x40;
                b[8] = (b[8] & 0x3f) | 0x80;
                let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
                format!(
                    "{}-{}-{}-{}-{}",
                    &h[..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..]
                )
            }
            Gen::Date { lo, hi } => {
                date_text(cell.rng.range(i128::from(*lo), i128::from(*hi)) as i64)
            }
            Gen::Time { tz } => {
                format!(
                    "{}{}",
                    time_text(&mut cell.rng),
                    if *tz { "+00" } else { "" }
                )
            }
            Gen::Timestamp { tz, lo, hi } => {
                let day = cell.rng.range(i128::from(*lo), i128::from(*hi)) as i64;
                format!(
                    "{} {}{}",
                    date_text(day),
                    time_text(&mut cell.rng),
                    if *tz { "+00" } else { "" }
                )
            }
            Gen::Interval => format!("P{}DT{}H", cell.rng.below(30), cell.rng.below(24)),
            Gen::Json => format!(
                "{{\"id\":{},\"label\":\"{}\"}}",
                cell.row + 1,
                fake::generate(FakeKind::City, &cell.digest).to_lowercase()
            ),
            Gen::Inet => format!(
                "10.{}.{}.{}",
                cell.rng.below(256),
                cell.rng.below(256),
                1 + cell.rng.below(254)
            ),
            Gen::Macaddr => format!(
                "08:00:2b:{:02x}:{:02x}:{:02x}",
                cell.rng.below(256),
                cell.rng.below(256),
                cell.rng.below(256)
            ),
            Gen::Array(item) => {
                let n = 1 + cell.rng.below(3);
                let mut parts = Vec::new();
                for i in 0..n {
                    let mut sub = cell.item(i);
                    parts.push(array_quote(&item.render(&mut sub)?));
                }
                format!("{{{}}}", parts.join(","))
            }
            Gen::Values(list) => list[cell.rng.below(list.len() as u64) as usize].clone(),
            Gen::Constant(c) => c.clone(),
        })
    }
}

/// Text of a kind, or a sentence; in a unique column the row number makes it distinct. The
/// result fits `max` characters.
fn text_value(
    cell: &mut Cell,
    max: Option<usize>,
    kind: Option<FakeKind>,
    unique: bool,
) -> Result<String, String> {
    let n = cell.row + 1;
    let (head, tail) = match (kind, unique) {
        (None, true) => (format!("{}-", cell.name), n.to_string()),
        (None, false) => (fake::generate(FakeKind::Text, &cell.digest), String::new()),
        (Some(k), false) => (fake::generate(k, &cell.digest), String::new()),
        (Some(FakeKind::Email), true) => {
            let mail = fake::generate(FakeKind::Email, &cell.digest);
            let (local, domain) = mail.split_once('@').unwrap_or((&mail, "example.org"));
            (format!("{local}{n}"), format!("@{domain}"))
        }
        (Some(k), true) => (
            format!("{} ", fake::generate(k, &cell.digest)),
            n.to_string(),
        ),
    };
    let Some(max) = max else {
        return Ok(format!("{head}{tail}"));
    };
    let fixed = if unique && kind == Some(FakeKind::Email) {
        tail.chars().count() + n.to_string().len()
    } else {
        tail.chars().count()
    };
    if unique && fixed > max {
        return Err(format!(
            "a unique text column of {max} characters cannot hold {n} distinct values"
        ));
    }
    if unique && kind == Some(FakeKind::Email) {
        // Cut the local part, keep the number and the domain.
        let digits = n.to_string();
        let local = head.strip_suffix(&digits).unwrap_or(&head);
        let room = max - tail.chars().count() - digits.len();
        let local: String = local.chars().take(room).collect();
        return Ok(format!("{local}{digits}{tail}"));
    }
    let room = max - tail.chars().count();
    let head: String = head.chars().take(room).collect();
    Ok(format!("{head}{tail}"))
}

// ---------------------------------------------------------------------------------------------
// Types

fn ext_str<'a>(f: &'a Field, dialect: Dialect, key: &str) -> Option<&'a str> {
    f.extensions
        .0
        .get(dialect.as_str())
        .and_then(|e| e.data.get(key))
        .and_then(|v| v.as_str())
}

fn ext_flag(f: &Field, dialect: Dialect, key: &str) -> bool {
    f.extensions
        .0
        .get(dialect.as_str())
        .and_then(|e| e.data.get(key))
        .is_some_and(|v| v.as_bool() != Some(false))
}

/// A computed column: not written by any format. A SQL Server `rowversion` is set by the server.
fn is_computed(f: &Field, dialect: Dialect) -> bool {
    let data = f.extensions.0.get(dialect.as_str()).map(|e| &e.data);
    data.and_then(|d| d.get("generated")).is_some()
        || (dialect == Dialect::Mssql
            && data.and_then(|d| d.get("type")).and_then(|t| t.as_str()) == Some("rowversion"))
}

fn int_range(f: &Field, dialect: Dialect, bits: IntBits) -> (i128, i128) {
    let mut width: u32 = u8::from(bits).into();
    let mut unsigned = false;
    if dialect == Dialect::Mysql {
        unsigned = ext_flag(f, dialect, "unsigned");
        match ext_str(f, dialect, "type") {
            Some(t) if t.starts_with("tinyint") => width = 8,
            Some(t) if t.starts_with("mediumint") => width = 24,
            _ => {}
        }
    }
    if dialect == Dialect::Mssql && ext_str(f, dialect, "type") == Some("tinyint") {
        return (0, 255);
    }
    if unsigned {
        (0, (1i128 << width) - 1)
    } else {
        (-(1i128 << (width - 1)), (1i128 << (width - 1)) - 1)
    }
}

fn parse_day(text: &str) -> Option<i64> {
    let mut parts = text.get(..10)?.split('-');
    let y = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

fn constant_number(c: &ConstantValue) -> Option<f64> {
    match c {
        ConstantValue::Int(i) => Some(*i as f64),
        ConstantValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// Bounds from a `min`/`max` rule.
fn rule_bounds(rule: &ColumnGen) -> Result<Bounds, String> {
    let mut b = Bounds::default();
    for (value, upper) in [(&rule.min, false), (&rule.max, true)] {
        if let Some(v) = value {
            match constant_number(v) {
                Some(x) if upper => b.hi = Some(x),
                Some(x) => b.lo = Some(x),
                None => return Err("`min` and `max` are numbers here".to_owned()),
            }
        }
    }
    Ok(b)
}

fn day_bounds(rule: Option<&ColumnGen>) -> Result<(i64, i64), String> {
    let (mut lo, mut hi) = (days_from_civil(2015, 1, 1), days_from_civil(2024, 12, 31));
    if let Some(rule) = rule {
        for (value, upper) in [(&rule.min, false), (&rule.max, true)] {
            if let Some(v) = value {
                let day = match v {
                    ConstantValue::Text(t) => parse_day(t),
                    _ => None,
                }
                .ok_or_else(|| "`min` and `max` of a date are `\"YYYY-MM-DD\"`".to_owned())?;
                if upper {
                    hi = day;
                } else {
                    lo = day;
                }
            }
        }
    }
    if lo > hi {
        return Err("the range is empty (`min` is after `max`)".to_owned());
    }
    Ok((lo, hi))
}

/// The integer range of a column: the type, narrowed by the bounds; without bounds 0 to 10,000.
fn int_bounds(tlo: i128, thi: i128, b: &Bounds, sequential: bool) -> Result<(i128, i128), String> {
    let lo = b.lo.map(|x| {
        let c = x.ceil() as i128;
        if b.lo_strict && (x.fract() == 0.0) {
            c + 1
        } else {
            c
        }
    });
    let hi = b.hi.map(|x| {
        let f = x.floor() as i128;
        if b.hi_strict && (x.fract() == 0.0) {
            f - 1
        } else {
            f
        }
    });
    let lo = lo
        .unwrap_or(match hi {
            Some(h) if h < 0 => h - SPAN,
            _ if sequential => 1,
            _ => 0,
        })
        .clamp(tlo, thi);
    let hi = hi
        .unwrap_or(if sequential {
            thi
        } else {
            lo.saturating_add(SPAN)
        })
        .clamp(tlo, thi);
    if lo > hi {
        return Err(format!("no integer is left between {lo} and {hi}"));
    }
    Ok((lo, hi))
}

fn decimal_bounds(p: u32, s: u32, b: &Bounds) -> Result<(i128, i128), String> {
    let p = if p == 0 { 12 } else { p.min(30) };
    let max = 10i128.pow(p) - 1;
    let unit = 10f64.powi(s as i32);
    let scaled = |x: f64| (x * unit).round() as i128;
    let lo = b.lo.map(|x| scaled(x) + i128::from(b.lo_strict));
    let hi = b.hi.map(|x| scaled(x) - i128::from(b.hi_strict));
    let lo = lo
        .unwrap_or(match hi {
            Some(h) if h < 0 => h - SPAN * 10i128.pow(s),
            _ => 0,
        })
        .clamp(-max, max);
    let hi = hi
        .unwrap_or(lo.saturating_add(SPAN * 10i128.pow(s)))
        .clamp(-max, max);
    if lo > hi {
        return Err("the range leaves no value".to_owned());
    }
    Ok((lo, hi))
}

struct TypeCtx<'a> {
    project: &'a Project,
    dialect: Dialect,
}

impl TypeCtx<'_> {
    fn enum_values(&self, type_id: Id) -> Option<&Vec<String>> {
        self.project
            .types
            .iter()
            .find(|t| t.id == type_id)
            .and_then(|t| match &t.kind {
                TypeKind::Enum { values } => Some(values),
                _ => None,
            })
    }

    /// The generator of a type. `Err(None)` is a type that cannot be made, `Err(Some(why))` a
    /// range that leaves nothing.
    fn gen_for(
        &self,
        f: &Field,
        ty: &LogicalType,
        b: &Bounds,
        rule: Option<&ColumnGen>,
        unique: bool,
    ) -> Result<Gen, Option<String>> {
        let e = Some;
        let gen_ = match ty {
            LogicalType::Bool => Gen::Bool,
            LogicalType::Int { bits } => {
                let (tlo, thi) = int_range(f, self.dialect, *bits);
                let (lo, hi) = int_bounds(tlo, thi, b, false).map_err(e)?;
                Gen::Int { lo, hi }
            }
            LogicalType::Decimal { precision, scale } => {
                let (lo, hi) = decimal_bounds(*precision, *scale, b).map_err(e)?;
                Gen::Decimal {
                    scale: *scale,
                    lo,
                    hi,
                }
            }
            LogicalType::Float { .. } => Gen::Float {
                lo: b.lo.unwrap_or(if b.hi.is_some_and(|h| h < 0.0) {
                    b.hi.unwrap_or(0.0) - SPAN as f64
                } else {
                    0.0
                }),
                hi: b.hi.unwrap_or(b.lo.unwrap_or(0.0).max(0.0) + SPAN as f64),
            },
            LogicalType::Text { max_len } => {
                let kind = rule.and_then(|r| r.fake).or_else(|| {
                    fake::guess_kind(&f.name).or(f.sensitive.then_some(FakeKind::Text))
                });
                Gen::Text {
                    max: max_len.map(|n| n as usize),
                    kind,
                    unique,
                }
            }
            LogicalType::Bytes => Gen::Bytes,
            LogicalType::Uuid => Gen::Uuid,
            LogicalType::Date => {
                let (lo, hi) = day_bounds(rule).map_err(e)?;
                Gen::Date { lo, hi }
            }
            LogicalType::Time { tz } => Gen::Time { tz: *tz },
            LogicalType::Timestamp { tz } => {
                let (lo, hi) = day_bounds(rule).map_err(e)?;
                Gen::Timestamp { tz: *tz, lo, hi }
            }
            LogicalType::Interval => Gen::Interval,
            LogicalType::Json => Gen::Json,
            LogicalType::Array { item } => {
                let probe = Field {
                    ty: (**item).clone(),
                    ..f.clone()
                };
                Gen::Array(Box::new(self.gen_for(
                    &probe,
                    item,
                    &Bounds::default(),
                    None,
                    false,
                )?))
            }
            LogicalType::Enum { type_id } => {
                let values = self.enum_values(*type_id).ok_or(None)?;
                let values: Vec<String> = match &b.values {
                    Some(allowed) => values
                        .iter()
                        .filter(|v| allowed.contains(v))
                        .cloned()
                        .collect(),
                    None => values.clone(),
                };
                if values.is_empty() {
                    return Err(Some("the check leaves no enum value".to_owned()));
                }
                Gen::Values(values)
            }
            LogicalType::Native => self.native(f).ok_or(None)?,
            LogicalType::Object | LogicalType::Union { .. } => return Err(None),
        };
        // A list of allowed values from a check.
        if let (Some(values), true) = (
            &b.values,
            matches!(
                gen_,
                Gen::Text { .. } | Gen::Int { .. } | Gen::Decimal { .. } | Gen::Float { .. }
            ),
        ) {
            if values.is_empty() {
                return Err(Some("the checks leave no value".to_owned()));
            }
            return Ok(Gen::Values(values.clone()));
        }
        Ok(gen_)
    }

    /// Native types that are plain enough to make.
    fn native(&self, f: &Field) -> Option<Gen> {
        let ty = ext_str(f, self.dialect, "type").unwrap_or_default();
        let list = || {
            f.extensions
                .0
                .get(self.dialect.as_str())
                .and_then(|e| e.data.get("values"))
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty())
        };
        match self.dialect {
            Dialect::Postgres => match ty {
                "citext" | "name" => Some(Gen::Text {
                    max: None,
                    kind: fake::guess_kind(&f.name),
                    unique: false,
                }),
                "numeric" => Some(Gen::Decimal {
                    scale: 2,
                    lo: 0,
                    hi: 1_000_000,
                }),
                "inet" => Some(Gen::Inet),
                "macaddr" => Some(Gen::Macaddr),
                _ => None,
            },
            Dialect::Mysql => {
                if ty.starts_with("enum(") || ty.starts_with("set(") {
                    list().map(Gen::Values)
                } else if ty == "year" {
                    Some(Gen::Int { lo: 1990, hi: 2030 })
                } else {
                    ty.strip_prefix("bit(")
                        .and_then(|r| r.strip_suffix(')'))
                        .and_then(|n| n.parse::<u32>().ok())
                        .filter(|n| (1..=31).contains(n))
                        .map(|n| Gen::Int {
                            lo: 0,
                            hi: (1i128 << n) - 1,
                        })
                }
            }
            Dialect::Sqlite => match ext_str(f, self.dialect, "affinity") {
                Some("integer" | "numeric") => Some(Gen::Int { lo: 0, hi: SPAN }),
                Some("real") => Some(Gen::Float {
                    lo: 0.0,
                    hi: SPAN as f64,
                }),
                Some("text") => Some(Gen::Text {
                    max: None,
                    kind: fake::guess_kind(&f.name),
                    unique: false,
                }),
                Some("blob") => Some(Gen::Bytes),
                _ => None,
            },
            Dialect::Mongodb | Dialect::Mssql => None,
        }
    }
}

/// A constant of a rule as the text a value of the column has.
fn constant_text(c: &ConstantValue, base: &Gen) -> Result<String, String> {
    let max = match base {
        Gen::Text { max, .. } => *max,
        _ => None,
    };
    let text = match (c, base) {
        (ConstantValue::Bool(b), Gen::Bool) => if *b { "t" } else { "f" }.to_owned(),
        (ConstantValue::Int(i), Gen::Int { .. } | Gen::Float { .. } | Gen::Decimal { .. }) => {
            i.to_string()
        }
        (ConstantValue::Float(x), Gen::Float { .. }) => x.to_string(),
        (ConstantValue::Float(x), Gen::Decimal { scale, .. }) => format!("{x:.*}", *scale as usize),
        (ConstantValue::Int(i), Gen::Text { .. }) => i.to_string(),
        (
            ConstantValue::Text(t),
            Gen::Text { .. }
            | Gen::Uuid
            | Gen::Date { .. }
            | Gen::Time { .. }
            | Gen::Timestamp { .. }
            | Gen::Interval
            | Gen::Json
            | Gen::Bytes
            | Gen::Inet
            | Gen::Macaddr
            | Gen::Array(_),
        ) => t.clone(),
        (ConstantValue::Text(t), Gen::Values(list)) if list.contains(t) => t.clone(),
        (ConstantValue::Text(t), Gen::Values(_)) => {
            return Err(format!("`{t}` is not one of the allowed values"));
        }
        (c, _) => {
            return Err(format!(
                "the value {} does not fit the type of the column",
                match c {
                    ConstantValue::Bool(_) => "(a bool)",
                    ConstantValue::Int(_) => "(an integer)",
                    ConstantValue::Float(_) => "(a number)",
                    ConstantValue::Text(_) => "(a string)",
                }
            ));
        }
    };
    if let Some(max) = max
        && text.chars().count() > max
    {
        return Err(format!(
            "the value is longer than the column ({max} characters)"
        ));
    }
    if let (ConstantValue::Int(i), Gen::Int { lo, hi }) = (c, base)
        && !(*lo..=*hi).contains(&i128::from(*i))
    {
        return Err(format!("the value is outside the range {lo} to {hi}"));
    }
    Ok(text)
}

// ---------------------------------------------------------------------------------------------
// Plan

enum Src {
    /// `lo + row`: identity, serial and auto-increment columns, single integer keys.
    Seq {
        lo: i128,
        hi: i128,
    },
    /// `lo + position among the rows of the parent`.
    Pos {
        lo: i128,
        hi: i128,
    },
    /// Value of a foreign key (index into `fks`) at this position of its columns.
    Fk(usize, usize),
    Gen(Gen),
}

struct Col {
    field: usize,
    name: String,
    src: Src,
    nullable: bool,
    null_share: f64,
    field_id: Id,
}

enum Target {
    Table(usize),
    SelfRef,
    /// No row can be referenced: the key is NULL.
    Cut,
}

struct Fk {
    id: Id,
    /// Positions in `cols`.
    cols: Vec<usize>,
    target: Target,
    /// Positions in the target's `ref_cols`.
    target_pos: Vec<usize>,
    nullable: bool,
    /// The columns are a whole key, so each parent row is used at most once.
    one_to_one: bool,
    label: String,
}

struct Table<'a> {
    plan: TablePlan<'a>,
    cols: Vec<Col>,
    fks: Vec<Fk>,
    /// Positions in `cols` per unique key.
    uniques: Vec<Vec<usize>>,
    per_parent: Option<usize>,
    /// Positions in `cols` that foreign keys of generated tables reference.
    ref_cols: Vec<usize>,
    store: Vec<Option<String>>,
    count: u64,
    /// Columns that own a PostgreSQL sequence (identity or serial), as names.
    sequences: Vec<String>,
    usable: bool,
}

/// Generates the rows of a project's entities, table after table in load order.
pub struct Generator<'a> {
    tables: Vec<Table<'a>>,
}

fn model_file(namespace: &str, e: &Entity) -> String {
    format!(
        "schema/{}/{}.json",
        file_stem(namespace),
        file_stem(&e.name)
    )
}

impl<'a> Generator<'a> {
    /// Plans the tables (in load order) and reports what cannot be made as it is asked:
    /// `profile_file` is the file diagnostics about rules point at. The generator is usable
    /// only if none of the diagnostics is an error.
    pub fn new(
        project: &'a Project,
        profile_file: &str,
        plans: Vec<TablePlan<'a>>,
    ) -> (Generator<'a>, Vec<Diagnostic>) {
        let ctx = TypeCtx {
            project,
            dialect: project.dialect,
        };
        let mut diags = Vec::new();
        let order: Vec<Id> = plans.iter().map(|p| p.entity.id).collect();
        let mut tables: Vec<Table> = Vec::new();
        for (i, plan) in plans.into_iter().enumerate() {
            let table = prepare(&ctx, profile_file, i, &order, plan, &mut diags);
            tables.push(table);
        }
        // Which columns do foreign keys of other tables reference?
        let mut wanted: Vec<Vec<usize>> = vec![Vec::new(); tables.len()];
        let mut targets: Vec<Vec<(usize, Vec<usize>)>> = vec![Vec::new(); tables.len()];
        for (i, t) in tables.iter().enumerate() {
            for (k, fk) in t.fks.iter().enumerate() {
                let j = match fk.target {
                    Target::Table(j) => j,
                    Target::SelfRef => i,
                    Target::Cut => continue,
                };
                let fk_decl = t
                    .plan
                    .entity
                    .foreign_keys
                    .iter()
                    .find(|f| f.id == fk.id)
                    .expect("planned key exists");
                let target_entity = tables[j].plan.entity;
                let mut cols = Vec::new();
                for tf in &fk_decl.target_fields {
                    let pos = tables[j]
                        .cols
                        .iter()
                        .position(|c| target_entity.fields[c.field].id == *tf);
                    if let Some(pos) = pos {
                        cols.push(pos);
                        if !wanted[j].contains(&pos) {
                            wanted[j].push(pos);
                        }
                    }
                }
                targets[i].push((k, cols));
            }
        }
        for (i, t) in tables.iter_mut().enumerate() {
            t.ref_cols = std::mem::take(&mut wanted[i]);
            t.ref_cols.sort_unstable();
        }
        for (i, list) in targets.into_iter().enumerate() {
            for (k, cols) in list {
                let j = match tables[i].fks[k].target {
                    Target::Table(j) => j,
                    _ => i,
                };
                let pos: Vec<usize> = cols
                    .iter()
                    .map(|c| {
                        tables[j]
                            .ref_cols
                            .iter()
                            .position(|r| r == c)
                            .expect("wanted column")
                    })
                    .collect();
                tables[i].fks[k].target_pos = pos;
            }
        }
        (Generator { tables }, diags)
    }

    /// The indices of the fields a table writes (computed columns are left out of every format).
    pub fn written_fields(&self, table: usize) -> Vec<usize> {
        self.tables[table].cols.iter().map(|c| c.field).collect()
    }

    /// Columns of the table that own a PostgreSQL sequence, with the last value after
    /// generation (the number of rows).
    pub fn sequences(&self, table: usize) -> Vec<(String, i64)> {
        let t = &self.tables[table];
        if t.count == 0 {
            return Vec::new();
        }
        t.sequences
            .iter()
            .map(|c| (c.clone(), t.count as i64))
            .collect()
    }

    /// The number of rows a generated table got.
    pub fn rows(&self, table: usize) -> u64 {
        self.tables[table].count
    }

    /// Generates the rows of table `index` (after all tables before it) and passes each to
    /// `sink` as the values of the written columns. Returns the number of rows.
    pub fn generate_table(
        &mut self,
        index: usize,
        sink: &mut RowSink<'_>,
    ) -> Result<u64, Box<Diagnostic>> {
        let mut own: Vec<Option<String>> = Vec::new();
        let mut sets: Vec<HashSet<String>> = vec![HashSet::new(); self.tables[index].uniques.len()];
        let mut r = 0u64;
        let t = &self.tables[index];
        let fail = |message: String| {
            Box::new(
                Diagnostic::error(GEN_UNIQUE, message)
                    .with_target(t.plan.entity.id)
                    .with_file(model_file(t.plan.namespace, t.plan.entity)),
            )
        };
        match &t.plan.rows {
            RowPlan::Fixed(n) => {
                for _ in 0..*n {
                    self.emit(index, r, 0, None, &mut own, &mut sets, sink)?;
                    r += 1;
                }
            }
            RowPlan::PerParent { min, max } => {
                let k = t.per_parent.expect("checked in new");
                let Target::Table(j) = t.fks[k].target else {
                    return Err(fail("per_parent needs a parent table".to_owned()));
                };
                for p in 0..self.tables[j].count {
                    let d = digest(
                        t.plan.seed,
                        &[
                            t.plan.entity.id.to_string().as_bytes(),
                            b"per_parent",
                            &p.to_le_bytes(),
                        ],
                    );
                    let n = min + Rng::from_digest(&d).below(max - min + 1);
                    for pos in 0..n {
                        self.emit(index, r, pos, Some(p), &mut own, &mut sets, sink)?;
                        r += 1;
                    }
                }
            }
        }
        let t = &mut self.tables[index];
        t.store = own;
        t.count = r;
        Ok(r)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &self,
        index: usize,
        r: u64,
        pos: u64,
        parent: Option<u64>,
        own: &mut Vec<Option<String>>,
        sets: &mut [HashSet<String>],
        sink: &mut RowSink<'_>,
    ) -> Result<(), Box<Diagnostic>> {
        let t = &self.tables[index];
        for attempt in 0..ATTEMPTS {
            let row = self.make_row(index, r, pos, parent, attempt, own)?;
            let mut keys = Vec::new();
            let mut clash = false;
            for (set, cols) in sets.iter().zip(&t.uniques) {
                let parts: Option<Vec<&str>> = cols.iter().map(|&c| row[c].as_deref()).collect();
                let key = parts.map(|p| p.join("\u{1f}"));
                if let Some(k) = &key
                    && set.contains(k)
                {
                    clash = true;
                    break;
                }
                keys.push(key);
            }
            if clash {
                continue;
            }
            for (set, key) in sets.iter_mut().zip(keys) {
                if let Some(k) = key {
                    set.insert(k);
                }
            }
            for &c in &t.ref_cols {
                own.push(row[c].clone());
            }
            return sink(&row).map_err(|message| {
                Box::new(Diagnostic::error(GEN_UNIQUE, message).with_target(t.plan.entity.id))
            });
        }
        Err(Box::new(
            Diagnostic::error(
                GEN_UNIQUE,
                format!(
                    "`{}` cannot get {} distinct rows for its keys (row {} found no free combination after {ATTEMPTS} tries); lower `rows` or widen the key columns",
                    t.plan.qualified,
                    match &t.plan.rows {
                        RowPlan::Fixed(n) => n.to_string(),
                        RowPlan::PerParent { .. } => "that many".to_owned(),
                    },
                    r + 1
                ),
            )
            .with_target(t.plan.entity.id)
            .with_file(model_file(t.plan.namespace, t.plan.entity)),
        ))
    }

    fn make_row(
        &self,
        index: usize,
        r: u64,
        pos: u64,
        parent: Option<u64>,
        attempt: u32,
        own: &[Option<String>],
    ) -> Result<Vec<Option<String>>, Box<Diagnostic>> {
        let t = &self.tables[index];
        let e = t.plan.entity;
        let reference = |message: String, rule: &str| {
            Box::new(
                Diagnostic::error(rule, message)
                    .with_target(e.id)
                    .with_file(model_file(t.plan.namespace, e)),
            )
        };
        let mut picked: Vec<Option<Vec<Option<String>>>> = Vec::with_capacity(t.fks.len());
        for (k, fk) in t.fks.iter().enumerate() {
            let mut cell = Cell::new(t.plan.seed, &e.id, &fk.id, r, attempt, "");
            let designated = t.per_parent == Some(k);
            let null = fk.nullable && !designated && cell.rng.unit() * 100.0 < t.plan.null_share;
            let (count, store, width) = match fk.target {
                Target::Cut => {
                    picked.push(None);
                    continue;
                }
                Target::Table(j) => {
                    let p = &self.tables[j];
                    (p.count, &p.store[..], p.ref_cols.len())
                }
                Target::SelfRef => (r, own, t.ref_cols.len()),
            };
            if null {
                picked.push(None);
                continue;
            }
            if count == 0 {
                if fk.nullable {
                    picked.push(None);
                    continue;
                }
                let why = match fk.target {
                    Target::SelfRef => format!(
                        "the first row of `{}` needs a parent through the required key `{}`; make the column nullable (a self reference is a cycle of hard keys)",
                        t.plan.qualified, fk.label
                    ),
                    _ => format!(
                        "`{}` needs rows of the table `{}` points to through the required key `{}`, which has none",
                        t.plan.qualified, fk.label, fk.label
                    ),
                };
                return Err(reference(why, GEN_REFERENCE));
            }
            let p = if designated {
                parent.expect("per_parent rows carry their parent")
            } else if fk.one_to_one {
                if r >= count {
                    if fk.nullable {
                        picked.push(None);
                        continue;
                    }
                    return Err(reference(
                        format!(
                            "`{}` is one-to-one with its parent through `{}` and has more rows ({}) than the parent ({count})",
                            t.plan.qualified,
                            fk.label,
                            r + 1
                        ),
                        GEN_UNIQUE,
                    ));
                }
                r
            } else {
                cell.rng.below(count)
            };
            let base = p as usize * width;
            picked.push(Some(
                fk.target_pos
                    .iter()
                    .map(|&tp| store[base + tp].clone())
                    .collect(),
            ));
        }
        let mut out = Vec::with_capacity(t.cols.len());
        for col in &t.cols {
            let mut cell = Cell::new(t.plan.seed, &e.id, &col.field_id, r, attempt, &col.name);
            let value = match &col.src {
                Src::Fk(k, at) => picked[*k].as_ref().map(|v| v[*at].clone()).unwrap_or(None),
                Src::Seq { lo, hi } => Some(sequential(*lo, *hi, r, t, col)?),
                Src::Pos { lo, hi } => Some(sequential(*lo, *hi, pos, t, col)?),
                Src::Gen(Gen::Null) => None,
                Src::Gen(g) => {
                    if col.nullable && cell.rng.unit() * 100.0 < col.null_share {
                        None
                    } else {
                        Some(g.render(&mut cell).map_err(|m| {
                            reference(format!("column `{}`: {m}", col.name), GEN_UNIQUE)
                        })?)
                    }
                }
            };
            out.push(value);
        }
        Ok(out)
    }
}

fn sequential(lo: i128, hi: i128, n: u64, t: &Table, col: &Col) -> Result<String, Box<Diagnostic>> {
    let v = lo + i128::from(n);
    if v > hi {
        return Err(Box::new(
            Diagnostic::error(
                GEN_UNIQUE,
                format!(
                    "column `{}` of `{}` runs out of values at row {} (the type or check allows up to {hi})",
                    col.name,
                    t.plan.qualified,
                    n + 1
                ),
            )
            .with_target(t.plan.entity.id)
            .with_file(model_file(t.plan.namespace, t.plan.entity)),
        ));
    }
    Ok(v.to_string())
}

#[allow(clippy::too_many_lines)]
fn prepare<'a>(
    ctx: &TypeCtx,
    profile_file: &str,
    index: usize,
    order: &[Id],
    plan: TablePlan<'a>,
    diags: &mut Vec<Diagnostic>,
) -> Table<'a> {
    let e = plan.entity;
    let dialect = ctx.dialect;
    let file = model_file(plan.namespace, e);
    let at_field = |i: usize, rule: &str, severity: Severity, message: String| {
        Diagnostic::new(rule, severity, message)
            .with_target(e.id)
            .with_file(&file)
            .with_json_path(format!("$.fields[{i}]"))
    };
    let mut usable = true;

    // Checks: what they say about single columns.
    let names: Vec<&str> = e.fields.iter().map(|f| f.name.as_str()).collect();
    let mut bounds: BTreeMap<String, Bounds> = BTreeMap::new();
    for (i, check) in e.checks.iter().enumerate() {
        let expr = check
            .expr
            .canonical
            .as_deref()
            .unwrap_or(&check.expr.source);
        let parsed = parse_check(expr, &names);
        if !parsed.complete {
            diags.push(
                Diagnostic::new(
                    GEN_CHECK,
                    Severity::Warning,
                    format!(
                        "check `{}` ({expr}) is more than a range or `IN` list on one column; values are generated without it, so loading shows whether they pass",
                        check.name
                    ),
                )
                .with_target(e.id)
                .with_file(&file)
                .with_json_path(format!("$.checks[{i}]")),
            );
        }
        for (column, b) in parsed.columns {
            let entry = bounds.entry(column).or_default();
            if let Some(lo) = b.lo {
                entry.lo = Some(entry.lo.map_or(lo, |old| old.max(lo)));
                entry.lo_strict |= b.lo_strict;
            }
            if let Some(hi) = b.hi {
                entry.hi = Some(entry.hi.map_or(hi, |old| old.min(hi)));
                entry.hi_strict |= b.hi_strict;
            }
            if let Some(values) = b.values {
                entry.values = Some(match entry.values.take() {
                    Some(old) => old.into_iter().filter(|v| values.contains(v)).collect(),
                    None => values,
                });
            }
        }
    }

    let written: Vec<usize> = (0..e.fields.len())
        .filter(|&i| !is_computed(&e.fields[i], dialect))
        .collect();
    let pos_of = |field_idx: usize| written.iter().position(|&w| w == field_idx);
    let field_index = |id: &Id| e.fields.iter().position(|f| f.id == *id);

    // Keys (positions among the written columns).
    let mut uniques: Vec<Vec<usize>> = Vec::new();
    let mut add_unique = |ids: Vec<&Id>| {
        let cols: Option<Vec<usize>> = ids
            .into_iter()
            .map(|id| field_index(id).and_then(pos_of))
            .collect();
        if let Some(cols) = cols
            && !cols.is_empty()
            && !uniques.contains(&cols)
        {
            uniques.push(cols);
        }
    };
    if let Some(pk) = &e.primary_key {
        add_unique(pk.fields.iter().collect());
    }
    for k in &e.unique_keys {
        add_unique(k.fields.iter().collect());
    }
    for ix in e
        .indexes
        .iter()
        .filter(|i| i.unique && i.predicate.is_none())
    {
        let ids: Option<Vec<&Id>> = ix
            .parts
            .iter()
            .map(|p| match p {
                databee_model::IndexPart::Field(id) => Some(id),
                databee_model::IndexPart::Expr(_) => None,
            })
            .collect();
        if let Some(ids) = ids {
            add_unique(ids);
        }
    }

    // Foreign keys.
    let mut fks: Vec<Fk> = Vec::new();
    for fk in e.foreign_keys.iter().filter(|f| !f.is_inferred()) {
        let cols: Option<Vec<usize>> = fk
            .fields
            .iter()
            .map(|id| field_index(id).and_then(pos_of))
            .collect();
        let Some(cols) = cols else { continue };
        let nullable = fk
            .fields
            .iter()
            .all(|id| field_index(id).is_some_and(|i| e.fields[i].nullable));
        let label = fk.name.clone();
        let target_index = order.iter().position(|id| *id == fk.target_entity);
        let one_to_one = {
            let mut sorted = cols.clone();
            sorted.sort_unstable();
            uniques.iter().any(|u| {
                let mut s = u.clone();
                s.sort_unstable();
                s == sorted
            })
        };
        let target = match target_index {
            Some(j) if j < index => Target::Table(j),
            Some(j) if j == index => {
                if nullable {
                    Target::SelfRef
                } else {
                    diags.push(
                        Diagnostic::error(
                            CYCLE,
                            format!(
                                "`{}` references itself through the required key `{label}`; a self reference needs a nullable column to start from",
                                plan.qualified
                            ),
                        )
                        .with_target(e.id)
                        .with_file(&file),
                    );
                    usable = false;
                    Target::Cut
                }
            }
            Some(_) => {
                if nullable {
                    diags.push(
                        Diagnostic::new(
                            GEN_REFERENCE,
                            Severity::Info,
                            format!(
                                "`{}`: the key `{label}` is NULL in every row (its target is loaded later: a cycle broken at a nullable key)",
                                plan.qualified
                            ),
                        )
                        .with_target(e.id)
                        .with_file(&file),
                    );
                } else {
                    diags.push(
                        Diagnostic::error(
                            CYCLE,
                            format!(
                                "`{}` and the table its required key `{label}` points to reference each other through keys that are not nullable; no load order has the parent first",
                                plan.qualified
                            ),
                        )
                        .with_target(e.id)
                        .with_file(&file),
                    );
                    usable = false;
                }
                Target::Cut
            }
            None => {
                if nullable {
                    diags.push(
                        Diagnostic::new(
                            GEN_REFERENCE,
                            Severity::Warning,
                            format!(
                                "`{}`: the key `{label}` points to an entity that is not generated and is NULL in every row",
                                plan.qualified
                            ),
                        )
                        .with_target(e.id)
                        .with_file(&file),
                    );
                } else {
                    diags.push(
                        Diagnostic::error(
                            GEN_REFERENCE,
                            format!(
                                "`{}`: the required key `{label}` points to an entity that is not generated; add it to the profile so that every reference has a row",
                                plan.qualified
                            ),
                        )
                        .with_target(e.id)
                        .with_file(&file),
                    );
                    usable = false;
                }
                Target::Cut
            }
        };
        fks.push(Fk {
            id: fk.id,
            cols,
            target,
            target_pos: Vec::new(),
            nullable,
            one_to_one,
            label,
        });
    }

    // The parent of `per_parent`.
    let mut per_parent = None;
    if matches!(plan.rows, RowPlan::PerParent { .. }) {
        per_parent = fks
            .iter()
            .position(|f| matches!(f.target, Target::Table(_)) && !f.nullable)
            .or_else(|| {
                fks.iter()
                    .position(|f| matches!(f.target, Target::Table(_)))
            });
        if per_parent.is_none() {
            diags.push(
                Diagnostic::error(
                    GEN_REFERENCE,
                    format!(
                        "`{}` has `per_parent` but no foreign key to a generated parent that is loaded before it",
                        plan.qualified
                    ),
                )
                .with_file(profile_file)
                .with_json_path(format!("{}.generate.per_parent", plan.path)),
            );
            usable = false;
        }
    }
    let parent_cols: Vec<usize> = per_parent.map(|k| fks[k].cols.clone()).unwrap_or_default();

    // Columns.
    let single_unique: Vec<usize> = uniques
        .iter()
        .filter(|u| u.len() == 1)
        .map(|u| u[0])
        .collect();
    let mut cols: Vec<Col> = Vec::new();
    let mut sequences = Vec::new();
    for (cpos, &fi) in written.iter().enumerate() {
        let f = &e.fields[fi];
        let rule = plan.columns.get(&f.name);
        let b = bounds.get(&f.name).cloned().unwrap_or_default();
        let mut null_share = plan.null_share;
        let mut src: Option<Src> = None;
        let fk_at = fks
            .iter()
            .enumerate()
            .find_map(|(k, fk)| fk.cols.iter().position(|c| *c == cpos).map(|at| (k, at)));
        let sequence_like = match dialect {
            Dialect::Postgres => {
                ext_str(f, dialect, "identity").is_some()
                    || f.extensions
                        .0
                        .get("postgres")
                        .is_some_and(|x| x.data.get("sequence").is_some())
            }
            Dialect::Mysql => ext_flag(f, dialect, "auto_increment"),
            Dialect::Mssql => f
                .extensions
                .0
                .get("mssql")
                .is_some_and(|x| x.data.get("identity").is_some()),
            _ => false,
        };
        let key_json = format!("{}.columns.{}", plan.path, f.name);
        let rule_error = |message: String| {
            Diagnostic::error(
                GEN_OVERRIDE,
                format!("`{}.{}`: {message}", plan.qualified, f.name),
            )
            .with_file(profile_file)
            .with_json_path(&key_json)
        };
        if let Some(rule) = rule {
            if let Some(s) = rule.null_share {
                if !f.nullable && s > 0.0 {
                    diags.push(rule_error(
                        "`null_share` needs a nullable column".to_owned(),
                    ));
                    usable = false;
                }
                null_share = s;
            }
            let has_value_rule = rule.fake.is_some()
                || rule.constant.is_some()
                || !rule.values.is_empty()
                || rule.min.is_some()
                || rule.max.is_some();
            if has_value_rule && fk_at.is_some() {
                diags.push(rule_error(
                    "a foreign key column takes its value from the parent row; it cannot have a value rule".to_owned(),
                ));
                usable = false;
            } else if has_value_rule {
                let rb = rule_bounds(rule);
                let base = match &rb {
                    Ok(rb) => ctx.gen_for(f, &f.ty, rb, Some(rule), false),
                    Err(m) => Err(Some(m.clone())),
                };
                // A type the generator cannot make still takes a constant or a list of values.
                let base = match base {
                    Err(None) if rule.constant.is_some() || !rule.values.is_empty() => {
                        Ok(Gen::Text {
                            max: None,
                            kind: None,
                            unique: false,
                        })
                    }
                    other => other,
                };
                match base {
                    Err(why) => {
                        diags.push(rule_error(why.unwrap_or_else(|| {
                            "the type of the column cannot be generated; use `constant` or `values` only on a type that can".to_owned()
                        })));
                        usable = false;
                    }
                    Ok(base) => {
                        if rule.fake.is_some() && !matches!(base, Gen::Text { .. }) {
                            diags.push(rule_error("`fake` needs a text column".to_owned()));
                            usable = false;
                        } else if (rule.min.is_some() || rule.max.is_some())
                            && !matches!(
                                base,
                                Gen::Int { .. }
                                    | Gen::Decimal { .. }
                                    | Gen::Float { .. }
                                    | Gen::Date { .. }
                                    | Gen::Timestamp { .. }
                            )
                        {
                            diags.push(rule_error(
                                "`min` and `max` need a number, date or timestamp column"
                                    .to_owned(),
                            ));
                            usable = false;
                        } else if let Some(c) = &rule.constant {
                            match constant_text(c, &base) {
                                Ok(t) => src = Some(Src::Gen(Gen::Constant(t))),
                                Err(m) => {
                                    diags.push(rule_error(m));
                                    usable = false;
                                }
                            }
                        } else if !rule.values.is_empty() {
                            let list: Result<Vec<String>, String> = rule
                                .values
                                .iter()
                                .map(|v| constant_text(v, &base))
                                .collect();
                            match list {
                                Ok(l) => src = Some(Src::Gen(Gen::Values(l))),
                                Err(m) => {
                                    diags.push(rule_error(m));
                                    usable = false;
                                }
                            }
                        } else {
                            let unique = single_unique.contains(&cpos);
                            // Sequential integers with a range of the rule.
                            src = Some(match (&base, unique, &rb) {
                                (Gen::Int { .. }, true, Ok(rb)) => {
                                    let (tlo, thi) = match &f.ty {
                                        LogicalType::Int { bits } => int_range(f, dialect, *bits),
                                        _ => (i128::MIN / 2, i128::MAX / 2),
                                    };
                                    match int_bounds(tlo, thi, rb, true) {
                                        Ok((lo, hi)) => Src::Seq { lo, hi },
                                        Err(m) => {
                                            diags.push(rule_error(m));
                                            usable = false;
                                            Src::Gen(Gen::Null)
                                        }
                                    }
                                }
                                _ => Src::Gen(base),
                            });
                        }
                    }
                }
            }
        }
        if src.is_none() {
            if let Some((k, at)) = fk_at {
                src = Some(Src::Fk(k, at));
            } else if let LogicalType::Int { bits } = &f.ty
                && (sequence_like || single_unique.contains(&cpos))
            {
                let (tlo, thi) = int_range(f, dialect, *bits);
                match int_bounds(tlo, thi, &b, true) {
                    Ok((lo, hi)) => {
                        src = Some(Src::Seq { lo, hi });
                        if dialect == Dialect::Postgres && sequence_like {
                            sequences.push(f.name.clone());
                        }
                    }
                    Err(m) => {
                        diags.push(at_field(
                            fi,
                            GEN_CHECK,
                            Severity::Error,
                            format!("`{}.{}`: {m}", plan.qualified, f.name),
                        ));
                        usable = false;
                    }
                }
            } else if let (LogicalType::Int { bits }, true) = (
                &f.ty,
                !parent_cols.is_empty()
                    && uniques
                        .iter()
                        .any(|u| u.contains(&cpos) && parent_cols.iter().all(|p| u.contains(p))),
            ) {
                let (tlo, thi) = int_range(f, dialect, *bits);
                match int_bounds(tlo, thi, &b, true) {
                    Ok((lo, hi)) => src = Some(Src::Pos { lo, hi }),
                    Err(m) => {
                        diags.push(at_field(
                            fi,
                            GEN_CHECK,
                            Severity::Error,
                            format!("`{}.{}`: {m}", plan.qualified, f.name),
                        ));
                        usable = false;
                    }
                }
            } else {
                let unique = single_unique.contains(&cpos);
                match ctx.gen_for(f, &f.ty, &b, None, unique) {
                    Ok(g) => src = Some(Src::Gen(g)),
                    Err(Some(m)) => {
                        diags.push(at_field(
                            fi,
                            GEN_CHECK,
                            Severity::Error,
                            format!("`{}.{}`: {m}", plan.qualified, f.name),
                        ));
                        usable = false;
                    }
                    Err(None) => {
                        let what = match &f.ty {
                            LogicalType::Native => {
                                ext_str(f, dialect, "type").unwrap_or("native").to_owned()
                            }
                            other => format!("{other:?}"),
                        };
                        if f.nullable {
                            diags.push(at_field(
                                fi,
                                GEN_NATIVE,
                                Severity::Info,
                                format!(
                                    "`{}.{}` has the type `{what}`, which generated data cannot make: it is NULL in every row (`[data.columns]` can give it values)",
                                    plan.qualified, f.name
                                ),
                            ));
                            src = Some(Src::Gen(Gen::Null));
                        } else {
                            diags.push(at_field(
                                fi,
                                GEN_NATIVE,
                                Severity::Error,
                                format!(
                                    "`{}.{}` is required and has the type `{what}`, which generated data cannot make; give it a `constant` or `values` rule in `[data.columns]` or make it nullable",
                                    plan.qualified, f.name
                                ),
                            ));
                            usable = false;
                        }
                    }
                }
            }
        }
        cols.push(Col {
            field: fi,
            name: f.name.clone(),
            src: src.unwrap_or(Src::Gen(Gen::Null)),
            nullable: f.nullable,
            null_share,
            field_id: f.id,
        });
    }

    Table {
        plan,
        cols,
        fks,
        uniques,
        per_parent,
        ref_cols: Vec::new(),
        store: Vec::new(),
        count: 0,
        sequences,
        usable,
    }
}

impl Generator<'_> {
    /// Whether the plan of table `index` has no error.
    pub fn usable(&self, index: usize) -> bool {
        self.tables[index].usable
    }
}
