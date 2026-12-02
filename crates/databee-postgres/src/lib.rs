//! PostgreSQL adapter: capability matrix, type mapping and DDL emitter (pure);
//! the introspector needs the `live` feature.

mod alter;
mod capabilities;
mod ddl;
#[cfg(feature = "live")]
mod execute;
#[cfg(feature = "live")]
mod introspect;
#[cfg(feature = "live")]
mod migrate;
mod names;
#[cfg(feature = "live")]
mod read;
mod sequence;
mod types;
#[cfg(feature = "live")]
mod write;

pub use alter::{
    APPEND_COLUMN_RULE, AlterOptions, AlterPlan, BACKFILL_RULE, DRIFT_RULE, ENUM_RULE, LockLevel,
    POSSIBLE_RENAME_RULE, PRE_DRIFT_RULE, RENAME_ARG_RULE, Step, StepGroup, UNSUPPORTED_RULE,
    model_hash, normalize_for_database, plan_alter, sha256_hex,
};
pub use capabilities::PostgresAdapter;
pub use ddl::{DdlArtifact, Statement, emit_ddl};
#[cfg(feature = "live")]
pub use execute::PgExecutor;
#[cfg(feature = "live")]
pub use introspect::PgIntrospector;
#[cfg(feature = "live")]
pub use migrate::{PROGRESS_SCHEMA, PgMigrationWriter, ProgressRow};
pub use names::{default_primary_key_name, default_unique_key_name};
#[cfg(feature = "live")]
pub use read::PgDataReader;
pub use sequence::{nextval_target, owned_sequence_name};
pub use types::{MappedType, map_type};
#[cfg(feature = "live")]
pub use write::PgDataWriter;

/// Version of the `postgres` extension data written into the model.
pub const EXTENSION_VERSION: u32 = 1;
