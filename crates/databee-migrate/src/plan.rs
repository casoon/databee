//! The plan file `migrations/<name>.json`.

use std::collections::BTreeMap;

use databee_adapter::Dialect;
use databee_model::Diagnostic;
use databee_postgres::sha256_hex;
use databee_transform::ValueRule;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::norm::Norm;

pub const PLAN_FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MigrationPlan {
    pub format: u32,
    pub name: String,
    pub source_dialect: Dialect,
    /// Namespaces (databases, schemas) of the source the plan reads.
    pub namespaces: Vec<String>,
    /// Name and model revision of the source project of the transformation.
    pub source_project: String,
    pub source_revision: String,
    /// Revision of the target project the plan was made from; `execute` refuses a project
    /// that changed since.
    pub target_revision: String,
    /// Rows per batch.
    pub batch_size: u64,
    pub steps: Vec<Step>,
    pub diagnostics: Vec<Diagnostic>,
    pub plan_hash: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Schema,
    Data,
    Post,
    Verify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostKind {
    /// `ADD CONSTRAINT … NOT VALID`
    ForeignKey,
    /// `VALIDATE CONSTRAINT`
    Validate,
    Index,
    /// Sets the sequence of a column to its maximum.
    Sequence,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// `schema`, `data:<ns.table>`, `post:<n>` or `verify`; the key of the progress.
    pub id: String,
    pub kind: StepKind,
    pub title: String,
    /// The statements of a `schema` or `post` step, run in one transaction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sql: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<PostKind>,
    /// For a sequence step: the column to check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<SequenceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<DataStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceSpec {
    pub schema: String,
    pub table: String,
    pub column: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableMode {
    /// Batches by primary key; resumed after the last key written.
    Keyset,
    /// Batches by position inside one snapshot (no usable key); a resumed run empties the
    /// table and starts again.
    Offset,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DataStep {
    /// `namespace.table`
    pub table: String,
    pub schema: String,
    pub name: String,
    pub mode: TableMode,
    /// Why the table is not read by key (no primary key, or a key type that is not paged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_note: Option<String>,
    /// The primary key, in key order; sorts the rows in both modes if there is one.
    pub key: Vec<KeyColumn>,
    pub columns: Vec<ColumnMap>,
    /// Computed columns the database fills; neither written nor compared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_columns: Vec<String>,
    /// The session time zone of the writer for this table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyColumn {
    pub column: String,
    /// Index into `columns`.
    pub index: usize,
    /// Written as a number (integers, decimals) rather than as a string in the keyset query.
    pub numeric: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnMap {
    pub source: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<ValueRule>,
    /// How `verify` normalizes a value of this column before hashing it.
    pub norm: Norm,
    /// False if `verify` leaves the column out of the checksum (counts and NULLs stay).
    pub checksum: bool,
}

impl MigrationPlan {
    /// The hash of the content, whatever `plan_hash` says: SHA-256 over canonical JSON
    /// (sorted keys) of the file without its `plan_hash`.
    pub fn compute_hash(&self) -> String {
        let mut value = serde_json::to_value(self).expect("plans serialize");
        value
            .as_object_mut()
            .expect("plans are objects")
            .remove("plan_hash");
        let mut text = String::new();
        canonical_json(&value, &mut text);
        sha256_hex(text.as_bytes())
    }

    /// Sets `plan_hash` to the hash of the content.
    pub fn seal(&mut self) {
        self.plan_hash = self.compute_hash();
    }

    /// True if the stored hash matches the content.
    pub fn intact(&self) -> bool {
        self.plan_hash == self.compute_hash()
    }

    pub fn data_steps(&self) -> impl Iterator<Item = (&Step, &DataStep)> {
        self.steps
            .iter()
            .filter_map(|s| s.data.as_ref().map(|d| (s, d)))
    }

    pub fn is_applicable(&self) -> bool {
        !self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

/// Compact JSON with sorted keys.
pub fn canonical_json(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            out.push('{');
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            for (i, (k, v)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string"));
                out.push(':');
                canonical_json(v, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_json(v, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}
