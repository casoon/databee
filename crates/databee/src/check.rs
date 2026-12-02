//! `validate` and `lint` commands.

use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, ValueEnum};
use databee_core::{Skipped, lint, lint_rules, sarif, validate, validate_rules};
use databee_model::{Diagnostic, Severity, counted};
use runemark::{
    Badge, DetailLevel, Finding, FindingGroup, Location, NextStep, Report, Tone, Verdict,
};
use serde_json::{Value, json};

use crate::ui;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Format {
    #[default]
    Text,
    Json,
    Sarif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum FailOn {
    Error,
    Warning,
    Info,
}

impl From<FailOn> for Severity {
    fn from(value: FailOn) -> Severity {
        match value {
            FailOn::Error => Severity::Error,
            FailOn::Warning => Severity::Warning,
            FailOn::Info => Severity::Info,
        }
    }
}

#[derive(Args)]
pub struct ValidateArgs {
    /// Apply all machine-applicable fixes, then validate again.
    #[arg(long)]
    fix: bool,
    /// Output format; `--json` is equivalent to `--format json`.
    #[arg(long, value_enum, default_value_t)]
    format: Format,
}

#[derive(Args)]
pub struct LintArgs {
    /// Apply all machine-applicable fixes, then lint again.
    #[arg(long)]
    fix: bool,
    /// Output format; `--json` is equivalent to `--format json`.
    #[arg(long, value_enum, default_value_t)]
    format: Format,
    /// Exit with 1 for findings of at least this severity (default: `lint.fail_on`).
    #[arg(long, value_enum)]
    fail_on: Option<FailOn>,
}

fn counts(diagnostics: &[Diagnostic]) -> String {
    let count = |s: Severity| diagnostics.iter().filter(|d| d.severity == s).count();
    format!(
        "{}, {}, {} info",
        counted(count(Severity::Error), "error", "errors"),
        counted(count(Severity::Warning), "warning", "warnings"),
        count(Severity::Info)
    )
}

/// Everything a check command produced, independent of its output format.
struct Findings<'a> {
    /// `validate` or `lint`, for the suggested command.
    command: &'static str,
    /// The `--project` directory, for the suggested command.
    dir: &'a Path,
    /// `--fix` was already part of this run.
    fix_run: bool,
    project: &'a str,
    fail_on: Severity,
    applied: &'a [Diagnostic],
    skipped: &'a [Skipped],
    diagnostics: &'a [Diagnostic],
    rules: &'static [(&'static str, &'static str)],
}

fn finding(d: &Diagnostic, tone: Tone, note: Option<&str>, badge: Option<Badge>) -> Finding {
    let mut message = match &d.json_path {
        Some(path) => format!("{} ({path})", d.message),
        None => d.message.clone(),
    };
    if let Some(note) = note {
        message.push_str(&format!(" -- {note}"));
    }
    let mut finding = Finding::new(tone, message).with_rule_id(&d.rule_id);
    if let Some(file) = &d.file {
        finding = finding.with_location(Location::file(file));
    }
    if let Some(badge) = badge {
        finding = finding.with_badge(badge);
    }
    finding
}

fn report(f: &Findings<'_>) -> Report {
    let has = |s: Severity| f.diagnostics.iter().any(|d| d.severity == s);
    let (verdict, title) = if f.diagnostics.is_empty() {
        (
            Verdict::Passed,
            format!("Project `{}`: no findings", f.project),
        )
    } else {
        let verdict = if failed(f) {
            Verdict::Failed
        } else if has(Severity::Error) || has(Severity::Warning) {
            Verdict::Warning
        } else {
            Verdict::Info
        };
        (
            verdict,
            format!("Project `{}`: {}", f.project, counts(f.diagnostics)),
        )
    };
    // Every finding is shown, so there is no truncation hint to word.
    let mut report = Report::new(title, verdict)
        .with_detail_level(DetailLevel::Detailed)
        .with_details_hint(None);
    if !f.applied.is_empty() {
        let mut group = FindingGroup::new("Applied fixes");
        for d in f.applied {
            let badge = Badge::new("fixed", Tone::Success);
            group = group.add_finding(finding(d, Tone::Success, None, Some(badge)));
        }
        report = report.add_group(group);
    }
    if !f.skipped.is_empty() {
        let mut group = FindingGroup::new("Not applied");
        for s in f.skipped {
            let note = format!("not applied: {}", s.reason);
            group = group.add_finding(finding(&s.diagnostic, Tone::Warning, Some(&note), None));
        }
        report = report.add_group(group);
    }
    for (severity, title) in [
        (Severity::Error, "Errors"),
        (Severity::Warning, "Warnings"),
        (Severity::Info, "Info"),
    ] {
        let mut group = FindingGroup::new(title);
        for d in f.diagnostics.iter().filter(|d| d.severity == severity) {
            let badge = d
                .fix
                .is_some()
                .then(|| Badge::new("fix available", Tone::Success));
            group = group.add_finding(finding(d, ui::tone(severity), None, badge));
        }
        report = report.add_group(group);
    }
    let fixable = f.diagnostics.iter().filter(|d| d.fix.is_some()).count();
    if fixable > 0 && !f.fix_run {
        let project = if f.dir == Path::new(".") {
            String::new()
        } else {
            format!(" --project {}", f.dir.display())
        };
        report = report.add_next_step(
            NextStep::new(format!(
                "{} can be fixed automatically",
                counted(fixable, "finding", "findings")
            ))
            .with_command(format!("databee{project} {} --fix", f.command)),
        );
    }
    report
}

fn print_text(f: &Findings<'_>) {
    println!("{}", report(f).render(ui::out()).trim_end());
}

fn failed(f: &Findings<'_>) -> bool {
    f.diagnostics.iter().any(|d| d.severity.at_least(f.fail_on))
}

fn print(format: Format, f: &Findings<'_>) -> ExitCode {
    let body: Value = match format {
        Format::Text => {
            print_text(f);
            return exit(f);
        }
        Format::Json => json!({
            "ok": !failed(f),
            "project": f.project,
            "fail_on": f.fail_on,
            "applied": f.applied,
            "skipped": f.skipped,
            "diagnostics": f.diagnostics,
        }),
        Format::Sarif => sarif::render(f.rules, f.diagnostics),
    };
    println!("{}", serde_json::to_string_pretty(&body).expect("json"));
    exit(f)
}

fn exit(f: &Findings<'_>) -> ExitCode {
    if failed(f) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn effective(json_flag: bool, format: Format) -> Format {
    if json_flag { Format::Json } else { format }
}

pub fn run_validate(project: &Path, json_flag: bool, args: &ValidateArgs) -> Result<ExitCode> {
    let report = validate(project, args.fix)?;
    Ok(print(
        effective(json_flag, args.format),
        &Findings {
            command: "validate",
            dir: project,
            fix_run: args.fix,
            project: &report.project,
            fail_on: report.fail_on,
            applied: &report.applied,
            skipped: &report.skipped,
            diagnostics: &report.diagnostics,
            rules: validate_rules(),
        },
    ))
}

pub fn run_lint(project: &Path, json_flag: bool, args: &LintArgs) -> Result<ExitCode> {
    let report = lint(project, args.fix, args.fail_on.map(Severity::from))?;
    Ok(print(
        effective(json_flag, args.format),
        &Findings {
            command: "lint",
            dir: project,
            fix_run: args.fix,
            project: &report.project,
            fail_on: report.fail_on,
            applied: &report.applied,
            skipped: &report.skipped,
            diagnostics: &report.diagnostics,
            rules: lint_rules(),
        },
    ))
}
