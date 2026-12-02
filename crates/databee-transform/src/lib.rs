//! Transformation of a model to another dialect (pure). The source model, the target dialect
//! and the mapping decisions give a target model, a conversion report and the data rules the
//! data transfer applies. Stable model IDs are kept: an object has the same ID in the target.

mod ctx;
pub mod docdata;
pub mod expr;
pub mod fit;
mod fromdoc;
mod generic;
pub mod recommend;
pub mod report;
pub mod rules;
mod todoc;
mod topg;
mod tsql;

use databee_model::{Dialect, Id, Mapping, Project};
use serde::Serialize;

pub use ctx::{ColumnRules, IdMapEntry, SequenceSync};
pub use report::{Class, Conversion, Counts, RULES, Report, Status};
pub use rules::{RuleError, ValueRule, ZeroDateAction, apply_all};

/// What `transform` returns.
#[derive(Clone, Debug)]
pub struct Transformed {
    /// The target model. With open `Manual` conversions it holds placeholders.
    pub project: Project,
    pub report: Report,
    pub data: DataPlan,
}

/// What the data transfer needs besides the schema.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DataPlan {
    /// Value rules per column; only columns that need one are listed.
    pub columns: Vec<ColumnRules>,
    /// Identity columns whose sequence is set after the transfer (to the maximum value).
    pub sequences: Vec<SequenceSync>,
    /// Document strategies (MongoDB): how a document becomes rows and rows become a document.
    /// Empty for relational transformations.
    pub documents: docdata::DocumentPlan,
    /// Source ID to target ID. The IDs are the same; derived objects (an enum type for a
    /// column, a check for an enum) have an ID derived from the column.
    pub id_map: Vec<IdMapEntry>,
}

/// The mapping file of a transformation: `mappings/<source>-to-<target>.toml`.
pub fn mapping_file_name(source: Dialect, target: Dialect) -> String {
    format!("{source}-to-{target}.toml")
}

/// Derives the ID of an object created during the transformation from the ID of the object
/// it belongs to; the same input always gives the same ID.
pub fn derive_id(from: Id, what: &str) -> Id {
    ctx::derive_id(from, what)
}

/// Derives the target model for `target` from `source`.
pub fn transform(source: &Project, target: Dialect, mapping: &Mapping) -> Transformed {
    if source.dialect == target {
        return ctx::same_dialect(source, target);
    }
    assert!(
        target != Dialect::Mssql
            && (source.dialect != Dialect::Mssql || target == Dialect::Postgres),
        "SQL Server is a source of the transformation into PostgreSQL only"
    );
    match (source.dialect, target) {
        (Dialect::Mongodb, Dialect::Postgres) => return fromdoc::to_postgres(source, mapping),
        (Dialect::Postgres, Dialect::Mongodb) => return todoc::to_mongodb(source, mapping),
        (Dialect::Mongodb, _) | (_, Dialect::Mongodb) => {
            return ctx::document_model(source, target);
        }
        _ => {}
    }
    match target {
        Dialect::Postgres => topg::to_postgres(source, mapping),
        Dialect::Mysql | Dialect::Sqlite => generic::to_dialect(source, target, mapping),
        Dialect::Mongodb => unreachable!("handled above"),
        Dialect::Mssql => unreachable!("refused by the callers"),
    }
}
