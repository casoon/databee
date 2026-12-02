//! The conversion report: one entry per converted object, with class, reason and location.

use databee_model::{Diagnostic, Dialect, Id, Severity};
use serde::Serialize;

/// How faithful a conversion is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Same meaning and same values.
    Exact,
    /// Another construct with the same meaning; values are kept (possibly through a value rule).
    Equivalent,
    /// Meaning, values or behavior are reduced. The conversion is done and reported.
    Lossy,
    /// A decision is open: the model holds a placeholder until the mapping decides.
    Manual,
    /// The target has no counterpart and no mapping can create one; the object is left out.
    Unsupported,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Exact => "exact",
            Class::Equivalent => "equivalent",
            Class::Lossy => "lossy",
            Class::Manual => "manual",
            Class::Unsupported => "unsupported",
        }
    }
}

/// One conversion of one object.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Conversion {
    /// `DB-TRF-*`, see `RULES`.
    pub code: &'static str,
    pub class: Class,
    /// `namespace.table`, `namespace.table.column`, `namespace.table.index`, with `#aspect`
    /// for a part of an object (`#default`, `#generated`, `#part1`). Keys of
    /// `[expressions]` in the mapping are these paths.
    pub object: String,
    pub message: String,
    /// Project file of the source object and the JSON pointer inside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json_path: Option<String>,
    /// Model ID of the object (the same in the target).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Id>,
    /// The mapping decision that applies (or that resolves a `Manual` entry).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<&'static str>,
    /// The values that resolve a `Manual` entry.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<&'static str>,
    /// The original expression, kept for `Manual` expressions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    /// What the transformation would pick and why (document transformations); the decision
    /// stays explicit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
}

/// Rule catalog: code and one-line description.
pub const RULES: &[(&str, &str)] = &[
    (TYPE, "Column type converted"),
    (
        IDENTITY,
        "AUTO_INCREMENT or autoincrement converted to an identity column",
    ),
    (DEFAULT, "Default expression converted"),
    (CHECK, "Check expression converted or left out"),
    (GENERATED, "Generated column converted"),
    (ENUM, "ENUM column converted (decision enum_strategy)"),
    (SET, "SET column converted (decision set_strategy)"),
    (TINYINT1, "TINYINT(1) column converted (decision tinyint1)"),
    (
        BIGINT_UNSIGNED,
        "BIGINT UNSIGNED column converted (decision bigint_unsigned)",
    ),
    (ZERO_DATE, "Zero dates (decision zero_date)"),
    (DATETIME, "DATETIME and time zones (decision datetime)"),
    (
        CASE_INSENSITIVE_UNIQUE,
        "Unique key over a case-insensitive collation (decision case_insensitive_unique)",
    ),
    (
        PREFIX_INDEX,
        "Index with a prefix length (decision prefix_index)",
    ),
    (FULLTEXT, "FULLTEXT index (decision fulltext)"),
    (SPATIAL, "Geometry type or SPATIAL index (decision spatial)"),
    (INDEX, "Index converted"),
    (
        RENAMED,
        "Name changed to stay unique or within the length limit",
    ),
    (
        DROPPED,
        "Native property of the source that the target model does not carry",
    ),
    (COMMENT, "Comment left out"),
    (
        FOREIGN_KEY,
        "Foreign key converted or inconsistent after conversion",
    ),
    (
        UNSUPPORTED,
        "Object or feature without a counterpart in the target",
    ),
    (NAMESPACE, "Namespace converted"),
    (
        COLLATION,
        "Text comparison of the source collation differs in the target",
    ),
    (EXPRESSION, "Expression that cannot be translated"),
    (SAME_DIALECT, "Source and target dialect are the same"),
    (MAPPING, "Mapping entry that matches nothing"),
    (
        EMBEDDED,
        "Embedded object or array of a document converted (decision embedded)",
    ),
    (
        UNION,
        "Field with values of several types converted (decision union)",
    ),
    (OBJECT_ID, "ObjectId converted (decision object_id)"),
    (
        REFERENCE,
        "Inferred or declared reference converted (decision reference_fk)",
    ),
    (
        PRESENCE,
        "A field that may be absent and null at once; absent and null are one NULL",
    ),
    (
        RELATIONSHIP,
        "Relationship between tables converted into documents (decision relationship)",
    ),
    (DOCUMENT_KEY, "Primary key and `_id` of a collection"),
    (
        MONEY,
        "money or smallmoney column converted (decision money)",
    ),
    (TINYINT, "tinyint column converted (decision tinyint_range)"),
    (
        ROWVERSION,
        "rowversion column converted (decision rowversion)",
    ),
    (
        TIME_PRECISION,
        "Fractional seconds beyond the precision of the target",
    ),
    (
        OFFSET,
        "datetimeoffset converted; the stored offset is lost",
    ),
    (
        NATIVE,
        "hierarchyid or sql_variant column converted (decision target_type)",
    ),
];

pub const TYPE: &str = "DB-TRF-001";
pub const IDENTITY: &str = "DB-TRF-002";
pub const DEFAULT: &str = "DB-TRF-003";
pub const CHECK: &str = "DB-TRF-004";
pub const GENERATED: &str = "DB-TRF-005";
pub const ENUM: &str = "DB-TRF-006";
pub const SET: &str = "DB-TRF-007";
pub const TINYINT1: &str = "DB-TRF-008";
pub const BIGINT_UNSIGNED: &str = "DB-TRF-009";
pub const ZERO_DATE: &str = "DB-TRF-010";
pub const DATETIME: &str = "DB-TRF-011";
pub const CASE_INSENSITIVE_UNIQUE: &str = "DB-TRF-012";
pub const PREFIX_INDEX: &str = "DB-TRF-013";
pub const FULLTEXT: &str = "DB-TRF-014";
pub const SPATIAL: &str = "DB-TRF-015";
pub const INDEX: &str = "DB-TRF-016";
pub const RENAMED: &str = "DB-TRF-017";
pub const DROPPED: &str = "DB-TRF-018";
pub const COMMENT: &str = "DB-TRF-019";
pub const FOREIGN_KEY: &str = "DB-TRF-020";
pub const UNSUPPORTED: &str = "DB-TRF-021";
pub const NAMESPACE: &str = "DB-TRF-022";
pub const COLLATION: &str = "DB-TRF-023";
pub const EXPRESSION: &str = "DB-TRF-024";
pub const SAME_DIALECT: &str = "DB-TRF-025";
pub const MAPPING: &str = "DB-TRF-026";
pub const EMBEDDED: &str = "DB-TRF-027";
pub const UNION: &str = "DB-TRF-028";
pub const OBJECT_ID: &str = "DB-TRF-029";
pub const REFERENCE: &str = "DB-TRF-030";
pub const PRESENCE: &str = "DB-TRF-031";
pub const RELATIONSHIP: &str = "DB-TRF-032";
pub const DOCUMENT_KEY: &str = "DB-TRF-033";
pub const MONEY: &str = "DB-TRF-034";
pub const TINYINT: &str = "DB-TRF-035";
pub const ROWVERSION: &str = "DB-TRF-036";
pub const TIME_PRECISION: &str = "DB-TRF-037";
pub const OFFSET: &str = "DB-TRF-038";
pub const NATIVE: &str = "DB-TRF-039";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub exact: usize,
    pub equivalent: usize,
    pub lossy: usize,
    /// Open decisions.
    pub manual: usize,
    pub unsupported: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// No decision is open.
    Complete,
    /// At least one `Manual` conversion is open: the model holds placeholders.
    Incomplete,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    pub source_dialect: Dialect,
    pub target_dialect: Dialect,
    pub status: Status,
    pub counts: Counts,
    pub conversions: Vec<Conversion>,
}

impl Report {
    pub(crate) fn new(source: Dialect, target: Dialect, conversions: Vec<Conversion>) -> Report {
        let mut counts = Counts::default();
        for c in &conversions {
            match c.class {
                Class::Exact => counts.exact += 1,
                Class::Equivalent => counts.equivalent += 1,
                Class::Lossy => counts.lossy += 1,
                Class::Manual => counts.manual += 1,
                Class::Unsupported => counts.unsupported += 1,
            }
        }
        Report {
            source_dialect: source,
            target_dialect: target,
            status: if counts.manual == 0 {
                Status::Complete
            } else {
                Status::Incomplete
            },
            counts,
            conversions,
        }
    }

    /// The open `Manual` conversions.
    pub fn unresolved(&self) -> impl Iterator<Item = &Conversion> {
        self.conversions.iter().filter(|c| c.class == Class::Manual)
    }

    /// Findings for the CLI and MCP: open decisions are errors, `Lossy` and `Unsupported`
    /// conversions warnings.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.conversions
            .iter()
            .filter_map(|c| {
                let severity = match c.class {
                    Class::Manual => Severity::Error,
                    Class::Lossy | Class::Unsupported => Severity::Warning,
                    Class::Exact | Class::Equivalent => return None,
                };
                let mut d = Diagnostic::new(
                    c.code,
                    severity,
                    format!("{} {}: {}", c.class.as_str(), c.object, c.message),
                );
                d.target = c.target;
                d.file = c.file.clone();
                d.json_path = c.json_path.clone();
                if !c.options.is_empty() {
                    let mut text = format!(
                        "set `{}` to one of: {}",
                        c.decision.unwrap_or("decision"),
                        c.options.join(", ")
                    );
                    if let Some(r) = &c.recommendation {
                        text.push_str(&format!("; recommended: {r}"));
                    }
                    d.rationale = Some(text);
                }
                Some(d)
            })
            .collect()
    }

    /// One line per conversion, for reading and for golden tests. With `only_findings` the
    /// `Exact` and `Equivalent` lines are left out.
    pub fn render_text(&self, only_findings: bool) -> String {
        let mut out = format!(
            "{} -> {}: {}, {} exact, {} equivalent, {} lossy, {} manual, {} unsupported\n",
            self.source_dialect,
            self.target_dialect,
            match self.status {
                Status::Complete => "complete",
                Status::Incomplete => "incomplete",
            },
            self.counts.exact,
            self.counts.equivalent,
            self.counts.lossy,
            self.counts.manual,
            self.counts.unsupported
        );
        for c in &self.conversions {
            if only_findings && matches!(c.class, Class::Exact | Class::Equivalent) {
                continue;
            }
            out.push_str(&format!(
                "{} {:<11} {} - {}",
                c.code,
                c.class.as_str(),
                c.object,
                c.message
            ));
            if !c.options.is_empty() {
                out.push_str(&format!(
                    " [{} = {}]",
                    c.decision.unwrap_or("decision"),
                    c.options.join(" | ")
                ));
            }
            if let (Some(file), Some(path)) = (&c.file, &c.json_path) {
                out.push_str(&format!(" ({file} {path})"));
            }
            if let Some(r) = &c.recommendation {
                out.push_str(&format!(" {{recommended: {r}}}"));
            }
            out.push('\n');
        }
        out
    }
}
