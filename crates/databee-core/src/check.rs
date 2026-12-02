//! `validate` and `lint` operations, including `--fix`.

use std::path::Path;

use databee_model::{Diagnostic, Files, Fix, MANIFEST_PATH, Severity, SystemIdGen, apply_fixes};
use serde::Serialize;

use crate::CoreError;
use crate::project;

fn require_project(path: &Path) -> Result<(), CoreError> {
    if path.join(MANIFEST_PATH).exists() {
        Ok(())
    } else {
        Err(CoreError::Usage(format!(
            "no databee project at {}; run `databee init` first",
            path.display()
        )))
    }
}

/// A fix that was found but could not be applied.
#[derive(Clone, Debug, Serialize)]
pub struct Skipped {
    pub diagnostic: Diagnostic,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ValidateReport {
    pub project: String,
    /// Severity from which findings make the command fail.
    pub fail_on: Severity,
    /// Findings whose fix was applied.
    pub applied: Vec<Diagnostic>,
    /// Findings whose fix was found but not applied.
    pub skipped: Vec<Skipped>,
    /// Findings that remain after fixing.
    pub diagnostics: Vec<Diagnostic>,
}

/// Outcome of applying the fixes attached to `diagnostics`.
pub(crate) struct Fixed {
    pub applied: Vec<Diagnostic>,
    pub skipped: Vec<Skipped>,
}

/// Applies the fixes of `diagnostics` to the project files on disk.
pub(crate) fn apply_diagnostic_fixes(
    root: &Path,
    files: &Files,
    diagnostics: &[Diagnostic],
) -> Result<Fixed, CoreError> {
    let with_fix: Vec<(&Diagnostic, &Fix)> = diagnostics
        .iter()
        .filter_map(|d| Some((d, d.fix.as_ref()?)))
        .collect();
    let fixes: Vec<&Fix> = with_fix.iter().map(|(_, f)| *f).collect();
    let outcome = apply_fixes(files, &fixes);
    crate::changeset::write_fixed(root, files, &outcome.files)?;
    Ok(Fixed {
        applied: outcome
            .applied
            .iter()
            .map(|&i| with_fix[i].0.clone())
            .collect(),
        skipped: outcome
            .rejected
            .into_iter()
            .map(|(i, reason)| Skipped {
                diagnostic: with_fix[i].0.clone(),
                reason,
            })
            .collect(),
    })
}

/// Loads the project and reports file and model findings. With `fix`, applies
/// all machine-applicable fixes, reloads and validates again.
pub fn validate(path: &Path, fix: bool) -> Result<ValidateReport, CoreError> {
    require_project(path)?;
    let (files, loaded) = project::open_with_files(path)?;
    let mut report = ValidateReport {
        project: loaded.project.name.clone(),
        fail_on: loaded.project.lint.fail_on(),
        applied: Vec::new(),
        skipped: Vec::new(),
        diagnostics: loaded.diagnostics,
    };
    if fix {
        let fixed = apply_diagnostic_fixes(path, &files, &report.diagnostics)?;
        if !fixed.applied.is_empty() {
            report.diagnostics = project::open(path)?.diagnostics;
        }
        report.applied = fixed.applied;
        report.skipped = fixed.skipped;
    }
    Ok(report)
}

#[derive(Clone, Debug, Serialize)]
pub struct LintReport {
    pub project: String,
    pub fail_on: Severity,
    pub applied: Vec<Diagnostic>,
    pub skipped: Vec<Skipped>,
    pub diagnostics: Vec<Diagnostic>,
}

pub(crate) fn lint_loaded(project: &databee_model::Project) -> Vec<Diagnostic> {
    databee_lint::lint_with(project, &project.lint, &mut SystemIdGen)
}

/// Lints the project with the configuration from `project.toml`. `fail_on`
/// overrides the configured threshold. With `fix`, applies all fixes and lints again.
pub fn lint(path: &Path, fix: bool, fail_on: Option<Severity>) -> Result<LintReport, CoreError> {
    require_project(path)?;
    let (files, loaded) = project::open_with_files(path)?;
    let mut report = LintReport {
        project: loaded.project.name.clone(),
        fail_on: fail_on.unwrap_or_else(|| loaded.project.lint.fail_on()),
        applied: Vec::new(),
        skipped: Vec::new(),
        diagnostics: lint_loaded(&loaded.project),
    };
    if fix {
        let fixed = apply_diagnostic_fixes(path, &files, &report.diagnostics)?;
        if !fixed.applied.is_empty() {
            report.diagnostics = lint_loaded(&project::open(path)?.project);
        }
        report.applied = fixed.applied;
        report.skipped = fixed.skipped;
    }
    Ok(report)
}

/// Rules reported by `validate`, for output formats that list them.
pub fn validate_rules() -> &'static [(&'static str, &'static str)] {
    databee_validate::RULES
}

/// Rules reported by `lint`, for output formats that list them.
pub fn lint_rules() -> &'static [(&'static str, &'static str)] {
    databee_lint::RULES
}

#[derive(Clone, Debug, Serialize)]
pub struct FixReport {
    pub applied: bool,
    pub revision: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// Applies the fix of one finding (identified by rule, target and JSON path) if the project
/// is still at `base_revision`; a stale revision is rejected with `DB-CHG-001` like a changeset.
pub fn apply_fix(
    path: &Path,
    base_revision: &str,
    rule_id: &str,
    target: Option<databee_model::Id>,
    json_path: Option<&str>,
) -> Result<FixReport, CoreError> {
    require_project(path)?;
    let current = crate::changeset::revision(path)?.revision;
    let mut report = FixReport {
        applied: false,
        revision: current.clone(),
        diagnostics: Vec::new(),
    };
    if base_revision != current {
        report.diagnostics.push(Diagnostic::error(
            databee_changeset::STALE_REVISION,
            format!(
                "the fix is based on revision {base_revision}, but the project is at {current}; read the model again"
            ),
        ));
        return Ok(report);
    }
    let (files, loaded) = project::open_with_files(path)?;
    let mut all = loaded.diagnostics;
    all.extend(lint_loaded(&loaded.project));
    let Some(found) = all.into_iter().find(|d| {
        d.fix.is_some()
            && d.rule_id == rule_id
            && d.target == target
            && d.json_path.as_deref() == json_path
    }) else {
        return Err(CoreError::Usage(format!(
            "no finding {rule_id} with a fix at the given object"
        )));
    };
    let fixed = apply_diagnostic_fixes(path, &files, std::slice::from_ref(&found))?;
    report.applied = !fixed.applied.is_empty();
    report.diagnostics = fixed
        .skipped
        .into_iter()
        .map(|s| {
            Diagnostic::error(
                "DB-FIX-001",
                format!("the fix for {rule_id} was not applied: {}", s.reason),
            )
        })
        .collect();
    report.revision = crate::changeset::revision(path)?.revision;
    Ok(report)
}
