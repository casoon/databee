//! File watcher on `schema/`, `project.toml` and `diagrams/layout.json`. Events are
//! debounced; a change is only reported if the revision or the layout differs from what
//! the session itself wrote last, so our own writes never come back as events.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde::Serialize;

use crate::session::{Session, stamp_of};

pub use notify::RecommendedWatcher as Watcher;

/// Quiet time after the last file event before the project is looked at again.
const DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    /// The new model revision; `None` if the project does not load right now.
    pub revision: Option<String>,
    pub schema_changed: bool,
    pub layout_changed: bool,
}

fn relevant(dir: &Path, path: &Path) -> bool {
    path.starts_with(dir.join("schema"))
        || path == dir.join("project.toml")
        || path == dir.join(databee_core::layout::LAYOUT_PATH)
}

pub(crate) fn start(
    session: Session,
    dir: PathBuf,
    emit: impl Fn(Change) + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(move |e| {
        let _ = tx.send(e);
    })?;
    watcher.watch(&dir, RecursiveMode::Recursive)?;
    std::thread::spawn(move || {
        let is_hit = |e: notify::Result<notify::Event>| {
            e.is_ok_and(|e| {
                !matches!(e.kind, EventKind::Access(_)) && e.paths.iter().any(|p| relevant(&dir, p))
            })
        };
        // Ends when the watcher (and with it the sender) is dropped.
        while let Ok(first) = rx.recv() {
            let mut hit = is_hit(first);
            while let Ok(next) = rx.recv_timeout(DEBOUNCE) {
                hit |= is_hit(next);
            }
            if !hit {
                continue;
            }
            let mut inner = session.lock();
            if inner.dir.as_deref() != Some(dir.as_path()) {
                return;
            }
            let now = stamp_of(&dir);
            let Some(before) = inner.stamp.replace(now.clone()) else {
                continue;
            };
            let change = Change {
                revision: (!now.revision.starts_with("error:")).then(|| now.revision.clone()),
                schema_changed: before.revision != now.revision,
                layout_changed: before.layout != now.layout,
            };
            drop(inner);
            if change.schema_changed || change.layout_changed {
                emit(change);
            }
        }
    });
    Ok(watcher)
}
