//! Changesets: a list of operations on the model that is applied as a whole or not at all.
//!
//! This crate is pure. It turns a `Project` and a `Changeset` into a new `Project`; reading
//! and writing files, checking the result and the undo history live in `databee-core`.
//!
//! Rules: `DB-CHG-001` stale base revision, `DB-CHG-002` unresolvable reference,
//! `DB-CHG-003` undo not possible, `DB-CHG-004` invalid operation.

mod apply;
mod ops;

use databee_model::{Diagnostic, MANIFEST_PATH, Project, to_files};
use sha2::{Digest, Sha256};

pub use apply::{Applied, apply_ops};
pub use ops::{Changeset, FieldSpec, IndexPartSpec, Op, TypeSpec};

pub const STALE_REVISION: &str = "DB-CHG-001";
pub const UNRESOLVED_REFERENCE: &str = "DB-CHG-002";
pub const UNDO_NOT_POSSIBLE: &str = "DB-CHG-003";
pub const INVALID_OPERATION: &str = "DB-CHG-004";

/// Rules reported by changeset operations, with a one-line description.
pub const RULES: &[(&str, &str)] = &[
    (
        STALE_REVISION,
        "The changeset is based on another revision than the project has; read the model again",
    ),
    (
        UNRESOLVED_REFERENCE,
        "An operation refers to an object, label or name that does not exist or is ambiguous",
    ),
    (
        UNDO_NOT_POSSIBLE,
        "There is nothing to undo, or the model changed since the last changeset",
    ),
    (
        INVALID_OPERATION,
        "An operation has an invalid argument, for example a bad type or a duplicate label",
    ),
];

/// SHA-256 over the canonical model files (`project.toml` and `schema/`), as hex. Diagrams,
/// plans, snapshots and generated JSON Schemas do not count.
pub fn revision(project: &Project) -> Result<String, Vec<Diagnostic>> {
    let files = to_files(project)?;
    let mut hasher = Sha256::new();
    for (path, content) in &files {
        let path = path.as_str();
        if path == MANIFEST_PATH || path.starts_with("schema/") {
            hasher.update(format!("{path}\n{}\n", content.len()));
            hasher.update(content.as_bytes());
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
