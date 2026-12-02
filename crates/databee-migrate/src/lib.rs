//! Migration with data (pure): the plan file, its hash, the order and shape of the data
//! steps, the normalization of values and the checksums `verify` compares, and the
//! checkpoint file. Nothing here opens a connection; `databee-core` runs the plan.
//!
//! A plan has four kinds of steps: `schema` (DDL without foreign keys and secondary
//! indexes, one transaction), `data` (one per table, in load order), `post` (foreign keys
//! `NOT VALID`, their `VALIDATE`, indexes and sequence values) and `verify` (what
//! `databee migrate verify` checks). The plan carries everything needed to run it, but no
//! connection and no secret.

mod build;
mod checkpoint;
mod norm;
mod plan;

pub use build::{BuildInput, StoredColumnRules, StoredRules, StoredSequence, build};
pub use checkpoint::{
    CHECKPOINT_FILE, Checkpoint, CheckpointStatus, MIGRATIONS_DIR, TableCheckpoint,
};
pub use norm::{Norm, TableDigest, normalize};
pub use plan::{
    ColumnMap, DataStep, KeyColumn, MigrationPlan, PLAN_FORMAT, PostKind, SequenceSpec, Step,
    StepKind, TableMode, canonical_json,
};

/// Rules reported by planning and verification, for catalogs that list them.
pub const RULES: &[(&str, &str)] = &[
    (
        "DB-MIG-001",
        "the source database differs from the model the transformation started from",
    ),
    (
        "DB-MIG-002",
        "the transformation is incomplete (open decisions)",
    ),
    (
        "DB-MIG-003",
        "the target already has a table the plan creates",
    ),
    (
        "DB-MIG-004",
        "table without a usable key: it is transferred in one pass and redone on resume",
    ),
    (
        "DB-MIG-005",
        "tables reference each other in a cycle; foreign keys are added after the data",
    ),
    (
        "DB-MIG-006",
        "a value rule can fail on data (the transfer stops at the first value it refuses)",
    ),
    ("DB-MIG-007", "a column is left out of the checksum"),
    (
        "DB-MIG-008",
        "columns of one table need different session time zones",
    ),
    (
        "DB-MIG-009",
        "the model cannot be written as PostgreSQL DDL",
    ),
    ("DB-MIG-100", "row count differs between source and target"),
    ("DB-MIG-101", "checksum differs between source and target"),
    ("DB-MIG-102", "NULL count of a column differs"),
    ("DB-MIG-103", "a foreign key is missing or not validated"),
    (
        "DB-MIG-104",
        "a sequence is behind the maximum of its column",
    ),
    ("DB-MIG-105", "a value could not be read for the comparison"),
];
