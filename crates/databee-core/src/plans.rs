//! ALTER plans on disk (`plans/<name>.json`, `.sql`) and their approval.
//!
//! The plan file carries the plan, the source and target model files and the
//! plan hash. The hash is SHA-256 over the canonical JSON of the file without
//! its `plan_hash` field. An approval belongs to one hash and lives in
//! `<config_dir>/approvals/<hash>.toml`, outside the project; a changed plan
//! has another hash and therefore no approval.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use databee_diff::diff;
use databee_model::{Diagnostic, Files, Project, RelativePath, from_files, to_files};
use databee_postgres::{AlterOptions, AlterPlan, plan_alter, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::CoreError;
use crate::ops::open_existing;
use crate::project::{self, ProjectError};
use crate::snapshot::{check_name, list_snapshots, load_snapshot, utc_iso, utc_stamp};

pub const PLANS_DIR: &str = "plans";
pub const APPROVALS_DIR: &str = "approvals";
const PLAN_FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanFile {
    pub format: u32,
    pub name: String,
    /// `snapshot:<name>` or `current`.
    pub from: String,
    pub to: String,
    pub plan: AlterPlan,
    /// Model files of the source and target stage (`project.toml` and `schema/`).
    pub source: BTreeMap<String, String>,
    pub target: BTreeMap<String, String>,
    pub plan_hash: String,
}

impl PlanFile {
    fn model(files: &BTreeMap<String, String>) -> Result<Project, CoreError> {
        let files: Files = files
            .iter()
            .map(|(k, v)| (RelativePath::new(k.clone()), v.clone()))
            .collect();
        let loaded = from_files(&files).map_err(ProjectError::Invalid)?;
        Ok(loaded.project)
    }

    pub fn source_model(&self) -> Result<Project, CoreError> {
        Self::model(&self.source)
    }

    pub fn target_model(&self) -> Result<Project, CoreError> {
        Self::model(&self.target)
    }

    /// The hash of the content, whatever `plan_hash` says.
    pub fn compute_hash(&self) -> String {
        let mut value = serde_json::to_value(self).expect("plan files serialize");
        value
            .as_object_mut()
            .expect("plan files are objects")
            .remove("plan_hash");
        let mut text = String::new();
        canonical_json(&value, &mut text);
        sha256_hex(text.as_bytes())
    }
}

/// Compact JSON with sorted keys.
fn canonical_json(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            out.push('{');
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            for (i, (k, v)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string"));
                out.push(':');
                canonical_json(v, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_json(v, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn files_map(project: &Project) -> Result<BTreeMap<String, String>, CoreError> {
    let files = to_files(project).map_err(ProjectError::Invalid)?;
    Ok(files
        .into_iter()
        .map(|(k, v)| (k.as_str().to_owned(), v))
        .collect())
}

pub(crate) fn plan_paths(project_dir: &Path, name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = project_dir.join(PLANS_DIR);
    (
        dir.join(format!("{name}.json")),
        dir.join(format!("{name}.sql")),
        dir.join(format!("{name}.progress.json")),
    )
}

pub struct AlterRequest<'a> {
    pub project_dir: &'a Path,
    /// Snapshot to start from; the newest one if `None`.
    pub from: Option<&'a str>,
    /// Snapshot to end at; the current model if `None`.
    pub to: Option<&'a str>,
    /// Confirmed renames as `old=new`.
    pub renames: &'a [String],
    pub name: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AlterReport {
    pub name: String,
    pub plan_file: PathBuf,
    pub script_file: PathBuf,
    pub plan_hash: String,
    pub from: String,
    pub to: String,
    pub steps: usize,
    pub destructive: usize,
    pub rewrites: usize,
    pub backfills: usize,
    /// False if the diagnostics contain an error.
    pub applicable: bool,
    pub diagnostics: Vec<Diagnostic>,
}

fn loaded_stage(
    project_dir: &Path,
    snapshot: Option<&str>,
    newest: bool,
) -> Result<(String, Project), CoreError> {
    let (label, loaded) = match snapshot {
        Some(name) => (
            format!("snapshot:{name}"),
            load_snapshot(project_dir, name)?,
        ),
        None if newest => {
            let name = list_snapshots(project_dir)?.pop().ok_or_else(|| {
                CoreError::Usage(
                    "no snapshot to start from; create one with `databee snapshot`".to_owned(),
                )
            })?;
            (
                format!("snapshot:{name}"),
                load_snapshot(project_dir, &name)?,
            )
        }
        None => ("current".to_owned(), open_existing(project_dir)?),
    };
    let errors: Vec<Diagnostic> = loaded
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(ProjectError::Invalid(errors).into());
    }
    Ok((label, loaded.project))
}

/// Plans the change from one model stage to another and writes `plans/<name>.json` and `.sql`.
pub fn generate_alter(req: AlterRequest<'_>) -> Result<AlterReport, CoreError> {
    let (from, old) = loaded_stage(req.project_dir, req.from, true)?;
    let (to, new) = loaded_stage(req.project_dir, req.to, false)?;
    if new.dialect != databee_adapter::Dialect::Postgres {
        return Err(CoreError::Usage(format!(
            "ALTER plans exist only for PostgreSQL; the project dialect is {}",
            new.dialect
        )));
    }
    let mut renames = Vec::new();
    for r in req.renames {
        match r.split_once('=') {
            Some((a, b)) if !a.is_empty() && !b.is_empty() => {
                renames.push((a.to_owned(), b.to_owned()));
            }
            _ => {
                return Err(CoreError::Usage(format!(
                    "invalid --rename `{r}`; expected old=new, e.g. public.order=public.purchase"
                )));
            }
        }
    }
    let name = match req.name {
        Some(n) => n.to_owned(),
        None => {
            let secs = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            format!("alter-{}", utc_stamp(secs))
        }
    };
    check_name(&name)?;
    let (json_path, sql_path, progress_path) = plan_paths(req.project_dir, &name);
    if progress_path.exists() {
        return Err(CoreError::Usage(format!(
            "plan `{name}` has been (partly) applied and cannot be replaced; choose another --name"
        )));
    }

    let changes = diff(&old, &new);
    let plan = plan_alter(&old, &new, &changes, &AlterOptions { renames });
    let mut file = PlanFile {
        format: PLAN_FORMAT,
        name: name.clone(),
        from: from.clone(),
        to: to.clone(),
        plan,
        source: files_map(&old)?,
        target: files_map(&new)?,
        plan_hash: String::new(),
    };
    file.plan_hash = file.compute_hash();

    let mut json = serde_json::to_string_pretty(&file).expect("plan files serialize");
    json.push('\n');
    project::write_atomic(&json_path, &json)?;
    let script = format!("-- plan hash {}\n{}", file.plan_hash, file.plan.to_script());
    project::write_atomic(&sql_path, &script)?;

    let count =
        |f: fn(&databee_postgres::Step) -> bool| file.plan.steps.iter().filter(|s| f(s)).count();
    let mut diagnostics = file.plan.diagnostics.clone();
    diagnostics.extend(databee_lint::lint_plan(&file.plan, &new.lint));
    Ok(AlterReport {
        name,
        plan_file: json_path,
        script_file: sql_path,
        plan_hash: file.plan_hash.clone(),
        from,
        to,
        steps: file.plan.steps.len(),
        destructive: count(|s| s.destructive),
        rewrites: count(|s| s.rewrite),
        backfills: count(|s| s.backfill_required),
        applicable: file.plan.is_applicable(),
        diagnostics,
    })
}

/// A plan read from disk; `hash` is computed from its content.
#[derive(Clone, Debug)]
pub struct LoadedPlan {
    pub file: PlanFile,
    pub hash: String,
}

impl LoadedPlan {
    /// True if the stored hash matches the content.
    pub fn intact(&self) -> bool {
        self.file.plan_hash == self.hash
    }
}

pub fn load_plan(project_dir: &Path, name: &str) -> Result<LoadedPlan, CoreError> {
    check_name(name)?;
    let (json_path, _, _) = plan_paths(project_dir, name);
    let text = std::fs::read_to_string(&json_path)
        .map_err(|_| CoreError::Usage(format!("no plan named `{name}`")))?;
    let file: PlanFile = serde_json::from_str(&text)
        .map_err(|e| CoreError::Usage(format!("plan `{name}` is not readable: {e}")))?;
    if file.format != PLAN_FORMAT {
        return Err(CoreError::Usage(format!(
            "plan `{name}` has format {}, expected {PLAN_FORMAT}",
            file.format
        )));
    }
    let hash = file.compute_hash();
    Ok(LoadedPlan { file, hash })
}

pub(crate) fn approval_path(config_dir: &Path, hash: &str) -> PathBuf {
    config_dir.join(APPROVALS_DIR).join(format!("{hash}.toml"))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Approval {
    pub(crate) plan_hash: String,
    pub(crate) plan: String,
    pub(crate) project: String,
    pub(crate) approved_at: String,
}

/// True if a human approved exactly this hash.
pub fn is_approved(config_dir: &Path, hash: &str) -> bool {
    std::fs::read_to_string(approval_path(config_dir, hash))
        .ok()
        .and_then(|t| toml::from_str::<Approval>(&t).ok())
        .is_some_and(|a| a.plan_hash == hash)
}

#[derive(Clone, Debug, Serialize)]
pub struct PlanShow {
    pub name: String,
    pub plan_hash: String,
    /// False if the file was changed after it was generated.
    pub intact: bool,
    pub approved: bool,
    pub from: String,
    pub to: String,
    pub applicable: bool,
    pub steps: Vec<databee_postgres::Step>,
    /// Steps already run by `plan apply`.
    pub applied_steps: usize,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn show_plan(project_dir: &Path, config_dir: &Path, name: &str) -> Result<PlanShow, CoreError> {
    let loaded = load_plan(project_dir, name)?;
    let mut diagnostics = loaded.file.plan.diagnostics.clone();
    let lint = loaded.file.target_model()?.lint;
    diagnostics.extend(databee_lint::lint_plan(&loaded.file.plan, &lint));
    Ok(PlanShow {
        name: loaded.file.name.clone(),
        approved: is_approved(config_dir, &loaded.hash),
        intact: loaded.intact(),
        plan_hash: loaded.hash,
        from: loaded.file.from.clone(),
        to: loaded.file.to.clone(),
        applicable: loaded.file.plan.is_applicable(),
        steps: loaded.file.plan.steps.clone(),
        applied_steps: crate::apply::read_progress(project_dir, name)
            .map_or(0, |p| p.completed_steps),
        diagnostics,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct ApprovalReport {
    pub name: String,
    pub plan_hash: String,
    pub approval_file: PathBuf,
}

/// Records an approval for the plan as it is now, if `confirm` agrees. `confirm`
/// receives what a human needs to decide and returns the decision; the CLI
/// asks on the terminal and tests pass a closure.
pub fn approve_plan(
    project_dir: &Path,
    config_dir: &Path,
    name: &str,
    confirm: &mut dyn FnMut(&PlanShow) -> bool,
) -> Result<ApprovalReport, CoreError> {
    let loaded = load_plan(project_dir, name)?;
    if !loaded.intact() {
        return Err(CoreError::Usage(format!(
            "plan `{name}` was changed after it was generated; generate it again"
        )));
    }
    if !loaded.file.plan.is_applicable() {
        return Err(CoreError::Usage(format!(
            "plan `{name}` has errors and cannot be applied; fix them and generate the plan again"
        )));
    }
    let show = show_plan(project_dir, config_dir, name)?;
    if !confirm(&show) {
        return Err(CoreError::Usage("approval declined".to_owned()));
    }
    let project = std::fs::canonicalize(project_dir)
        .unwrap_or_else(|_| project_dir.to_owned())
        .display()
        .to_string();
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let approval = Approval {
        plan_hash: loaded.hash.clone(),
        plan: name.to_owned(),
        project,
        approved_at: utc_iso(secs),
    };
    let path = approval_path(config_dir, &loaded.hash);
    project::write_atomic(
        &path,
        &toml::to_string(&approval).expect("approval serializes"),
    )?;
    Ok(ApprovalReport {
        name: name.to_owned(),
        plan_hash: loaded.hash,
        approval_file: path,
    })
}
