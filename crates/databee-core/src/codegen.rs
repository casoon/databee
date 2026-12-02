//! Code generation for Rust, TypeScript, Python and C#; needs no database.

use std::path::{Path, PathBuf};

use databee_codegen::generate;
pub use databee_codegen::{GeneratedFile, Lang};
use databee_model::Diagnostic;
use serde::Serialize;

use crate::CoreError;
use crate::ops::open_existing;
use crate::project::write_atomic;
use crate::render::write_confined;

/// Directory below the project where generated code goes by default.
pub const GENERATED_DIR: &str = "generated";

#[derive(Clone, Debug, Serialize)]
pub struct CodeReport {
    pub language: &'static str,
    /// The generated files; empty if there are error diagnostics.
    pub files: Vec<GeneratedFile>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Generates the code of `lang` for the project, after loading and validating it.
pub fn generate_code(path: &Path, lang: Lang) -> Result<CodeReport, CoreError> {
    let loaded = open_existing(path)?;
    let mut diagnostics = loaded.diagnostics;
    let files = if diagnostics.iter().any(Diagnostic::is_error) {
        Vec::new()
    } else {
        let generated = generate(&loaded.project, lang);
        diagnostics.extend(generated.diagnostics);
        generated.files
    };
    Ok(CodeReport {
        language: lang.as_str(),
        files,
        diagnostics,
    })
}

/// Rules reported by code generation, for catalogs that list them.
pub fn codegen_rules() -> &'static [(&'static str, &'static str)] {
    databee_codegen::RULES
}

/// Default output directory of a language: `<project>/generated/<lang>`.
pub fn default_code_dir(project_dir: &Path, lang: Lang) -> PathBuf {
    project_dir.join(GENERATED_DIR).join(lang.as_str())
}

#[derive(Clone, Debug, Serialize)]
pub struct WrittenFile {
    pub path: String,
    pub bytes: usize,
}

/// Writes the files below `dir` (any directory the caller chose). Files that are already
/// there are replaced; files from earlier runs that are no longer generated stay.
pub fn write_code(dir: &Path, files: &[GeneratedFile]) -> Result<Vec<WrittenFile>, CoreError> {
    let mut written = Vec::new();
    for f in files {
        write_atomic(&dir.join(&f.path), &f.content)?;
        written.push(WrittenFile {
            path: f.path.clone(),
            bytes: f.content.len(),
        });
    }
    Ok(written)
}

/// Writes the files below `<project>/generated/<relative>`; anything that would land
/// elsewhere (absolute paths, `..`, links out of the project) is rejected.
pub fn write_code_confined(
    project_dir: &Path,
    relative: &Path,
    files: &[GeneratedFile],
) -> Result<Vec<WrittenFile>, CoreError> {
    let mut written = Vec::new();
    for f in files {
        write_confined(
            project_dir,
            GENERATED_DIR,
            &relative.join(&f.path),
            &f.content,
        )?;
        written.push(WrittenFile {
            path: f.path.clone(),
            bytes: f.content.len(),
        });
    }
    Ok(written)
}
