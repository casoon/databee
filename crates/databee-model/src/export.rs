//! Export profiles (`exports/<name>.toml`): what an export writes, in which format.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Directory of the export profiles, relative to the project.
pub const EXPORTS_DIR: &str = "exports";

/// One export profile: data of entities and schema artifacts, written to one directory.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportProfile {
    /// Name of a connection profile from the user's `connections.toml` (data exports only).
    /// `--connection` or `--url` override it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// Output directory relative to the project; default `out/exports/<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// With subset roots (`where`, `sample`): what tables without a relation to a root contain
    /// (default `all`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subset: Option<SubsetMode>,
    /// With subset roots: what happens to nullable foreign keys whose target is outside the
    /// subset (default `follow`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangling: Option<Dangling>,
    /// Row data, one file per entity and format. Needs a connection, except entries with
    /// `generate`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<DataExport>,
    /// Artifacts derived from the model; need no connection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema: Vec<SchemaExport>,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum DataFormat {
    #[serde(rename = "csv")]
    Csv,
    #[serde(rename = "ndjson")]
    Ndjson,
    #[serde(rename = "sql-insert")]
    SqlInsert,
    #[serde(rename = "sql-copy")]
    SqlCopy,
}

impl DataFormat {
    pub fn name(self) -> &'static str {
        match self {
            DataFormat::Csv => "csv",
            DataFormat::Ndjson => "ndjson",
            DataFormat::SqlInsert => "sql-insert",
            DataFormat::SqlCopy => "sql-copy",
        }
    }

    /// File extension: `<ns>.<entity>.<ext>`.
    pub fn extension(self) -> &'static str {
        match self {
            DataFormat::Csv => "csv",
            DataFormat::Ndjson => "ndjson",
            DataFormat::SqlInsert => "insert.sql",
            DataFormat::SqlCopy => "copy.sql",
        }
    }
}

/// What the tables without a relation to a subset root contain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SubsetMode {
    /// Tables that no root selects from are exported completely (default).
    #[serde(rename = "all")]
    All,
    /// Only the rows of the subset; a table without a relation to a root has none.
    #[serde(rename = "related-only")]
    RelatedOnly,
}

/// What happens to a nullable foreign key whose target is not part of a subset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Dangling {
    /// The target row is added to the subset (default).
    #[serde(rename = "follow")]
    Follow,
    /// The foreign key columns are written as NULL; the target row stays out.
    #[serde(rename = "null")]
    Null,
}

/// Rows of a subset root: a count, or a share chosen by a keyed hash of the primary key.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    /// The first N rows by primary key (after `where`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// About this share of the rows (above 0, up to 100), chosen by a hash of the primary key
    /// and `seed`: the same data and seed always give the same rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// With `percent` (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
}

/// The kind of value `fake` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FakeKind {
    Email,
    Name,
    FirstName,
    LastName,
    Phone,
    Street,
    City,
    Zip,
    /// An IBAN-shaped value without a valid check digit.
    Iban,
    Text,
}

impl FakeKind {
    pub fn name(self) -> &'static str {
        match self {
            FakeKind::Email => "email",
            FakeKind::Name => "name",
            FakeKind::FirstName => "first_name",
            FakeKind::LastName => "last_name",
            FakeKind::Phone => "phone",
            FakeKind::Street => "street",
            FakeKind::City => "city",
            FakeKind::Zip => "zip",
            FakeKind::Iban => "iban",
            FakeKind::Text => "text",
        }
    }
}

/// The value of a `constant` rule.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ConstantValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

/// How the values of a column are replaced. Written as a string (`"hash"`, `"null"`,
/// `"keep_format"`) or a table (`{ fake = "email" }`, `{ constant = "n/a" }`,
/// `{ shift_date = 30 }`, `{ round = 100 }`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaskRule {
    /// A keyed hash of the value: the same value gives the same output in every table.
    Hash,
    /// NULL (nullable columns only).
    Null,
    /// Digits stay digits, letters stay letters (case kept), the length stays.
    KeepFormat,
    /// A made-up value of this kind, derived from the original.
    Fake(FakeKind),
    /// The same value in every row.
    Constant(ConstantValue),
    /// Dates and timestamps move by a deterministic amount of at most this many days
    /// (the same for every column of a row).
    ShiftDate(u32),
    /// Numbers round to the nearest multiple of this step (above 0).
    Round(u32),
}

impl MaskRule {
    /// The strategy name, without values (reports and manifests carry only this).
    pub fn strategy(&self) -> String {
        match self {
            MaskRule::Hash => "hash".to_owned(),
            MaskRule::Null => "null".to_owned(),
            MaskRule::KeepFormat => "keep_format".to_owned(),
            MaskRule::Fake(k) => format!("fake:{}", k.name()),
            MaskRule::Constant(_) => "constant".to_owned(),
            MaskRule::ShiftDate(_) => "shift_date".to_owned(),
            MaskRule::Round(_) => "round".to_owned(),
        }
    }
}

/// Synthetic rows instead of rows read from a database (needs no connection): either `rows`
/// per entity or `per_parent` rows for each row of the parent table.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Generate {
    /// How many rows each matching entity gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// Rows for each row of the entity's parent (the first required foreign key to another
    /// generated entity): `"3"` or a range `"1..5"` (inclusive, chosen per parent row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_parent: Option<String>,
    /// The same model, plan and seed always give the same bytes (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Share of NULL in nullable columns, in percent (default 10; a column overrides it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub null_share: Option<f64>,
}

/// How the values of one generated column are chosen, instead of by type and name. Give one of
/// `fake`, `constant`, `values` or `min`/`max`; `null_share` goes with any of them.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColumnGen {
    /// A made-up value of this kind (text columns).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fake: Option<FakeKind>,
    /// The same value in every row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constant: Option<ConstantValue>,
    /// One of these values per row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<ConstantValue>,
    /// Lower bound (numbers; dates and timestamps as `"YYYY-MM-DD"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<ConstantValue>,
    /// Upper bound (numbers; dates and timestamps as `"YYYY-MM-DD"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<ConstantValue>,
    /// Share of NULL in percent (nullable columns only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub null_share: Option<f64>,
}

impl ColumnGen {
    /// The strategy name for reports, without values.
    pub fn strategy(&self) -> String {
        if let Some(k) = self.fake {
            format!("fake:{}", k.name())
        } else if self.constant.is_some() {
            "constant".to_owned()
        } else if !self.values.is_empty() {
            "values".to_owned()
        } else if self.min.is_some() || self.max.is_some() {
            "range".to_owned()
        } else {
            "null_share".to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataExport {
    /// Qualified entity names (`public.customer`), `<namespace>.*` or `*`.
    pub entities: Vec<String>,
    pub format: DataFormat,
    /// Replaces the values of columns (column name to rule). A masked key (primary, unique or
    /// referenced) is masked the same way in every column that references it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mask: BTreeMap<String, MaskRule>,
    /// A subset root: a SQL predicate in the text form of the source database (no `;`, no
    /// comments), sent to the server inside the read-only transaction.
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub r#where: Option<String>,
    /// A subset root: how many of the rows (after `where`) to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample: Option<Sample>,
    /// A subset root: also take the rows that reference the selected rows, and theirs in turn
    /// (default false). Rows the selected rows reference are always taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_children: Option<bool>,
    /// Makes up the rows from the model instead of reading them (no connection, no `where`,
    /// `sample` or `mask`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate: Option<Generate>,
    /// With `generate`: how the values of columns are chosen (column name to rule).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub columns: BTreeMap<String, ColumnGen>,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum SchemaKind {
    #[serde(rename = "ddl")]
    Ddl,
    #[serde(rename = "dbml")]
    Dbml,
    #[serde(rename = "json-schema")]
    JsonSchema,
    #[serde(rename = "dictionary")]
    Dictionary,
    #[serde(rename = "diagram")]
    Diagram,
}

impl SchemaKind {
    pub fn name(self) -> &'static str {
        match self {
            SchemaKind::Ddl => "ddl",
            SchemaKind::Dbml => "dbml",
            SchemaKind::JsonSchema => "json-schema",
            SchemaKind::Dictionary => "dictionary",
            SchemaKind::Diagram => "diagram",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiagramView {
    Erd,
    Focus,
    Diff,
    Overview,
}

impl DiagramView {
    pub fn name(self) -> &'static str {
        match self {
            DiagramView::Erd => "erd",
            DiagramView::Focus => "focus",
            DiagramView::Diff => "diff",
            DiagramView::Overview => "overview",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiagramDetail {
    Keys,
    Columns,
    Full,
}

impl DiagramDetail {
    pub fn name(self) -> &'static str {
        match self {
            DiagramDetail::Keys => "keys",
            DiagramDetail::Columns => "columns",
            DiagramDetail::Full => "full",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiagramTheme {
    Light,
    Dark,
    Print,
}

impl DiagramTheme {
    pub fn name(self) -> &'static str {
        match self {
            DiagramTheme::Light => "light",
            DiagramTheme::Dark => "dark",
            DiagramTheme::Print => "print",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiagramFormat {
    Svg,
    Html,
}

impl DiagramFormat {
    pub fn name(self) -> &'static str {
        match self {
            DiagramFormat::Svg => "svg",
            DiagramFormat::Html => "html",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaExport {
    pub kind: SchemaKind,
    /// `diagram` only, like `databee visualize render`: the view (default `erd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<DiagramView>,
    /// `diagram` only: entity of the `focus` view (`name` or `namespace.name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// `diagram` only: how far `focus` follows foreign keys (default 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
    /// `diagram` only: snapshot a `diff` starts from (default: the newest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// `diagram` only: namespaces of the `erd` view (default: all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemas: Vec<String>,
    /// `diagram` only (default `columns`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DiagramDetail>,
    /// `diagram` only (default `light`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<DiagramTheme>,
    /// `diagram` only (default `svg`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<DiagramFormat>,
    /// `dictionary` only: list the findings of `validate` and `lint` (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<bool>,
}
