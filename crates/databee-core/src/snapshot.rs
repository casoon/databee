//! Snapshots: immutable copies of the model files under `snapshots/<name>/`.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use databee_model::{Diagnostic, Loaded, MANIFEST_PATH};
use serde::Serialize;

use crate::CoreError;
use crate::ops::open_existing;
use crate::project::{self, ProjectError};

pub const SNAPSHOTS_DIR: &str = "snapshots";

#[derive(Clone, Debug, Serialize)]
pub struct SnapshotReport {
    pub name: String,
    pub path: PathBuf,
    pub files: usize,
}

/// `(year, month, day, hour, minute, second)` in UTC.
fn utc_parts(secs: u64) -> (i64, i64, i64, u64, u64, u64) {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rem / 3_600, rem % 3_600 / 60, rem % 60)
}

/// `YYYYMMDD-HHMMSS` in UTC.
pub(crate) fn utc_stamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_parts(secs);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// `YYYY-MM-DDTHH:MM:SSZ` in UTC.
pub(crate) fn utc_iso(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_parts(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// The current time as `YYYY-MM-DDTHH:MM:SSZ`, for console messages.
pub fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc_iso(secs)
}

pub(crate) fn check_name(name: &str) -> Result<(), CoreError> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(CoreError::Usage(format!(
            "invalid snapshot name `{name}`; use letters, digits, `.`, `_` and `-`"
        )))
    }
}

/// Stores the current model files as `snapshots/<name>/`; the default name is
/// the UTC time. Existing snapshots are never overwritten.
pub fn snapshot(path: &Path, name: Option<&str>) -> Result<SnapshotReport, CoreError> {
    open_existing(path)?;
    let (files, loaded) = project::open_with_files(path)?;
    let errors: Vec<Diagnostic> = loaded
        .diagnostics
        .into_iter()
        .filter(Diagnostic::is_error)
        .collect();
    if !errors.is_empty() {
        return Err(ProjectError::Invalid(errors).into());
    }
    let name = match name {
        Some(n) => n.to_owned(),
        None => {
            let secs = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            utc_stamp(secs)
        }
    };
    check_name(&name)?;
    let dir = path.join(SNAPSHOTS_DIR).join(&name);
    if dir.exists() {
        return Err(CoreError::Usage(format!(
            "snapshot `{name}` already exists; snapshots are immutable"
        )));
    }
    let tmp = path.join(SNAPSHOTS_DIR).join(format!(".{name}.tmp"));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).map_err(|e| CoreError::Usage(e.to_string()))?;
    }
    for (rel, content) in &files {
        project::write_atomic(&tmp.join(rel.as_str()), content)?;
    }
    std::fs::rename(&tmp, &dir)
        .map_err(|e| CoreError::Usage(format!("cannot create snapshot {}: {e}", dir.display())))?;
    Ok(SnapshotReport {
        name,
        path: dir,
        files: files.len(),
    })
}

/// Loads `snapshots/<name>/` like a project.
pub fn load_snapshot(path: &Path, name: &str) -> Result<Loaded, CoreError> {
    check_name(name)?;
    let dir = path.join(SNAPSHOTS_DIR).join(name);
    if !dir.join(MANIFEST_PATH).exists() {
        return Err(CoreError::Usage(format!("no snapshot named `{name}`")));
    }
    Ok(project::open(&dir)?)
}

/// Names of all snapshots, oldest first (by creation time, then name).
pub fn list_snapshots(path: &Path) -> Result<Vec<String>, CoreError> {
    let dir = path.join(SNAPSHOTS_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let manifest = entry.path().join(MANIFEST_PATH);
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !manifest.is_file() {
            continue;
        }
        let modified = std::fs::metadata(&manifest)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        found.push((modified, name));
    }
    found.sort();
    Ok(found.into_iter().map(|(_, n)| n).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_is_utc_civil_time() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(1_709_164_800 + 3_661), "20240229-010101");
        assert_eq!(utc_stamp(1_798_761_599), "20261231-235959");
        assert_eq!(utc_iso(1_709_164_800 + 3_661), "2024-02-29T01:01:01Z");
    }

    #[test]
    fn names_are_restricted() {
        assert!(check_name("v1.2-final_x").is_ok());
        for bad in ["", ".hidden", "a/b", "..", "a b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
