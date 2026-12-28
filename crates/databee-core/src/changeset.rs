//! Applying changesets to a project directory, with a history for `undo`.
//!
//! A changeset is applied in memory (`databee-changeset`), validated, and only then written.
//! Before the first file is touched, the old content of every affected file goes into
//! `.databee/history/<nr>.json`; if writing fails, the files are restored and the entry is
//! removed. `undo` takes the newest entry back, but only if the project still has the
//! revision that entry produced. The entries before it that carry the same `group` and lead
//! up to it without a gap are taken back with it.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use databee_changeset::{
    Changeset, STALE_REVISION, UNDO_NOT_POSSIBLE, apply_ops, revision as model_revision,
};
use databee_model::{Diagnostic, Files, IdGen, RelativePath};
use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::check::lint_loaded;
use crate::ops::{open_existing, require_project};
use crate::project::{self, ProjectError, write_atomic};

pub const HISTORY_DIR: &str = ".databee/history";
const HISTORY_FORMAT: u32 = 1;

/// One file that a changeset or an undo changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: String,
    /// `created`, `modified` or `deleted`.
    pub change: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChangesetReport {
    /// The files were written.
    pub applied: bool,
    pub dry_run: bool,
    pub base_revision: String,
    /// The revision after the changeset; the current one if it was rejected or is a dry run.
    pub revision: String,
    /// Label (without `@`) to the ID of the object it names. The IDs of a dry run are
    /// provisional: the real run creates new ones.
    pub labels: std::collections::BTreeMap<String, String>,
    /// Files that were written, or would be for a dry run.
    pub changed_files: Vec<ChangedFile>,
    /// Why a changeset was rejected, validation findings and lint findings.
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UndoReport {
    pub undone: bool,
    /// Number of the newest history entry that was taken back.
    pub history_entry: Option<u32>,
    /// All history entries that were taken back, newest first.
    pub history_entries: Vec<u32>,
    pub revision: String,
    pub changed_files: Vec<ChangedFile>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RevisionReport {
    pub project: String,
    pub revision: String,
}

#[derive(Serialize, Deserialize)]
struct HistoryEntry {
    format: u32,
    nr: u32,
    before_revision: String,
    after_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    files: Vec<HistoryFile>,
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    path: String,
    /// Content before the change; `None` if the file did not exist.
    before: Option<String>,
}

/// A file going from `before` to `after` (`None`: does not exist).
struct Edit {
    rel: RelativePath,
    before: Option<String>,
    after: Option<String>,
}

impl Edit {
    fn changed(&self) -> ChangedFile {
        ChangedFile {
            path: self.rel.as_str().to_owned(),
            change: match (&self.before, &self.after) {
                (None, _) => "created",
                (_, None) => "deleted",
                _ => "modified",
            },
        }
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, CoreError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ProjectError::Io {
            path: path.to_owned(),
            source,
        }
        .into()),
    }
}

/// Edits that turn the files on disk into `new`: written files that differ, and entity files
/// that no longer belong to the project.
fn edits_for(root: &Path, new: &Files) -> Result<Vec<Edit>, CoreError> {
    let mut edits = Vec::new();
    for stale in project::stale_files(root, new)? {
        let rel = project::relative(root, &stale);
        let before = read_optional(&stale)?;
        edits.push(Edit {
            rel,
            before,
            after: None,
        });
    }
    for (rel, content) in new {
        let before = read_optional(&root.join(rel.as_str()))?;
        if before.as_deref() != Some(content.as_str()) {
            edits.push(Edit {
                rel: rel.clone(),
                before,
                after: Some(content.clone()),
            });
        }
    }
    Ok(edits)
}

fn put(root: &Path, content: Option<&str>, rel: &RelativePath) -> Result<(), ProjectError> {
    let path = root.join(rel.as_str());
    match content {
        Some(text) => write_atomic(&path, text),
        None => {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(source) => return Err(ProjectError::Io { path, source }),
            }
            if let Some(dir) = path.parent() {
                // Only succeeds for an empty directory, which is what we want.
                let _ = fs::remove_dir(dir);
            }
            Ok(())
        }
    }
}

/// Writes all edits; on the first failure, puts every touched file back as it was.
fn commit(root: &Path, edits: &[Edit]) -> Result<(), ProjectError> {
    for (i, edit) in edits.iter().enumerate() {
        if let Err(e) = put(root, edit.after.as_deref(), &edit.rel) {
            for done in &edits[..=i] {
                let _ = put(root, done.before.as_deref(), &done.rel);
                let tmp = root.join(done.rel.as_str());
                if let (Some(dir), Some(name)) = (tmp.parent(), tmp.file_name()) {
                    let mut tmp_name = std::ffi::OsString::from(".");
                    tmp_name.push(name);
                    tmp_name.push(".tmp");
                    let _ = fs::remove_file(dir.join(tmp_name));
                    let _ = fs::remove_dir(dir);
                }
            }
            return Err(e);
        }
    }
    Ok(())
}

fn history_dir(root: &Path) -> std::path::PathBuf {
    root.join(HISTORY_DIR)
}

fn history_numbers(root: &Path) -> Vec<u32> {
    let mut numbers: Vec<u32> = fs::read_dir(history_dir(root))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".json")?.parse().ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers
}

fn history_path(root: &Path, nr: u32) -> std::path::PathBuf {
    history_dir(root).join(format!("{nr:06}.json"))
}

pub(crate) fn revision_of(project: &databee_model::Project) -> Result<String, CoreError> {
    model_revision(project).map_err(|d| ProjectError::Invalid(d).into())
}

fn load_for_change(root: &Path) -> Result<databee_model::Loaded, CoreError> {
    let loaded = open_existing(root)?;
    let broken: Vec<Diagnostic> = loaded
        .diagnostics
        .iter()
        .filter(|d| d.is_error() && d.rule_id.starts_with("DB-FMT"))
        .cloned()
        .collect();
    if broken.is_empty() {
        Ok(loaded)
    } else {
        Err(ProjectError::Invalid(broken).into())
    }
}

/// The revision of the project in `path`.
pub fn revision(path: &Path) -> Result<RevisionReport, CoreError> {
    let loaded = open_existing(path)?;
    Ok(RevisionReport {
        revision: revision_of(&loaded.project)?,
        project: loaded.project.name,
    })
}

/// Writes the history entry for `edits` first, then the files; if writing fails, the files are
/// restored and the entry is removed.
fn record_and_commit(
    root: &Path,
    before_revision: String,
    after_revision: String,
    group: Option<String>,
    edits: &[Edit],
) -> Result<(), CoreError> {
    let nr = history_numbers(root).last().map_or(1, |n| n + 1);
    let entry = HistoryEntry {
        format: HISTORY_FORMAT,
        nr,
        before_revision,
        after_revision,
        group,
        files: edits
            .iter()
            .map(|e| HistoryFile {
                path: e.rel.as_str().to_owned(),
                before: e.before.clone(),
            })
            .collect(),
    };
    let mut text = serde_json::to_string_pretty(&entry).expect("history entries serialize");
    text.push('\n');
    let entry_path = history_path(root, nr);
    write_atomic(&entry_path, &text)?;
    if let Err(e) = commit(root, edits) {
        let _ = fs::remove_file(&entry_path);
        return Err(e.into());
    }
    Ok(())
}

/// Writes the files of `new` that differ from `old` (the loaded state of `root`) with an undo
/// history entry, like an applied changeset. Writes nothing if no file differs.
pub(crate) fn write_fixed(root: &Path, old: &Files, new: &Files) -> Result<(), CoreError> {
    let mut edits = Vec::new();
    for (rel, content) in new {
        if old.get(rel) != Some(content) {
            edits.push(Edit {
                rel: rel.clone(),
                before: read_optional(&root.join(rel.as_str()))?,
                after: Some(content.clone()),
            });
        }
    }
    if edits.is_empty() {
        return Ok(());
    }
    let revision_of_files = |files: &Files| {
        databee_model::from_files(files)
            .map_err(|d| CoreError::from(ProjectError::Invalid(d)))
            .and_then(|loaded| revision_of(&loaded.project))
    };
    record_and_commit(
        root,
        revision_of_files(old)?,
        revision_of_files(new)?,
        None,
        &edits,
    )
}

/// Applies a changeset as a whole or not at all. A rejected changeset (stale revision,
/// unresolvable reference, validation error) leaves all files untouched and is reported
/// in `diagnostics` with `applied: false`.
pub fn apply_changeset(
    path: &Path,
    changeset: &Changeset,
    ids: &mut dyn IdGen,
) -> Result<ChangesetReport, CoreError> {
    require_project(path)?;
    let _lock = (!changeset.dry_run)
        .then(|| project::lock(path))
        .transpose()?;
    let loaded = load_for_change(path)?;
    let current = revision_of(&loaded.project)?;
    let mut report = ChangesetReport {
        applied: false,
        dry_run: changeset.dry_run,
        base_revision: changeset.base_revision.clone(),
        revision: current.clone(),
        labels: Default::default(),
        changed_files: Vec::new(),
        diagnostics: Vec::new(),
    };
    if changeset.base_revision != current {
        report.diagnostics.push(Diagnostic::error(
            STALE_REVISION,
            format!(
                "the changeset is based on revision {}, but the project is at {current}; read the model again and rebuild the changeset",
                changeset.base_revision
            ),
        ));
        return Ok(report);
    }
    let applied = match apply_ops(&loaded.project, &changeset.ops, ids) {
        Ok(a) => a,
        Err(diagnostics) => {
            report.diagnostics = diagnostics;
            return Ok(report);
        }
    };
    let validation = databee_validate::validate(&applied.project);
    let rejected = validation.iter().any(Diagnostic::is_error);
    report.diagnostics = validation;
    if rejected {
        return Ok(report);
    }
    report.diagnostics.extend(lint_loaded(&applied.project));

    let new_revision = revision_of(&applied.project)?;
    let files = project::render_files(path, &applied.project)?;
    let edits = edits_for(path, &files)?;
    report.labels = applied
        .labels
        .iter()
        .map(|(k, v)| (k.clone(), v.to_string()))
        .collect();
    report.changed_files = edits.iter().map(Edit::changed).collect();
    if changeset.dry_run {
        return Ok(report);
    }
    report.revision = new_revision.clone();
    if edits.is_empty() {
        report.applied = true;
        return Ok(report);
    }

    record_and_commit(path, current, new_revision, changeset.group.clone(), &edits)?;
    report.applied = true;
    Ok(report)
}

/// Like `apply_changeset`, with fresh random IDs for new objects.
pub fn apply_changeset_system(
    path: &Path,
    changeset: &Changeset,
) -> Result<ChangesetReport, CoreError> {
    apply_changeset(path, changeset, &mut databee_model::SystemIdGen)
}

/// Whether `undo` would take a step back right now; changes nothing.
#[derive(Clone, Debug, Serialize)]
pub struct UndoStatus {
    pub available: bool,
    /// Number of the newest history entry `undo` would take back.
    pub history_entry: Option<u32>,
    /// All history entries `undo` would take back, newest first.
    pub history_entries: Vec<u32>,
    pub revision: String,
    /// Why undo is not possible (empty when it is).
    pub diagnostics: Vec<Diagnostic>,
}

fn read_entry(path: &Path) -> Result<HistoryEntry, CoreError> {
    let text = fs::read_to_string(path).map_err(|source| ProjectError::Io {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|e| {
        CoreError::Usage(format!(
            "history entry {} is not readable: {e}",
            path.display()
        ))
    })
}

/// Number, path and content of the history entries of one undo step, newest first.
type UndoStep = Vec<(u32, PathBuf, HistoryEntry)>;

/// The history entries of the next undo step, or the reason there is none.
fn undo_target(path: &Path, current: &str) -> Result<Result<UndoStep, Diagnostic>, CoreError> {
    let refuse = |message: String| Diagnostic::error(UNDO_NOT_POSSIBLE, message);
    let mut numbers = history_numbers(path).into_iter().rev();
    let Some(nr) = numbers.next() else {
        return Ok(Err(refuse("there is no changeset to undo".to_owned())));
    };
    let entry_path = history_path(path, nr);
    let entry = read_entry(&entry_path)?;
    if entry.after_revision != current {
        return Ok(Err(refuse(format!(
            "the project changed after changeset {nr} (revision {current}, expected {}); undo would overwrite those changes",
            entry.after_revision
        ))));
    }
    let group = entry.group.clone();
    let mut before = entry.before_revision.clone();
    let mut target = vec![(nr, entry_path, entry)];
    if group.is_some() {
        for nr in numbers {
            let entry_path = history_path(path, nr);
            let entry = read_entry(&entry_path)?;
            if entry.group != group || entry.after_revision != before {
                break;
            }
            before = entry.before_revision.clone();
            target.push((nr, entry_path, entry));
        }
    }
    Ok(Ok(target))
}

/// Tells whether the newest changeset (or group) can be taken back, without taking it back.
pub fn undo_status(path: &Path) -> Result<UndoStatus, CoreError> {
    let loaded = open_existing(path)?;
    let current = revision_of(&loaded.project)?;
    let (history_entries, diagnostics) = match undo_target(path, &current)? {
        Ok(target) => (target.iter().map(|(nr, ..)| *nr).collect(), Vec::new()),
        Err(refusal) => (Vec::new(), vec![refusal]),
    };
    Ok(UndoStatus {
        available: !history_entries.is_empty(),
        history_entry: history_entries.first().copied(),
        history_entries,
        revision: current,
        diagnostics,
    })
}

/// Takes the newest changeset (or group) back, if the project is still at the revision it
/// produced.
pub fn undo(path: &Path) -> Result<UndoReport, CoreError> {
    require_project(path)?;
    let _lock = project::lock(path)?;
    let loaded = open_existing(path)?;
    let current = revision_of(&loaded.project)?;
    let mut report = UndoReport {
        undone: false,
        history_entry: None,
        history_entries: Vec::new(),
        revision: current.clone(),
        changed_files: Vec::new(),
        diagnostics: Vec::new(),
    };
    let target = match undo_target(path, &current)? {
        Ok(target) => target,
        Err(refusal) => {
            report.diagnostics.push(refusal);
            return Ok(report);
        }
    };
    // What each file held before the oldest entry that touches it.
    let mut files: Vec<HistoryFile> = Vec::new();
    let mut index = HashMap::new();
    let mut entries = Vec::new();
    for (nr, entry_path, entry) in target {
        for file in entry.files {
            match index.get(&file.path) {
                Some(&i) => files[i] = file,
                None => {
                    index.insert(file.path.clone(), files.len());
                    files.push(file);
                }
            }
        }
        report.revision = entry.before_revision;
        entries.push((nr, entry_path));
    }
    let mut edits = Vec::new();
    for file in files {
        let rel = RelativePath::new(file.path);
        let before = read_optional(&path.join(rel.as_str()))?;
        if before != file.before {
            edits.push(Edit {
                rel,
                before,
                after: file.before,
            });
        }
    }
    // Across a group, one file can appear under two spellings (dropped and added again in
    // another case); on a case-insensitive file system the removal has to come first.
    if entries.len() > 1 {
        edits.sort_by_key(|e| e.after.is_some());
    }
    commit(path, &edits)?;
    for (nr, entry_path) in entries {
        fs::remove_file(&entry_path).map_err(|source| ProjectError::Io {
            path: entry_path,
            source,
        })?;
        report.history_entries.push(nr);
    }
    report.undone = true;
    report.history_entry = report.history_entries.first().copied();
    report.changed_files = edits.iter().map(Edit::changed).collect();
    Ok(report)
}

/// Keeps the undo history out of version control.
pub(crate) fn ignore_databee_dir(root: &Path) -> Result<(), ProjectError> {
    ignore_dir(root, ".databee")
}

/// Adds `<dir>/` to the project's `.gitignore` unless an entry for it is there.
pub(crate) fn ignore_dir(root: &Path, dir: &str) -> Result<(), ProjectError> {
    let path = root.join(".gitignore");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    if existing.lines().any(|l| l.trim().trim_matches('/') == dir) {
        return Ok(());
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(dir);
    text.push_str("/\n");
    write_atomic(&path, &text)
}
