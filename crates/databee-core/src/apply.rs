//! `plan apply`: runs an approved ALTER plan against a database.
//!
//! Before the first step the plan must be intact, approved for its current
//! hash and free of errors, and the database must still look like the plan's
//! source model. Steps run in transactional groups or one by one; progress
//! after every group lives in `plans/<name>.progress.json`, so a second run
//! continues after the last completed group (without the drift check). At the
//! end the database is read again and compared with the target model.

use std::path::Path;

use databee_adapter::{AdapterError, IntrospectOptions, SchemaIntrospector};
use databee_diff::compare;
use databee_model::{Diagnostic, Project, Severity};
use databee_postgres::{
    APPEND_COLUMN_RULE, DRIFT_RULE, PRE_DRIFT_RULE, PgExecutor, normalize_for_database,
};
use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::connections;
use crate::plans::{is_approved, load_plan, plan_paths};
use crate::project;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Progress {
    pub plan_hash: String,
    /// Steps that are done; always the end of a group.
    pub completed_steps: usize,
}

pub(crate) fn read_progress(project_dir: &Path, name: &str) -> Option<Progress> {
    let (_, _, path) = plan_paths(project_dir, name);
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub struct ApplyRequest<'a> {
    pub project_dir: &'a Path,
    pub config_dir: &'a Path,
    pub name: &'a str,
    pub connection: Option<&'a str>,
    pub url: Option<&'a str>,
    /// Stops cleanly after this many groups, as if the run had been interrupted.
    /// For tests; the CLI never sets it.
    pub stop_after_groups: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApplyReport {
    pub name: String,
    pub plan_hash: String,
    pub steps_total: usize,
    /// Steps done before this run (a resumed plan).
    pub resumed_from: usize,
    /// Steps run now.
    pub steps_applied: usize,
    /// All steps are done and the database matches the target model.
    pub completed: bool,
    pub diagnostics: Vec<Diagnostic>,
}

fn adapter_err(r: &connections::Resolved, e: AdapterError) -> CoreError {
    CoreError::Adapter(match e {
        AdapterError::Connection(m) => AdapterError::Connection(r.scrub(&m)),
        AdapterError::Query(m) => AdapterError::Query(r.scrub(&m)),
    })
}

fn first_line(sql: &str) -> &str {
    sql.lines().next().unwrap_or(sql)
}

/// The database as a model, limited to the namespaces of `model`.
async fn read_database(
    exec: &PgExecutor,
    model: &Project,
    resolved: &connections::Resolved,
) -> Result<Project, CoreError> {
    let names: Vec<String> = model.namespaces.iter().map(|n| n.name.clone()).collect();
    let opts = IntrospectOptions {
        namespaces: (!names.is_empty()).then_some(names),
    };
    let introspection = exec
        .introspector()
        .introspect(&opts)
        .await
        .map_err(|e| adapter_err(resolved, e))?;
    Ok(introspection.project)
}

fn differences(rule: &str, expected: &Project, actual: &Project, what: &str) -> Vec<Diagnostic> {
    differences_explained(rule, expected, actual, what, &|_| false)
}

/// Like `differences`; a difference for which `appended` returns true is only
/// reported as Info `DB-ALT-008`.
fn differences_explained(
    rule: &str,
    expected: &Project,
    actual: &Project,
    what: &str,
    appended: &dyn Fn(&databee_diff::Difference) -> bool,
) -> Vec<Diagnostic> {
    compare(expected, actual)
        .into_iter()
        .map(|d| {
            let explained = appended(&d);
            let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "(missing)".to_owned());
            Diagnostic::new(
                if explained { APPEND_COLUMN_RULE } else { rule },
                if explained {
                    Severity::Info
                } else {
                    Severity::Error
                },
                format!(
                    "{}: {what} has `{}`, expected `{}`{}",
                    d.path,
                    show(&d.right),
                    show(&d.left),
                    if explained {
                        " (PostgreSQL appends new columns)"
                    } else {
                        ""
                    }
                ),
            )
        })
        .collect()
}

/// A column order difference that only the columns added by the plan cause.
fn only_added_columns(source: &Project, target: &Project, d: &databee_diff::Difference) -> bool {
    let (Some(table), Some(left), Some(right)) = (
        d.path.strip_suffix(".columns"),
        d.left.as_deref(),
        d.right.as_deref(),
    ) else {
        return false;
    };
    let qualified = |p: &Project, e: &databee_model::Entity| {
        let ns = p.namespaces.iter().find(|n| n.id == e.namespace);
        format!("{}.{}", ns.map_or("?", |n| n.name.as_str()), e.name)
    };
    let Some(entity) = target
        .entities
        .iter()
        .find(|e| qualified(target, e) == table)
    else {
        return false;
    };
    let Some(old) = source.entities.iter().find(|e| e.id == entity.id) else {
        return false;
    };
    let added: Vec<&str> = entity
        .fields
        .iter()
        .filter(|f| !old.fields.iter().any(|o| o.id == f.id))
        .map(|f| f.name.as_str())
        .collect();
    let rest = |s: &str| -> Vec<String> {
        s.split(", ")
            .filter(|c| !added.contains(c))
            .map(str::to_owned)
            .collect()
    };
    !added.is_empty() && rest(left) == rest(right)
}

pub async fn apply_plan(req: ApplyRequest<'_>) -> Result<ApplyReport, CoreError> {
    let loaded = load_plan(req.project_dir, req.name)?;
    let hash = loaded.hash.clone();
    if !loaded.intact() {
        return Err(CoreError::Usage(format!(
            "plan `{}` was changed after it was generated; generate it again",
            req.name
        )));
    }
    if !is_approved(req.config_dir, &hash) {
        return Err(CoreError::Usage(format!(
            "plan `{}` is not approved (hash {}); review it with `databee plan show {}` and approve it with `databee plan approve {}`",
            req.name,
            &hash[..8],
            req.name,
            req.name
        )));
    }
    let plan = &loaded.file.plan;
    if !plan.is_applicable() {
        return Err(CoreError::Usage(format!(
            "plan `{}` has errors and cannot be applied",
            req.name
        )));
    }
    let progress = read_progress(req.project_dir, req.name);
    if let Some(p) = &progress
        && p.plan_hash != hash
    {
        return Err(CoreError::Usage(format!(
            "the progress file of plan `{}` belongs to another plan hash",
            req.name
        )));
    }
    let resumed_from = progress.as_ref().map_or(0, |p| p.completed_steps);
    let groups = plan.groups();
    if resumed_from > 0 && !groups.iter().any(|g| g.steps.end == resumed_from) {
        return Err(CoreError::Usage(format!(
            "the progress file of plan `{}` does not end at a group of steps",
            req.name
        )));
    }

    let resolved = connections::resolve(req.config_dir, req.connection, req.url)?;
    let exec = PgExecutor::connect(&resolved.url, resolved.password.as_deref())
        .await
        .map_err(|e| adapter_err(&resolved, e))?;
    let mut source = loaded.file.source_model()?;
    let mut target = loaded.file.target_model()?;
    normalize_for_database(&mut source);
    normalize_for_database(&mut target);

    let mut report = ApplyReport {
        name: req.name.to_owned(),
        plan_hash: hash.clone(),
        steps_total: plan.steps.len(),
        resumed_from,
        steps_applied: 0,
        completed: false,
        diagnostics: resolved.diagnostics.clone(),
    };

    if progress.is_none() {
        let actual = read_database(&exec, &source, &resolved).await?;
        let drift = differences(PRE_DRIFT_RULE, &source, &actual, "the database");
        if !drift.is_empty() {
            report.diagnostics.push(Diagnostic::error(
                PRE_DRIFT_RULE,
                format!(
                    "the database no longer matches the source model of plan `{}`; nothing was changed",
                    req.name
                ),
            ));
            report.diagnostics.extend(drift);
            return Ok(report);
        }
    }

    let mut groups_run = 0;
    let mut done = resumed_from;
    for group in &groups {
        if group.steps.end <= resumed_from {
            continue;
        }
        if req.stop_after_groups.is_some_and(|n| groups_run >= n) {
            return Ok(report);
        }
        let steps = &plan.steps[group.steps.clone()];
        let first_pending = group.steps.start == resumed_from && resumed_from > 0;
        if first_pending && retry_index_build(&exec, &target, &steps[0], &resolved).await? {
            // The index was built before the interruption was recorded.
            done = group.steps.end;
            write_progress(req.project_dir, req.name, &hash, done)?;
            report.steps_applied += steps.len();
            groups_run += 1;
            continue;
        }
        let sqls: Vec<&str> = steps.iter().map(|s| s.sql.as_str()).collect();
        exec.run(&sqls, group.transactional).await.map_err(|e| {
            let e = adapter_err(&resolved, e);
            CoreError::Usage(format!(
                "step {} of {} failed ({}): {e}\nThe plan stopped after step {done}; fix the cause and run `databee plan apply {}` again to continue",
                group.steps.start + 1,
                plan.steps.len(),
                first_line(&steps[0].sql),
                req.name
            ))
        })?;
        done = group.steps.end;
        write_progress(req.project_dir, req.name, &hash, done)?;
        report.steps_applied += steps.len();
        groups_run += 1;
    }

    let actual = read_database(&exec, &target, &resolved).await?;
    let after = differences_explained(DRIFT_RULE, &target, &actual, "the database", &|d| {
        only_added_columns(&source, &target, d)
    });
    report.completed = !after.iter().any(Diagnostic::is_error);
    report.diagnostics.extend(after);
    Ok(report)
}

fn write_progress(
    project_dir: &Path,
    name: &str,
    hash: &str,
    completed_steps: usize,
) -> Result<(), CoreError> {
    let (_, _, path) = plan_paths(project_dir, name);
    let progress = Progress {
        plan_hash: hash.to_owned(),
        completed_steps,
    };
    let mut text = serde_json::to_string_pretty(&progress).expect("progress serializes");
    text.push('\n');
    Ok(project::write_atomic(&path, &text)?)
}

/// Before the first step of a resumed run: an interrupted `CREATE INDEX CONCURRENTLY`
/// leaves an invalid index, which is dropped so the step can run again. Returns
/// `true` if the index is valid already, so the step has nothing left to do.
async fn retry_index_build(
    exec: &PgExecutor,
    target: &Project,
    step: &databee_postgres::Step,
    resolved: &connections::Resolved,
) -> Result<bool, CoreError> {
    let is_build = step.sql.starts_with("CREATE INDEX CONCURRENTLY")
        || step.sql.starts_with("CREATE UNIQUE INDEX CONCURRENTLY");
    let Some(id) = step.object.filter(|_| is_build) else {
        return Ok(false);
    };
    let found = target.entities.iter().find_map(|e| {
        let index = e.indexes.iter().find(|i| i.id == id)?;
        let ns = target.namespaces.iter().find(|n| n.id == e.namespace)?;
        Some((ns.name.clone(), index.name.clone()))
    });
    let Some((schema, name)) = found else {
        return Ok(false);
    };
    match exec
        .index_valid(&schema, &name)
        .await
        .map_err(|e| adapter_err(resolved, e))?
    {
        None => Ok(false),
        Some(true) => Ok(true),
        Some(false) => {
            let drop = format!(
                "DROP INDEX CONCURRENTLY IF EXISTS \"{}\".\"{}\"",
                schema.replace('"', "\"\""),
                name.replace('"', "\"\"")
            );
            exec.run(&[drop.as_str()], false)
                .await
                .map_err(|e| adapter_err(resolved, e))?;
            Ok(false)
        }
    }
}
