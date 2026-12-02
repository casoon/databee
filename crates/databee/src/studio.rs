//! `databee studio [path]`: opens a project in the installed databee studio.
//!
//! The app is looked for in this order:
//! 1. `databee-studio` on `PATH` (Linux, Windows, or a macOS binary placed there),
//! 2. the macOS bundle `databee Studio.app` in `/Applications` or `~/Applications`
//!    (`DATABEE_STUDIO_APP_DIRS`, a `PATH`-style list, replaces these two directories).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, bail};

pub const BINARY: &str = "databee-studio";
pub const BUNDLE: &str = "databee Studio.app";

#[derive(Debug, PartialEq, Eq)]
pub enum Launcher {
    /// An executable that takes the project path as its first argument.
    Binary(PathBuf),
    /// A macOS application bundle, opened with `open -n -a`.
    Bundle(PathBuf),
}

fn executable_name() -> String {
    format!("{BINARY}{}", std::env::consts::EXE_SUFFIX)
}

/// Finds the app in `path` (a `PATH`-style list) or, on macOS, in `app_dirs`.
pub fn locate(path: &OsStr, app_dirs: &[PathBuf]) -> Option<Launcher> {
    let name = executable_name();
    for dir in std::env::split_paths(path) {
        let candidate = dir.join(&name);
        if candidate.is_file() {
            return Some(Launcher::Binary(candidate));
        }
    }
    if cfg!(target_os = "macos") {
        for dir in app_dirs {
            let candidate = dir.join(BUNDLE);
            if candidate.is_dir() {
                return Some(Launcher::Bundle(candidate));
            }
        }
    }
    None
}

fn default_app_dirs() -> Vec<PathBuf> {
    if let Some(list) = std::env::var_os("DATABEE_STUDIO_APP_DIRS") {
        return std::env::split_paths(&list).collect();
    }
    let mut dirs = vec![PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        dirs.push(PathBuf::from(home).join("Applications"));
    }
    dirs
}

pub fn not_installed_message() -> String {
    format!(
        "databee studio is not installed: `{BINARY}` was not found on PATH{}. \
         Install the app and try again.",
        if cfg!(target_os = "macos") {
            format!(" and `{BUNDLE}` is not in /Applications or ~/Applications")
        } else {
            String::new()
        }
    )
}

/// Starts the app on `project` without waiting for it.
pub fn launch(project: &Path) -> Result<()> {
    if !project.join(databee_model::MANIFEST_PATH).exists() {
        bail!(
            "no databee project at {}; run `databee init` first",
            project.display()
        );
    }
    let project = project.canonicalize()?;
    let path: OsString = std::env::var_os("PATH").unwrap_or_default();
    let Some(launcher) = locate(&path, &default_app_dirs()) else {
        bail!("{}", not_installed_message());
    };
    let mut command = match &launcher {
        Launcher::Binary(exe) => {
            let mut c = Command::new(exe);
            c.arg(&project);
            c
        }
        Launcher::Bundle(app) => {
            let mut c = Command::new("open");
            c.args(["-n", "-a"]).arg(app).arg("--args").arg(&project);
            c
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_found_in_empty_directories() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            locate(tmp.path().as_os_str(), &[tmp.path().to_owned()]),
            None
        );
    }

    #[test]
    fn a_binary_on_the_path_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join(executable_name());
        std::fs::write(&exe, "").unwrap();
        assert_eq!(
            locate(tmp.path().as_os_str(), &[]),
            Some(Launcher::Binary(exe))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_bundle_in_an_application_directory_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle = tmp.path().join(BUNDLE);
        std::fs::create_dir(&bundle).unwrap();
        assert_eq!(
            locate(OsStr::new(""), &[tmp.path().to_owned()]),
            Some(Launcher::Bundle(bundle))
        );
    }
}
