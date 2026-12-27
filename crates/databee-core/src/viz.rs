//! Core operations for ERDs and DBML; none of them needs a database.

use std::path::Path;

use databee_model::{Diagnostic, SystemIdGen};
use databee_viz::{ErdOptions, erd_dot, erd_mermaid, from_dbml, to_dbml};
use serde::Serialize;

use crate::CoreError;
use crate::layout::read_layout;
use crate::ops::{Summary, open_existing, require_project};
use crate::project;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErdFormat {
    Mermaid,
    Dot,
}

#[derive(Clone, Debug, Serialize)]
pub struct ErdReport {
    pub format: &'static str,
    /// The diagram; empty if there are error diagnostics.
    pub erd: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// ERD of the project; `schemas` limits it to those namespaces (all if empty).
pub fn visualize_erd(
    path: &Path,
    format: ErdFormat,
    schemas: &[String],
) -> Result<ErdReport, CoreError> {
    let loaded = open_existing(path)?;
    let name = match format {
        ErdFormat::Mermaid => "mermaid",
        ErdFormat::Dot => "dot",
    };
    if loaded.diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(ErdReport {
            format: name,
            erd: String::new(),
            diagnostics: loaded.diagnostics,
        });
    }
    let opts = ErdOptions {
        namespaces: (!schemas.is_empty()).then(|| schemas.to_vec()),
        layout: match format {
            ErdFormat::Dot => read_layout(path)?,
            ErdFormat::Mermaid => None,
        },
        ..ErdOptions::default()
    };
    let erd = match format {
        ErdFormat::Mermaid => erd_mermaid(&loaded.project, &opts),
        ErdFormat::Dot => erd_dot(&loaded.project, &opts),
    };
    Ok(ErdReport {
        format: name,
        erd,
        diagnostics: loaded.diagnostics,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct DbmlReport {
    /// The DBML text; empty if there are error diagnostics.
    pub dbml: String,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn generate_dbml(path: &Path) -> Result<DbmlReport, CoreError> {
    let loaded = open_existing(path)?;
    let mut diagnostics = loaded.diagnostics;
    let dbml = if diagnostics.iter().any(Diagnostic::is_error) {
        String::new()
    } else {
        let (text, losses) = to_dbml(&loaded.project);
        diagnostics.extend(losses);
        text
    };
    Ok(DbmlReport { dbml, diagnostics })
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportReport {
    /// Whether the project was written.
    pub saved: bool,
    pub summary: Summary,
    pub diagnostics: Vec<Diagnostic>,
}

/// Imports a DBML file into an empty project. Nothing is written if the file
/// has errors or the resulting model is invalid.
pub fn import_dbml(path: &Path, file: &Path) -> Result<ImportReport, CoreError> {
    require_project(path)?;
    let _lock = project::lock(path)?;
    let loaded = open_existing(path)?;
    let mut project = loaded.project;
    if !project.entities.is_empty()
        || !project.types.is_empty()
        || !project.namespaces.is_empty()
        || project.domains.is_some()
    {
        return Err(CoreError::Usage(
            "the project is not empty; `import dbml` only fills an empty project and merging into an existing model is not supported yet"
                .to_owned(),
        ));
    }
    let text = std::fs::read_to_string(file)
        .map_err(|e| CoreError::Usage(format!("cannot read {}: {e}", file.display())))?;
    let (imported, mut diagnostics) = from_dbml(&text, &mut SystemIdGen);
    let file_name = file.display().to_string();
    for d in &mut diagnostics {
        d.file = Some(file_name.clone());
    }
    project.namespaces = imported.namespaces;
    project.entities = imported.entities;
    project.types = imported.types;
    if diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(ImportReport {
            saved: false,
            summary: Summary::default(),
            diagnostics,
        });
    }
    let found = databee_validate::validate(&project);
    let invalid = found.iter().any(Diagnostic::is_error);
    diagnostics.extend(found);
    if invalid {
        return Ok(ImportReport {
            saved: false,
            summary: Summary::default(),
            diagnostics,
        });
    }
    project::save(path, &project)?;
    Ok(ImportReport {
        saved: true,
        summary: Summary::of(&project),
        diagnostics,
    })
}
