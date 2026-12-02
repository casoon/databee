//! Code generation from the model: Rust (sqlx), TypeScript (Drizzle), Python (SQLAlchemy 2.0)
//! and C# (EF Core). Pure: no I/O, no database; the output is deterministic.
//!
//! The generated code is a data and query layer, not a migration source. Everything the
//! target library cannot carry is reported as a `DB-GEN-*` diagnostic at the model object
//! (project file and JSON path) instead of being dropped silently:
//!
//! - `DB-GEN-001` a column type has no mapping, or only an approximate one.
//! - `DB-GEN-002` a check constraint is not generated (TypeScript, Python, C#).
//! - `DB-GEN-003` an index is not generated: partial, expression, INCLUDE or a method other
//!   than btree (TypeScript, Python, C#).
//! - `DB-GEN-004` a foreign key or constraint setting is not generated: deferrable, update
//!   or delete actions the library has no name for, keys to or from objects that are not
//!   generated.
//! - `DB-GEN-005` an object is not generated: collections, domain types, and tables without
//!   primary key where the library needs one (Python).
//! - `DB-GEN-006` an identifier differs from the plain case conversion (reserved word or
//!   collision); severity info.
//! - `DB-GEN-007` nested fields of an object column are not generated.
//!
//! Rust structs carry no constraints, so check constraints, indexes and keys are not
//! reported for Rust.

mod csharp;
mod ir;
mod names;
mod python;
mod rust;
mod typescript;

use databee_model::{Diagnostic, Project};
use serde::Serialize;

pub const TYPE_FALLBACK: &str = "DB-GEN-001";
pub const CHECK_CONSTRAINT: &str = "DB-GEN-002";
pub const INDEX: &str = "DB-GEN-003";
pub const FK_SETTING: &str = "DB-GEN-004";
pub const NOT_GENERATED: &str = "DB-GEN-005";
pub const NAME_ADJUSTED: &str = "DB-GEN-006";
pub const NESTED_FIELDS: &str = "DB-GEN-007";

/// Rules reported by code generation, with a one-line description.
pub const RULES: &[(&str, &str)] = &[
    (
        TYPE_FALLBACK,
        "A column type has no mapping in the target language, or only an approximate one",
    ),
    (
        CHECK_CONSTRAINT,
        "A check constraint is not generated; the database still enforces it",
    ),
    (
        INDEX,
        "An index is not generated: partial, expression, INCLUDE columns or a method other than btree",
    ),
    (
        FK_SETTING,
        "A foreign key or constraint setting is not generated, for example DEFERRABLE or an action the library lacks",
    ),
    (
        NOT_GENERATED,
        "An object is not generated: collection, domain type, or a table the library cannot map without a primary key",
    ),
    (
        NAME_ADJUSTED,
        "An identifier was changed because it is a reserved word or collides with another name",
    ),
    (
        NESTED_FIELDS,
        "Nested fields of an object column are not generated",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lang {
    Rust,
    TypeScript,
    Python,
    CSharp,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::Rust, Lang::TypeScript, Lang::Python, Lang::CSharp];

    /// Name as used on the command line and in tool arguments.
    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::TypeScript => "typescript",
            Lang::Python => "python",
            Lang::CSharp => "csharp",
        }
    }

    pub fn parse(s: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.as_str() == s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GeneratedFile {
    /// Relative path with `/` separators.
    pub path: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Generated {
    /// Sorted by path.
    pub files: Vec<GeneratedFile>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Generates the code of `lang` for a project. The project should be valid; validation
/// errors are not checked here.
pub fn generate(project: &Project, lang: Lang) -> Generated {
    let ir = ir::Ir::new(project);
    let mut out = match lang {
        Lang::Rust => rust::generate(&ir),
        Lang::TypeScript => typescript::generate(&ir),
        Lang::Python => python::generate(&ir),
        Lang::CSharp => csharp::generate(&ir),
    };
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    out
}
