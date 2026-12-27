//! Reading and writing a project directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use databee_model::{
    DOMAINS_PATH, Diagnostic, Files, Loaded, MANIFEST_PATH, NAMESPACES_PATH, Project, RelativePath,
    TYPES_PATH, from_files, is_entity_file, merge_manifest, parse_entity, to_files,
};

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("I/O error at {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("project has errors: {}", join(.0))]
    Invalid(Vec<Diagnostic>),
}

fn join(diags: &[Diagnostic]) -> String {
    diags
        .iter()
        .map(Diagnostic::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> ProjectError {
    let path = path.to_path_buf();
    move |source| ProjectError::Io { path, source }
}

const LOCK_PATH: &str = ".databee/lock";

/// Exclusive lock on a project against other writers, released on drop. Not reentrant: take it
/// only in public entry points.
pub(crate) struct ProjectLock {
    _file: fs::File,
}

/// Waits for the lock of the project in `root`. The lock file is never removed, and
/// `project.toml` cannot serve as one because writing replaces it.
pub(crate) fn lock(root: &Path) -> Result<ProjectLock, ProjectError> {
    let path = root.join(LOCK_PATH);
    let dir = path.parent().expect("the lock file lives in a directory");
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let file = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(io_err(&path))?;
    file.lock().map_err(io_err(&path))?;
    Ok(ProjectLock { _file: file })
}

pub(crate) fn relative(root: &Path, path: &Path) -> RelativePath {
    let parts: Vec<_> = path
        .strip_prefix(root)
        .expect("walked paths are below the root")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    RelativePath::new(parts.join("/"))
}

/// Reads `project.toml` and all `.json` files below `schema/`.
fn read_files(root: &Path, diagnostics: &mut Vec<Diagnostic>) -> Result<Files, ProjectError> {
    let mut files = Files::new();
    let mut read = |path: &Path| -> Result<(), ProjectError> {
        let rel = relative(root, path);
        match String::from_utf8(fs::read(path).map_err(io_err(path))?) {
            Ok(text) => {
                files.insert(rel, text);
            }
            Err(_) => diagnostics.push(
                Diagnostic::error("DB-FMT-003", "file is not valid UTF-8").with_file(rel.as_str()),
            ),
        }
        Ok(())
    };
    let manifest = root.join(MANIFEST_PATH);
    if manifest.exists() {
        read(&manifest)?;
    }
    for path in json_files(&root.join("schema"))? {
        read(&path)?;
    }
    Ok(files)
}

/// All `.json` files below `dir`, recursively; empty if `dir` does not exist.
fn json_files(dir: &Path) -> Result<Vec<PathBuf>, ProjectError> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(io_err(dir)(e)),
    };
    for entry in entries {
        let path = entry.map_err(io_err(dir))?.path();
        if path.is_dir() {
            out.extend(json_files(&path)?);
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Opens a project directory. Broken files are reported as diagnostics next to
/// the loaded project; structural validation findings are added to them.
pub fn open(path: &Path) -> Result<Loaded, ProjectError> {
    open_with_files(path).map(|(_, loaded)| loaded)
}

/// Like `open`, but also returns the file set the project was loaded from.
pub(crate) fn open_with_files(path: &Path) -> Result<(Files, Loaded), ProjectError> {
    let mut diagnostics = Vec::new();
    let files = read_files(path, &mut diagnostics)?;
    let mut loaded = from_files(&files).map_err(ProjectError::Invalid)?;
    diagnostics.append(&mut loaded.diagnostics);
    diagnostics.extend(databee_validate::validate(&loaded.project));
    loaded.diagnostics = diagnostics;
    Ok((files, loaded))
}

/// Writes a valid project to `path`, removing entity files that no longer
/// belong to it. Each file is replaced atomically; unchanged files are left alone.
pub fn save(path: &Path, project: &Project) -> Result<(), ProjectError> {
    let errors: Vec<_> = databee_validate::validate(project)
        .into_iter()
        .filter(Diagnostic::is_error)
        .collect();
    if !errors.is_empty() {
        return Err(ProjectError::Invalid(errors));
    }
    let files = render_files(path, project)?;

    for stale in stale_files(path, &files)? {
        fs::remove_file(&stale).map_err(io_err(&stale))?;
        if let Some(dir) = stale.parent() {
            // Only succeeds for an empty directory, which is what we want.
            let _ = fs::remove_dir(dir);
        }
    }

    for (rel, content) in &files {
        let target = path.join(rel.as_str());
        if fs::read_to_string(&target).is_ok_and(|existing| existing == *content) {
            continue;
        }
        write_atomic(&target, content)?;
    }
    Ok(())
}

/// The canonical files of `project`; an existing manifest keeps its comments and unknown keys.
pub(crate) fn render_files(path: &Path, project: &Project) -> Result<Files, ProjectError> {
    let mut files = to_files(project).map_err(ProjectError::Invalid)?;
    let manifest = RelativePath::new(MANIFEST_PATH);
    if let Ok(existing) = fs::read_to_string(path.join(MANIFEST_PATH))
        && let Some(merged) = merge_manifest(&existing, &files[&manifest])
    {
        files.insert(manifest, merged);
    }
    Ok(files)
}

/// Existing entity files outside the new file set that still parse as entities,
/// plus a leftover domain overlay file. Unparseable files are left untouched.
pub(crate) fn stale_files(root: &Path, new: &Files) -> Result<Vec<PathBuf>, ProjectError> {
    let mut stale = Vec::new();
    for file in json_files(&root.join("schema"))? {
        let rel = relative(root, &file);
        if new.contains_key(&rel) {
            continue;
        }
        // On a case-insensitive file system a new path can name this file in another spelling.
        if new.keys().any(|k| {
            k.as_str().eq_ignore_ascii_case(rel.as_str())
                && same_file(&file, &root.join(k.as_str()))
        }) {
            continue;
        }
        if rel.as_str() == DOMAINS_PATH {
            stale.push(file);
        } else if is_entity_file(&rel) {
            let text = fs::read_to_string(&file).map_err(io_err(&file))?;
            if parse_entity(rel.as_str(), &text).is_ok() {
                stale.push(file);
            }
        }
    }
    Ok(stale)
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Whether `schema/` below `root` holds files of a model.
pub(crate) fn has_model_files(root: &Path) -> Result<bool, ProjectError> {
    Ok(json_files(&root.join("schema"))?.iter().any(|file| {
        let rel = relative(root, file);
        [NAMESPACES_PATH, TYPES_PATH, DOMAINS_PATH].contains(&rel.as_str())
            || is_entity_file(&rel)
                && fs::read_to_string(file)
                    .is_ok_and(|text| parse_entity(rel.as_str(), &text).is_ok())
    }))
}

pub(crate) fn write_atomic(target: &Path, content: &str) -> Result<(), ProjectError> {
    let dir = target.parent().expect("project files live in a directory");
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(target.file_name().expect("file name"));
    tmp_name.push(".tmp");
    let tmp = dir.join(tmp_name);
    fs::write(&tmp, content).map_err(io_err(&tmp))?;
    fs::rename(&tmp, target).map_err(io_err(target))
}
