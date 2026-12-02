//! Export profiles and the formatting of rows as csv, ndjson and SQL. Pure: no I/O, no
//! database. Values arrive as the PostgreSQL text form and leave formatted by their logical type.

pub mod fake;
mod format;
mod genchecks;
pub mod generate;
mod mask;
mod maskplan;
mod pgtext;
mod profile;
mod sample;
pub mod subset;

pub use format::{Column, Kind, SequenceValue, SqlDialect, TableWriter, kind_of};
pub use mask::{ColumnMask, MaskError, MaskKey, Shape, row_seed};
pub use maskplan::{PlanEntity, PlannedMask, plan_masks};
pub use profile::{
    COLLECTION_FORMAT, CONFLICT, COPY_NOT_POSTGRES, CYCLE, DANGLING, DUPLICATE, GEN_CHECK,
    GEN_NATIVE, GEN_OVERRIDE, GEN_REFERENCE, GEN_UNIQUE, INVALID_PROFILE, INVALID_WHERE,
    MASK_MISMATCH, MASK_PROPAGATED, MAX_GENERATED_ROWS, MAX_PER_PARENT, NO_MATCH, NO_PRIMARY_KEY,
    NOT_A_TABLE, RANDOM_KEY, RULES, SENSITIVE_HINT, SENSITIVE_UNMASKED, SERVER_REJECTED,
    SUBSET_KEY, SUBSET_LIMIT, SUBSET_PARTIAL, UNSUPPORTED, check_profile, check_profile_name,
    check_where, parse_per_parent, parse_profile,
};
pub use sample::percent_keeps;

/// Rows per `INSERT` statement of the `sql-insert` format.
pub const INSERT_BATCH: usize = 500;
