//! Target fit: scores a model against the capability matrices of PostgreSQL, MySQL/MariaDB,
//! SQLite, MongoDB and SQL Server. The score is deterministic: 100 points minus the deductions below, and every
//! deduction is listed with its reason.
//!
//! Method:
//! 1. The features the model uses are collected (`used_features`): objects that have a
//!    `Capability` (foreign keys, checks, enum types, partial and expression indexes, identity
//!    columns, generated columns, comments, full-text and spatial indexes, prefix indexes,
//!    unsigned integers, SET columns, extensions, several namespaces; for collections nested
//!    fields, union fields, arrays of objects and optional fields) and column types that
//!    are not equally available everywhere (arrays, JSON, UUID, time zones, intervals,
//!    booleans, dialect-native types).
//! 2. Each feature has a weight in points. A target that supports it fully loses nothing,
//!    one that supports it partially loses half the weight (rounded up), one that does not
//!    support it loses the whole weight. Capabilities come from the matrix of the adapter,
//!    type features from `TYPE_SUPPORT` below.
//!    A target that lacks the capability but has a documented alternative (`ALTERNATIVES`,
//!    e.g. a `tsvector` index for FULLTEXT) counts as partial.
//! 3. Access patterns of the domain overlay add deductions per target (`PATTERN_FIT`).
//!    A domain declares them in its description with a line `access: read-heavy, full-text`.
//! 4. The score is 100 minus all deductions, at least 0. Rating: 90 and more `excellent`,
//!    75 `good`, 55 `workable`, below `poor`.

use std::collections::BTreeMap;

use databee_adapter::{Capability, DatabaseAdapter, Support};
use databee_model::{Dialect, IndexPart, LogicalType, Mapping, Project, TypeKind};
use serde::Serialize;
use serde_json::Value;

use crate::ctx::ext_data;
use crate::report::Counts;
use crate::transform;

/// A feature of the model.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FeatureUse {
    pub feature: &'static str,
    pub count: usize,
    /// The first objects that use it.
    pub objects: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Deduction {
    pub feature: String,
    /// `full`, `partial`, `none`, or `pattern` for an access pattern.
    pub support: &'static str,
    pub points: u32,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TargetFit {
    pub dialect: Dialect,
    pub score: u32,
    pub rating: &'static str,
    pub deductions: Vec<Deduction>,
    /// The conversions a transformation to this dialect needs (without decisions). `None` for
    /// the dialect of the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversion: Option<Counts>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FitReport {
    pub model_dialect: Dialect,
    pub features: Vec<FeatureUse>,
    /// Access patterns found in the domain overlay.
    pub access_patterns: Vec<String>,
    /// Best first; equal scores are ordered postgres, mysql, sqlite, mongodb, mssql.
    pub targets: Vec<TargetFit>,
    pub recommendation: Dialect,
}

#[derive(Clone, Copy)]
enum Basis {
    Capability(Capability),
    /// Support of `[postgres, mysql, sqlite, mongodb, mssql]`: 2 full, 1 partial, 0 none.
    Type([u8; 5]),
}

/// Feature, weight and where its support comes from.
const FEATURES: &[(&str, u32, Basis)] = &[
    (
        "foreign keys",
        15,
        Basis::Capability(Capability::ForeignKey),
    ),
    ("check constraints", 6, Basis::Capability(Capability::Check)),
    ("enum types", 6, Basis::Capability(Capability::EnumType)),
    (
        "partial indexes",
        8,
        Basis::Capability(Capability::PartialIndex),
    ),
    (
        "expression indexes",
        6,
        Basis::Capability(Capability::ExpressionIndex),
    ),
    (
        "identity columns",
        8,
        Basis::Capability(Capability::Identity),
    ),
    (
        "generated columns",
        6,
        Basis::Capability(Capability::GeneratedColumn),
    ),
    ("comments", 2, Basis::Capability(Capability::Comment)),
    (
        "full-text indexes",
        6,
        Basis::Capability(Capability::FulltextIndex),
    ),
    (
        "spatial indexes",
        6,
        Basis::Capability(Capability::SpatialIndex),
    ),
    (
        "prefix indexes",
        3,
        Basis::Capability(Capability::PrefixIndex),
    ),
    (
        "unsigned integers",
        3,
        Basis::Capability(Capability::UnsignedInt),
    ),
    ("set columns", 3, Basis::Capability(Capability::SetType)),
    ("extensions", 6, Basis::Capability(Capability::Extension)),
    ("domain types", 4, Basis::Capability(Capability::Domain)),
    (
        "several namespaces",
        8,
        Basis::Capability(Capability::Namespace),
    ),
    // Document features (collections).
    (
        "nested fields",
        6,
        Basis::Capability(Capability::NestedField),
    ),
    ("union fields", 6, Basis::Capability(Capability::UnionField)),
    (
        "arrays of objects",
        6,
        Basis::Capability(Capability::ArrayField),
    ),
    (
        "optional fields",
        3,
        Basis::Capability(Capability::OptionalField),
    ),
    // Type features, by [postgres, mysql, sqlite, mongodb, mssql].
    ("array columns", 8, Basis::Type([2, 1, 1, 2, 0])),
    ("JSON columns", 3, Basis::Type([2, 2, 1, 2, 1])),
    ("UUID columns", 2, Basis::Type([2, 1, 1, 1, 2])),
    (
        "time zone aware timestamps",
        4,
        Basis::Type([2, 1, 1, 2, 1]),
    ),
    ("interval columns", 4, Basis::Type([2, 0, 0, 0, 0])),
    ("boolean columns", 1, Basis::Type([2, 1, 1, 2, 1])),
];

/// Alternatives a target offers for a feature its matrix does not claim; such a feature counts
/// as partially supported.
const ALTERNATIVES: &[(&str, Dialect, &str)] = &[
    (
        "full-text indexes",
        Dialect::Postgres,
        "tsvector with a GIN index; queries change",
    ),
    (
        "full-text indexes",
        Dialect::Sqlite,
        "an FTS5 virtual table; queries change",
    ),
    (
        "spatial indexes",
        Dialect::Postgres,
        "PostGIS (extension) with a GiST index",
    ),
    ("set columns", Dialect::Postgres, "text[] with a check"),
    (
        "set columns",
        Dialect::Sqlite,
        "text with the comma separated members",
    ),
    (
        "unsigned integers",
        Dialect::Postgres,
        "a wider signed type or numeric",
    ),
    (
        "unsigned integers",
        Dialect::Sqlite,
        "a plain integer without the sign restriction",
    ),
    (
        "prefix indexes",
        Dialect::Postgres,
        "an index on left(column, n) or on the whole column",
    ),
    (
        "prefix indexes",
        Dialect::Sqlite,
        "an index on the whole column",
    ),
    ("enum types", Dialect::Sqlite, "text with a check"),
    (
        "partial indexes",
        Dialect::Mysql,
        "an index on a generated column",
    ),
    (
        "nested fields",
        Dialect::Postgres,
        "a jsonb column; the nested fields lose their declared types",
    ),
    (
        "nested fields",
        Dialect::Mysql,
        "a JSON column; the nested fields lose their declared types",
    ),
    (
        "nested fields",
        Dialect::Sqlite,
        "a JSON text column; the nested fields lose their declared types",
    ),
    (
        "union fields",
        Dialect::Postgres,
        "a jsonb column, or text and a decision per field",
    ),
    (
        "union fields",
        Dialect::Mysql,
        "a JSON column, or text and a decision per field",
    ),
    (
        "union fields",
        Dialect::Sqlite,
        "a column without STRICT admits values of any type",
    ),
    (
        "arrays of objects",
        Dialect::Postgres,
        "a jsonb column or a child table with a foreign key and an ordinal column",
    ),
    (
        "arrays of objects",
        Dialect::Mysql,
        "a JSON column or a child table",
    ),
    (
        "arrays of objects",
        Dialect::Sqlite,
        "a JSON text column or a child table",
    ),
    (
        "optional fields",
        Dialect::Postgres,
        "a nullable column; absent and null become one NULL",
    ),
    (
        "optional fields",
        Dialect::Mysql,
        "a nullable column; absent and null become one NULL",
    ),
    (
        "optional fields",
        Dialect::Sqlite,
        "a nullable column; absent and null become one NULL",
    ),
    (
        "full-text indexes",
        Dialect::Mssql,
        "SQL Server full-text search (a catalog and a full-text index, not modeled by databee); queries change",
    ),
    (
        "spatial indexes",
        Dialect::Mssql,
        "geometry and geography columns with a spatial index (not modeled by databee)",
    ),
    ("enum types", Dialect::Mssql, "nvarchar with a check"),
    (
        "set columns",
        Dialect::Mssql,
        "nvarchar with the comma separated members",
    ),
    (
        "unsigned integers",
        Dialect::Mssql,
        "a wider signed type or decimal",
    ),
    (
        "prefix indexes",
        Dialect::Mssql,
        "an index on a computed column with left(column, n), or on the whole column",
    ),
    (
        "expression indexes",
        Dialect::Mssql,
        "an index on a computed column",
    ),
    (
        "domain types",
        Dialect::Mssql,
        "an alias type (CREATE TYPE ... FROM; not modeled by databee)",
    ),
    (
        "nested fields",
        Dialect::Mssql,
        "an nvarchar(max) column with JSON; the nested fields lose their declared types",
    ),
    (
        "union fields",
        Dialect::Mssql,
        "an nvarchar(max) column with JSON, or text and a decision per field",
    ),
    (
        "arrays of objects",
        Dialect::Mssql,
        "an nvarchar(max) column with JSON or a child table",
    ),
    (
        "optional fields",
        Dialect::Mssql,
        "a nullable column; absent and null become one NULL",
    ),
];

/// Weight of types that only the dialect of the model has (native types).
const NATIVE_WEIGHT: u32 = 5;

/// Deduction per access pattern: `[postgres, mysql, sqlite, mongodb, mssql]`.
const PATTERN_FIT: &[(&str, [u32; 5], &str)] = &[
    (
        "read-heavy",
        [0, 0, 0, 0, 0],
        "every system serves reads well",
    ),
    (
        "write-heavy",
        [0, 2, 12, 0, 0],
        "SQLite has a single writer",
    ),
    (
        "high-concurrency",
        [0, 3, 20, 0, 0],
        "SQLite serializes writers; MySQL scales less well under mixed load",
    ),
    (
        "analytics",
        [0, 8, 12, 8, 2],
        "complex aggregations and parallel scans favor PostgreSQL; SQL Server is close with columnstore and window functions; MongoDB has the aggregation pipeline but no SQL joins and window functions",
    ),
    (
        "full-text",
        [2, 4, 10, 4, 4],
        "PostgreSQL tsvector is richer than MySQL FULLTEXT, SQL Server full-text search (a separate component) and MongoDB text indexes; SQLite needs FTS virtual tables",
    ),
    (
        "spatial",
        [0, 4, 15, 2, 2],
        "PostGIS is the most complete; SQL Server has geometry and geography types with spatial indexes; MongoDB has 2dsphere indexes; SQLite has no spatial indexes",
    ),
    (
        "document",
        [0, 3, 8, 0, 6],
        "JSONB with GIN indexes is strong document support; SQL Server has JSON functions over nvarchar without a JSON type or index; MongoDB is built for documents",
    ),
    (
        "embedded",
        [12, 12, 0, 12, 12],
        "an embedded or single-user database needs no server",
    ),
];

/// The databases the fit scores; the pattern table has one column for each.
const FIT_TARGETS: [Dialect; 5] = [
    Dialect::Postgres,
    Dialect::Mysql,
    Dialect::Sqlite,
    Dialect::Mongodb,
    Dialect::Mssql,
];

fn index_of(d: Dialect) -> usize {
    match d {
        Dialect::Postgres => 0,
        Dialect::Mysql => 1,
        Dialect::Sqlite => 2,
        Dialect::Mongodb => 3,
        Dialect::Mssql => 4,
    }
}

fn capabilities(d: Dialect) -> databee_adapter::CapabilitySet {
    match d {
        Dialect::Postgres => databee_postgres::PostgresAdapter.capabilities(),
        Dialect::Mysql => databee_mysql::MysqlAdapter::default().capabilities(),
        Dialect::Sqlite => databee_sqlite::SqliteAdapter.capabilities(),
        Dialect::Mongodb => databee_mongodb::MongodbAdapter.capabilities(),
        Dialect::Mssql => databee_mssql::MssqlAdapter.capabilities(),
    }
}

struct Collector {
    uses: BTreeMap<&'static str, Vec<String>>,
}

impl Collector {
    fn add(&mut self, feature: &'static str, object: String) {
        self.uses.entry(feature).or_default().push(object);
    }
}

fn is_true(ext: &serde_json::Map<String, Value>, key: &str) -> bool {
    ext.get(key) == Some(&Value::Bool(true))
}

fn has_key(ext: &serde_json::Map<String, Value>, key: &str) -> bool {
    ext.contains_key(key)
}

/// The features of one field and, recursively, of its nested fields.
fn visit_field(c: &mut Collector, d: Dialect, f: &databee_model::Field, name: String) {
    let x = ext_data(&f.extensions, d);
    if f.comment.is_some() {
        c.add("comments", name.clone());
    }
    if has_key(&x, "identity")
        || is_true(&x, "auto_increment")
        || is_true(&x, "autoincrement")
        || has_key(&x, "sequence")
    {
        c.add("identity columns", name.clone());
    }
    if has_key(&x, "generated") {
        c.add("generated columns", name.clone());
    }
    if is_true(&x, "unsigned") {
        c.add("unsigned integers", name.clone());
    }
    let native_type = x
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    match &f.ty {
        LogicalType::Array { item } if **item == LogicalType::Object => {
            c.add("arrays of objects", name.clone());
        }
        LogicalType::Array { .. } => c.add("array columns", name.clone()),
        LogicalType::Object => {
            if !f.children.is_empty() {
                c.add("nested fields", name.clone());
            }
        }
        LogicalType::Union { .. } => c.add("union fields", name.clone()),
        LogicalType::Json => c.add("JSON columns", name.clone()),
        LogicalType::Uuid => c.add("UUID columns", name.clone()),
        LogicalType::Timestamp { tz: true } | LogicalType::Time { tz: true } => {
            c.add("time zone aware timestamps", name.clone());
        }
        LogicalType::Interval => c.add("interval columns", name.clone()),
        LogicalType::Bool => c.add("boolean columns", name.clone()),
        LogicalType::Enum { .. } => {}
        LogicalType::Native => {
            if native_type.starts_with("set(") {
                c.add("set columns", name.clone());
            } else if native_type.starts_with("enum(") {
                c.add("enum types", name.clone());
            } else {
                c.add("native types", name.clone());
            }
        }
        _ => {}
    }
    if f.optional {
        c.add("optional fields", name.clone());
    }
    for child in &f.children {
        visit_field(c, d, child, format!("{name}.{}", child.name));
    }
}

/// The features the model uses.
pub fn used_features(p: &Project) -> Vec<FeatureUse> {
    let d = p.dialect;
    let mut c = Collector {
        uses: BTreeMap::new(),
    };
    let ns_name = |id| {
        p.namespaces
            .iter()
            .find(|n| n.id == id)
            .map_or("", |n| n.name.as_str())
    };
    if p.namespaces.len() > 1 {
        c.add(
            "several namespaces",
            p.namespaces
                .iter()
                .map(|n| n.name.clone())
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    for t in &p.types {
        match &t.kind {
            TypeKind::Enum { .. } => c.add("enum types", t.name.clone()),
            TypeKind::Domain { .. } => c.add("domain types", t.name.clone()),
        }
    }
    let pe = ext_data(&p.extensions, d);
    if pe
        .get("extensions")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        c.add("extensions", "project".into());
    }
    for e in &p.entities {
        let table = format!("{}.{}", ns_name(e.namespace), e.name);
        if e.comment.is_some() {
            c.add("comments", table.clone());
        }
        // An inferred reference is no constraint.
        if e.foreign_keys.iter().any(|k| !k.is_inferred()) {
            c.add("foreign keys", table.clone());
        }
        if !e.checks.is_empty() {
            c.add("check constraints", table.clone());
        }
        for f in &e.fields {
            visit_field(&mut c, d, f, format!("{table}.{}", f.name));
        }
        for i in &e.indexes {
            let name = format!("{table}.{}", i.name);
            let x = ext_data(&i.extensions, d);
            let method = x
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_uppercase();
            if i.predicate.is_some() {
                c.add("partial indexes", name.clone());
            }
            if i.parts.iter().any(|p| matches!(p, IndexPart::Expr(_))) {
                c.add("expression indexes", name.clone());
            }
            if method == "FULLTEXT" || x.get("kind").and_then(Value::as_str) == Some("text") {
                c.add("full-text indexes", name.clone());
            }
            if method == "SPATIAL" {
                c.add("spatial indexes", name.clone());
            }
            if x.get("parts")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|p| p.get("prefix").is_some()))
            {
                c.add("prefix indexes", name.clone());
            }
        }
    }
    let mut out: Vec<FeatureUse> = c
        .uses
        .into_iter()
        .map(|(feature, objects)| FeatureUse {
            feature,
            count: objects.len(),
            objects: objects.into_iter().take(4).collect(),
        })
        .collect();
    out.sort_by_key(|f| f.feature);
    out
}

/// Access patterns declared in the domain overlay (`access: tag, tag` in a description).
pub fn access_patterns(p: &Project) -> (Vec<String>, Vec<String>) {
    let mut known = Vec::new();
    let mut unknown = Vec::new();
    let Some(overlay) = &p.domains else {
        return (known, unknown);
    };
    for dom in &overlay.domains {
        let Some(desc) = &dom.description else {
            continue;
        };
        for line in desc.lines() {
            let Some(rest) = line.trim().strip_prefix("access:") else {
                continue;
            };
            for tag in rest
                .split(',')
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
            {
                if PATTERN_FIT.iter().any(|(name, _, _)| *name == tag) {
                    known.push(format!("{}: {tag}", dom.name));
                } else {
                    unknown.push(format!("{}: {tag}", dom.name));
                }
            }
        }
    }
    (known, unknown)
}

fn rating(score: u32) -> &'static str {
    match score {
        90.. => "excellent",
        75..=89 => "good",
        55..=74 => "workable",
        _ => "poor",
    }
}

fn support_name(level: u8) -> &'static str {
    match level {
        2 => "full",
        1 => "partial",
        _ => "none",
    }
}

fn describe_objects(u: &FeatureUse) -> String {
    let more = if u.count > u.objects.len() {
        format!(", ... {} in all", u.count)
    } else {
        String::new()
    };
    format!("{}{more}", u.objects.join(", "))
}

/// SQL Server is a source of the transformation into PostgreSQL only, never a target.
fn transformable(from: Dialect, to: Dialect) -> bool {
    to != Dialect::Mssql && (from != Dialect::Mssql || to == Dialect::Postgres)
}

/// Scores `p` for every dialect.
pub fn fit(p: &Project) -> FitReport {
    let features = used_features(p);
    let (patterns, _unknown) = access_patterns(p);
    let mut targets = Vec::new();
    for d in FIT_TARGETS {
        let caps = capabilities(d);
        let mut deductions = Vec::new();
        for u in &features {
            let level: u8;
            let weight: u32;
            let note: String;
            if u.feature == "native types" {
                weight = NATIVE_WEIGHT;
                level = if d == p.dialect { 2 } else { 0 };
                note = "types only the source dialect has".into();
            } else {
                let Some((_, w, basis)) = FEATURES.iter().find(|(n, _, _)| *n == u.feature) else {
                    continue;
                };
                weight = *w;
                match basis {
                    Basis::Capability(cap) => match caps.get(cap) {
                        Some(Support::Full) => {
                            level = 2;
                            note = String::new();
                        }
                        Some(Support::Partial { note: n }) => {
                            level = 1;
                            note = n.clone();
                        }
                        _ => {
                            level = 0;
                            note = String::new();
                        }
                    },
                    Basis::Type(table) => {
                        level = table[index_of(d)];
                        note = match (u.feature, d, level) {
                            ("array columns", Dialect::Mysql | Dialect::Sqlite, 1) => {
                                "stored as JSON".to_owned()
                            }
                            ("JSON columns", Dialect::Sqlite, 1) => "stored as text".to_owned(),
                            ("UUID columns", Dialect::Mysql, 1) => "char(36)".to_owned(),
                            ("UUID columns", Dialect::Sqlite, 1) => "text".to_owned(),
                            ("time zone aware timestamps", Dialect::Mysql, 1) => {
                                "UTC only, no stored zone".to_owned()
                            }
                            ("time zone aware timestamps", Dialect::Sqlite, 1) => {
                                "stored as text".to_owned()
                            }
                            ("UUID columns", Dialect::Mongodb, 1) => {
                                "binary data of subtype 4".to_owned()
                            }
                            ("boolean columns", Dialect::Mysql | Dialect::Sqlite, 1) => {
                                "stored as 0 and 1".to_owned()
                            }
                            ("boolean columns", Dialect::Mssql, 1) => {
                                "bit, no true and false literals".to_owned()
                            }
                            ("JSON columns", Dialect::Mssql, 1) => {
                                "nvarchar(max) with an ISJSON check, no JSON type".to_owned()
                            }
                            ("time zone aware timestamps", Dialect::Mssql, 1) => {
                                "datetimeoffset keeps an offset, not a zone".to_owned()
                            }
                            _ => String::new(),
                        };
                    }
                }
            }
            let (level, note) = match ALTERNATIVES
                .iter()
                .find(|(f, dialect, _)| *f == u.feature && *dialect == d)
            {
                Some((_, _, alt)) if level == 0 => (1, (*alt).to_owned()),
                _ => (level, note),
            };
            let points = match level {
                2 => 0,
                1 => weight.div_ceil(2),
                _ => weight,
            };
            let mut reason = format!(
                "{} ({}): {}",
                u.feature,
                describe_objects(u),
                match level {
                    2 => format!("fully supported by {d}"),
                    1 => format!("partly supported by {d}"),
                    _ => format!("not supported by {d}"),
                }
            );
            if !note.is_empty() {
                reason.push_str(&format!(" ({note})"));
            }
            if points > 0 {
                reason.push_str(&format!(", -{points}"));
            }
            deductions.push(Deduction {
                feature: u.feature.to_owned(),
                support: support_name(level),
                points,
                reason,
            });
        }
        for pat in &patterns {
            let tag = pat.rsplit(": ").next().unwrap_or("");
            if let Some((_, pts, why)) = PATTERN_FIT.iter().find(|(n, _, _)| *n == tag) {
                let points = pts[index_of(d)];
                deductions.push(Deduction {
                    feature: format!("access pattern {pat}"),
                    support: "pattern",
                    points,
                    reason: format!(
                        "access pattern {pat}: {why}{}",
                        if points > 0 {
                            format!(", -{points}")
                        } else {
                            String::new()
                        }
                    ),
                });
            }
        }
        let total: u32 = deductions.iter().map(|d| d.points).sum();
        let score = 100u32.saturating_sub(total);
        let conversion = (d != p.dialect && transformable(p.dialect, d))
            .then(|| transform(p, d, &Mapping::default()).report.counts);
        targets.push(TargetFit {
            dialect: d,
            score,
            rating: rating(score),
            deductions,
            conversion,
        });
    }
    targets.sort_by_key(|t| (std::cmp::Reverse(t.score), index_of(t.dialect)));
    let recommendation = targets[0].dialect;
    FitReport {
        model_dialect: p.dialect,
        features,
        access_patterns: patterns,
        targets,
        recommendation,
    }
}

impl FitReport {
    pub fn render_text(&self) -> String {
        let mut out = format!(
            "Target fit of the {} model: recommended {}\n",
            self.model_dialect, self.recommendation
        );
        if !self.access_patterns.is_empty() {
            out.push_str(&format!(
                "Access patterns: {}\n",
                self.access_patterns.join("; ")
            ));
        }
        for t in &self.targets {
            out.push_str(&format!("\n{}: {} ({})\n", t.dialect, t.score, t.rating));
            for d in &t.deductions {
                out.push_str(&format!("  {}\n", d.reason));
            }
            if let Some(c) = &t.conversion {
                out.push_str(&format!(
                    "  conversion without decisions: {} exact, {} equivalent, {} lossy, {} open decisions, {} unsupported\n",
                    c.exact, c.equivalent, c.lossy, c.manual, c.unsupported
                ));
            }
        }
        out
    }
}
