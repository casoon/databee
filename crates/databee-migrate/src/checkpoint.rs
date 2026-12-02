//! `.databee/migrations/<name>/checkpoint.json`: what a run has done, for people and tools.
//! The authority for resuming is the progress table in the target database (written in the
//! transaction of each batch); this file is written after the commit.

use databee_adapter::Bound;
use serde::{Deserialize, Serialize};

pub const MIGRATIONS_DIR: &str = ".databee/migrations";
pub const CHECKPOINT_FILE: &str = "checkpoint.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointStatus {
    Running,
    /// Stopped by an error or an interruption; `resume` continues.
    Stopped,
    Complete,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TableCheckpoint {
    pub table: String,
    /// The primary key of the last row written (tables read by key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_key: Option<Vec<Bound>>,
    pub rows_done: u64,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub plan_hash: String,
    pub status: CheckpointStatus,
    pub schema_done: bool,
    pub tables: Vec<TableCheckpoint>,
    /// Post steps that are done.
    pub post_done: usize,
    pub updated_at: String,
}
