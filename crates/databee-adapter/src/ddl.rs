//! DDL scripts as the emitters of the adapters return them.

use databee_model::{Diagnostic, Id};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// The statement without a trailing semicolon.
    pub sql: String,
    /// The model object this statement creates or describes.
    pub object: Option<Id>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DdlArtifact {
    pub statements: Vec<Statement>,
    pub diagnostics: Vec<Diagnostic>,
}

impl DdlArtifact {
    /// One script: statements separated by `;` and a blank line, ending in `;` and a newline.
    pub fn to_sql(&self) -> String {
        if self.statements.is_empty() {
            return String::new();
        }
        let sqls: Vec<&str> = self.statements.iter().map(|s| s.sql.as_str()).collect();
        format!("{};\n", sqls.join(";\n\n"))
    }
}
