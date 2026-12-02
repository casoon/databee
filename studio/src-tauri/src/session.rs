//! The open project and the operations the webview may call. Every function is a thin
//! wrapper around `databee-core`; there is no logic of our own beyond serialization of
//! access and the bookkeeping that tells our own writes from foreign ones.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use databee_core::connections::config_dir;
use databee_core::layout::{BoxPosition, auto_layout, read_layout, set_positions};
use databee_core::{
    AlterReport, AlterRequest, ApprovalReport, Changeset, ChangesetReport, DdlReport, FixReport,
    LintReport, PlanShow, SchemaView, SnapshotReport, UndoReport, UndoStatus, ValidateReport,
};
use databee_model::Id;
use databee_viz::Position;
use serde::Serialize;

use crate::watch::{self, Change, Watcher};

pub type Result<T> = std::result::Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// What the watcher compares: the model revision and the text of `diagrams/layout.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub revision: String,
    pub layout: Option<String>,
}

pub(crate) fn stamp_of(dir: &Path) -> Stamp {
    Stamp {
        revision: databee_core::revision(dir).map_or_else(|e| format!("error:{e}"), |r| r.revision),
        layout: std::fs::read_to_string(dir.join(databee_core::layout::LAYOUT_PATH)).ok(),
    }
}

#[derive(Default)]
pub(crate) struct Inner {
    pub dir: Option<PathBuf>,
    pub stamp: Option<Stamp>,
    watcher: Option<Watcher>,
}

#[derive(Clone, Default)]
pub struct Session(pub(crate) Arc<Mutex<Inner>>);

#[derive(Clone, Debug, Serialize)]
pub struct ProjectInfo {
    pub path: String,
    pub name: String,
    pub revision: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct LayoutView {
    /// Positions saved in `diagrams/layout.json`.
    pub saved: BTreeMap<Id, Position>,
}

impl Session {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` on the open project, holding the lock; `write` refreshes the stamp afterwards
    /// so the watcher does not report our own change.
    fn with<T>(&self, write: bool, f: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        let mut g = self.lock();
        let dir = g.dir.clone().ok_or("no project is open")?;
        let out = f(&dir);
        if write {
            g.stamp = Some(stamp_of(&dir));
        }
        out
    }

    /// Opens `path` and starts watching it; `emit` receives changes made from outside.
    pub fn open(&self, path: &Path, emit: impl Fn(Change) + Send + 'static) -> Result<ProjectInfo> {
        let dir = path.canonicalize().map_err(err)?;
        let report = databee_core::revision(&dir).map_err(err)?;
        let mut g = self.lock();
        g.watcher = None;
        g.dir = Some(dir.clone());
        g.stamp = Some(stamp_of(&dir));
        g.watcher = Some(watch::start(self.clone(), dir.clone(), emit).map_err(err)?);
        Ok(ProjectInfo {
            path: dir.display().to_string(),
            name: report.project,
            revision: report.revision,
        })
    }

    pub fn revision(&self) -> Result<String> {
        self.with(false, |d| {
            Ok(databee_core::revision(d).map_err(err)?.revision)
        })
    }

    pub fn schema_get(&self) -> Result<SchemaView> {
        self.with(false, |d| databee_core::schema_get(d).map_err(err))
    }

    pub fn validate(&self) -> Result<ValidateReport> {
        self.with(false, |d| databee_core::validate(d, false).map_err(err))
    }

    pub fn lint(&self) -> Result<LintReport> {
        self.with(false, |d| databee_core::lint(d, false, None).map_err(err))
    }

    pub fn layout_get(&self) -> Result<LayoutView> {
        self.with(false, |d| {
            Ok(LayoutView {
                saved: read_layout(d)
                    .map_err(err)?
                    .map(|l| l.entities)
                    .unwrap_or_default(),
            })
        })
    }

    pub fn layout_auto(&self) -> Result<Vec<BoxPosition>> {
        self.with(false, |d| auto_layout(d).map_err(err))
    }

    pub fn apply_changeset(&self, changeset: Changeset) -> Result<ChangesetReport> {
        self.with(true, |d| {
            databee_core::apply_changeset_system(d, &changeset).map_err(err)
        })
    }

    pub fn undo(&self) -> Result<UndoReport> {
        self.with(true, |d| databee_core::undo(d).map_err(err))
    }

    pub fn undo_status(&self) -> Result<UndoStatus> {
        self.with(false, |d| databee_core::undo_status(d).map_err(err))
    }

    pub fn apply_fix(
        &self,
        base_revision: &str,
        rule_id: &str,
        target: Option<Id>,
        json_path: Option<&str>,
    ) -> Result<FixReport> {
        self.with(true, |d| {
            databee_core::apply_fix(d, base_revision, rule_id, target, json_path).map_err(err)
        })
    }

    /// Saves entity positions only.
    pub fn layout_save(&self, positions: BTreeMap<Id, Position>) -> Result<()> {
        self.with(true, |d| {
            set_positions(d, &positions).map(|_| ()).map_err(err)
        })
    }

    pub fn generate_ddl(&self) -> Result<DdlReport> {
        self.with(false, |d| databee_core::generate_ddl(d).map_err(err))
    }

    pub fn snapshot(&self, name: Option<&str>) -> Result<SnapshotReport> {
        self.with(false, |d| databee_core::snapshot(d, name).map_err(err))
    }

    /// Names of the snapshots of the project, oldest first.
    pub fn snapshot_list(&self) -> Result<Vec<String>> {
        self.with(false, |d| databee_core::list_snapshots(d).map_err(err))
    }

    pub fn generate_alter(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        renames: &[String],
        name: Option<&str>,
    ) -> Result<AlterReport> {
        self.with(false, |d| {
            databee_core::generate_alter(AlterRequest {
                project_dir: d,
                from,
                to,
                renames,
                name,
            })
            .map_err(err)
        })
    }

    pub fn plan_show(&self, name: &str) -> Result<PlanShow> {
        self.with(false, |d| {
            databee_core::show_plan(d, &config_dir().map_err(err)?, name).map_err(err)
        })
    }

    /// Approves a plan through `approve_plan`. The confirmation comes from the dialog of the
    /// UI: it must send the hash it showed, and for a plan with destructive steps the plan
    /// name typed by the person. Anything else is declined.
    pub fn plan_approve(
        &self,
        name: &str,
        shown_hash: &str,
        typed_name: Option<&str>,
    ) -> Result<ApprovalReport> {
        self.with(false, |d| {
            databee_core::approve_plan(d, &config_dir().map_err(err)?, name, &mut |show| {
                show.plan_hash == shown_hash
                    && (!show.steps.iter().any(|s| s.destructive) || typed_name == Some(name))
            })
            .map_err(err)
        })
    }
}
