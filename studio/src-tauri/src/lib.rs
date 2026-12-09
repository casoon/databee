//! databee studio: Tauri shell around `databee-core`.

pub mod session;
pub mod watch;

use std::collections::BTreeMap;
use std::path::PathBuf;

use databee_core::layout::BoxPosition;
use databee_core::{
    AlterReport, ApprovalReport, Changeset, ChangesetReport, DdlReport, FixReport, LintReport,
    PlanShow, SchemaView, SnapshotReport, UndoReport, UndoStatus, ValidateReport,
};
use databee_model::Id;
use databee_viz::Position;
use session::{LayoutView, ProjectInfo, Result, Session};
use tauri::{AppHandle, Emitter, State};

/// Event the watcher sends when the project changed on disk (payload: `watch::Change`).
pub const PROJECT_CHANGED: &str = "project-changed";

/// The project path given on the command line, if any.
struct StartupPath(Option<String>);

#[tauri::command]
fn startup_project(startup: State<'_, StartupPath>) -> Option<String> {
    startup.0.clone()
}

#[tauri::command]
fn open_project(app: AppHandle, session: State<'_, Session>, path: String) -> Result<ProjectInfo> {
    session.open(&PathBuf::from(path), move |change| {
        let _ = app.emit(PROJECT_CHANGED, change);
    })
}

#[tauri::command]
fn revision(session: State<'_, Session>) -> Result<String> {
    session.revision()
}

#[tauri::command]
fn schema_get(session: State<'_, Session>) -> Result<SchemaView> {
    session.schema_get()
}

#[tauri::command]
fn validate(session: State<'_, Session>) -> Result<ValidateReport> {
    session.validate()
}

#[tauri::command]
fn lint(session: State<'_, Session>) -> Result<LintReport> {
    session.lint()
}

#[tauri::command]
fn layout_get(session: State<'_, Session>) -> Result<LayoutView> {
    session.layout_get()
}

#[tauri::command]
fn layout_auto(session: State<'_, Session>) -> Result<Vec<BoxPosition>> {
    session.layout_auto()
}

#[tauri::command]
fn apply_changeset(session: State<'_, Session>, changeset: Changeset) -> Result<ChangesetReport> {
    session.apply_changeset(changeset)
}

#[tauri::command]
fn undo(session: State<'_, Session>) -> Result<UndoReport> {
    session.undo()
}

#[tauri::command]
fn undo_status(session: State<'_, Session>) -> Result<UndoStatus> {
    session.undo_status()
}

#[tauri::command]
fn apply_fix(
    session: State<'_, Session>,
    base_revision: String,
    rule_id: String,
    target: Option<Id>,
    json_path: Option<String>,
) -> Result<FixReport> {
    session.apply_fix(&base_revision, &rule_id, target, json_path.as_deref())
}

#[tauri::command]
fn layout_save(session: State<'_, Session>, positions: BTreeMap<Id, Position>) -> Result<()> {
    session.layout_save(positions)
}

#[tauri::command]
fn generate_ddl(session: State<'_, Session>) -> Result<DdlReport> {
    session.generate_ddl()
}

#[tauri::command]
fn snapshot(session: State<'_, Session>, name: Option<String>) -> Result<SnapshotReport> {
    session.snapshot(name.as_deref())
}

#[tauri::command]
fn snapshot_list(session: State<'_, Session>) -> Result<Vec<String>> {
    session.snapshot_list()
}

#[tauri::command]
fn generate_alter(
    session: State<'_, Session>,
    from: Option<String>,
    to: Option<String>,
    renames: Option<Vec<String>>,
    name: Option<String>,
) -> Result<AlterReport> {
    session.generate_alter(
        from.as_deref(),
        to.as_deref(),
        &renames.unwrap_or_default(),
        name.as_deref(),
    )
}

#[tauri::command]
fn plan_show(session: State<'_, Session>, name: String) -> Result<PlanShow> {
    session.plan_show(&name)
}

#[tauri::command]
fn plan_approve(
    session: State<'_, Session>,
    name: String,
    shown_hash: String,
    typed_name: Option<String>,
) -> Result<ApprovalReport> {
    session.plan_approve(&name, &shown_hash, typed_name.as_deref())
}

fn startup_path() -> Option<String> {
    let arg = std::env::args().nth(1);
    #[cfg(feature = "e2e")]
    let arg = arg.or_else(|| std::env::var("DATABEE_STUDIO_PROJECT").ok());
    arg
}

pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(feature = "e2e")]
    let builder = builder
        .plugin(tauri_plugin_wdio::init())
        .plugin(tauri_plugin_wdio_webdriver::init())
        .setup(|app| {
            // Granted only in e2e builds; capabilities/default.json stays minimal.
            use tauri::Manager;
            app.add_capability(
                r#"{"identifier":"e2e","windows":["main"],"permissions":["wdio:allow-execute","wdio-webdriver:default"]}"#,
            )?;
            Ok(())
        });
    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(Session::default())
        .manage(StartupPath(startup_path()))
        .invoke_handler(tauri::generate_handler![
            startup_project,
            open_project,
            revision,
            schema_get,
            validate,
            lint,
            layout_get,
            layout_auto,
            apply_changeset,
            undo,
            undo_status,
            apply_fix,
            layout_save,
            generate_ddl,
            snapshot,
            snapshot_list,
            generate_alter,
            plan_show,
            plan_approve,
        ])
        .run(tauri::generate_context!())
        .expect("error while running databee studio");
}
