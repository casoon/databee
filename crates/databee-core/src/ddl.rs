//! DDL for a project in one of the supported dialects.

use databee_adapter::{DdlArtifact, Dialect, foreign_findings};
use databee_model::{Diagnostic, Project};

/// Emits `project` as `dialect` DDL (the dialect of the project if `None`). A project of
/// another dialect is emitted from its logical model and the extension of the target
/// dialect; what only the other dialect describes is reported as a finding (`DB-DDL-006`,
/// `DB-DDL-007`) and a type that has no counterpart as an error.
pub fn emit(project: &Project, dialect: Option<Dialect>) -> Result<DdlArtifact, Vec<Diagnostic>> {
    let dialect = dialect.unwrap_or(project.dialect);
    if dialect == Dialect::Mongodb {
        // The script comes from the collections of a MongoDB model; a relational model needs
        // an explicit transformation first (`DB-DDL-010`).
        return databee_mongodb::emit_script(project);
    }
    if project.dialect == Dialect::Mongodb {
        return Err(vec![Diagnostic::error(
            "DB-DDL-010",
            format!(
                "a MongoDB project cannot be emitted as {dialect} DDL: its collections need an explicit transformation into tables first"
            ),
        )]);
    }
    let emitted = match dialect {
        Dialect::Postgres => databee_postgres::emit_ddl(project),
        Dialect::Mysql => databee_mysql::emit_ddl(project),
        Dialect::Sqlite => databee_sqlite::emit_ddl(project),
        Dialect::Mssql => databee_mssql::emit_ddl(project),
        Dialect::Mongodb => unreachable!("refused above"),
    };
    let findings = foreign_findings(project, dialect);
    match emitted {
        Ok(mut artifact) => {
            artifact.diagnostics.extend(findings);
            Ok(artifact)
        }
        Err(mut errors) => {
            errors.extend(findings);
            Err(errors)
        }
    }
}
