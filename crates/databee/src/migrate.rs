//! `migrate plan|preview|approve|execute|resume|verify`: text for the reports and the
//! approval on the terminal.

use std::io::IsTerminal;

use anyhow::{Result, anyhow};
use databee_core::{MigrateRunReport, PreviewReport, VerifyReport};
use databee_migrate::StepKind;
use databee_model::counted;
use runemark::{Answer, Cell, Challenge, Console, KeyValues, Table, Tone, Verdict};

use crate::ui;

/// Steps, risks and hash of a plan, for `migrate preview` and before an approval.
pub fn render_preview(console: Console, p: &PreviewReport) -> String {
    let (status_tone, status) = if !p.intact {
        (
            Tone::Error,
            "CHANGED after it was generated; it cannot be approved or run",
        )
    } else if p.approved {
        (Tone::Success, "approved")
    } else {
        (Tone::Warning, "not approved")
    };
    let title = format!(
        "Migration `{}` from {} into PostgreSQL",
        p.name, p.source_dialect
    );
    let mut out = format!("{}\n", console.paint(Tone::Title, title));
    let mut header = KeyValues::new()
        .add("hash", &p.plan_hash)
        .add_toned("status", status_tone, status)
        .add("batch", format!("{} rows", p.batch_size));
    if let Some(total) = p.total_rows {
        header = header.add("rows", format!("{total} in the source"));
    }
    out.push_str(&header.render(console));
    for (i, step) in p.steps.iter().enumerate() {
        let rows = step
            .rows
            .map(|r| format!(" {}", console.paint(Tone::Muted, format!("[{r} rows]"))))
            .unwrap_or_default();
        let mode = match (&step.mode, step.kind) {
            (Some(databee_migrate::TableMode::Offset), StepKind::Data) => format!(
                " {}",
                console.paint(Tone::Warning, "(by position, no usable key)")
            ),
            _ => String::new(),
        };
        out.push_str(&format!(
            "\n{} {}{rows}{mode}\n",
            console.paint(Tone::Muted, format!("{:>3}.", i + 1)),
            step.title
        ));
        if matches!(step.kind, StepKind::Post | StepKind::Schema) {
            for sql in step
                .sql
                .iter()
                .take(if step.kind == StepKind::Schema { 3 } else { 1 })
            {
                let first = sql.lines().next().unwrap_or(sql);
                out.push_str(&format!("       {first}\n"));
            }
            if step.kind == StepKind::Schema && step.sql.len() > 3 {
                out.push_str(&format!(
                    "       {}\n",
                    console.paint(
                        Tone::Muted,
                        format!("… {} more statements", step.sql.len() - 3)
                    )
                ));
            }
        }
    }
    if !p.open_decisions.is_empty() {
        out.push_str(&format!(
            "\n{}\n",
            console.paint(Tone::Warning, "Open decisions:")
        ));
        for d in &p.open_decisions {
            out.push_str(&format!("  - {d}\n"));
        }
    }
    out.push_str(&format!("\n{}\n", console.paint(Tone::Title, "Risks:")));
    for r in &p.risks {
        out.push_str(&format!("  - {r}\n"));
    }
    out.trim_end().to_owned()
}

pub fn render_run(console: Console, r: &MigrateRunReport) -> String {
    let done = r.tables.iter().filter(|t| t.complete).count();
    if r.status == "complete" {
        let message = format!(
            "Migration `{}` is complete: {} copied ({} written by this run), {} done.",
            r.name,
            counted(done, "table", "tables"),
            counted(r.rows_written as usize, "row", "rows"),
            counted(r.post_steps_done, "closing step", "closing steps"),
        );
        format!(
            "{}\n{}",
            Verdict::Passed.render(console, &message),
            console.paint(
                Tone::Muted,
                format!("Check it with `databee migrate verify {}`.", r.name)
            )
        )
    } else {
        let message = format!(
            "Migration `{}` stopped: {} of {} complete, {} written by this run.",
            r.name,
            done,
            counted(r.tables.len(), "table", "tables"),
            counted(r.rows_written as usize, "row", "rows"),
        );
        format!(
            "{}\n{}",
            Verdict::Warning.render(console, &message),
            console.paint(
                Tone::Muted,
                format!("Continue with `databee migrate resume {}`.", r.name)
            )
        )
    }
}

pub fn render_verify(console: Console, v: &VerifyReport) -> String {
    let (verdict, state) = if v.ok {
        (Verdict::Passed, "source and target match")
    } else {
        (Verdict::Failed, "DIFFERENCES FOUND")
    };
    let mark = |ok: bool| {
        if ok {
            Cell::new("ok").with_tone(Tone::Success)
        } else {
            Cell::new("FAIL").with_tone(Tone::Error)
        }
    };
    let mut table = Table::new();
    for t in &v.tables {
        let note = if t.unchecked_columns.is_empty() {
            String::new()
        } else {
            format!(" (not in the checksum: {})", t.unchecked_columns.join(", "))
        };
        table = table.add_row([
            mark(t.ok),
            Cell::new(&t.table),
            Cell::new(format!("{} rows{note}", t.target_rows)),
        ]);
    }
    table = table.add_row([
        mark(v.foreign_keys_valid == v.foreign_keys_expected),
        Cell::new("foreign keys"),
        Cell::new(format!(
            "{} of {} validated",
            v.foreign_keys_valid, v.foreign_keys_expected
        )),
    ]);
    for s in &v.sequences {
        table = table.add_row([
            mark(s.ok),
            Cell::new(format!("{}.{}", s.table, s.column)),
            Cell::new(format!(
                "sequence at {} (maximum {})",
                s.last_value.map_or("-".to_owned(), |v| v.to_string()),
                s.max.map_or("-".to_owned(), |v| v.to_string()),
            )),
        ]);
    }
    format!(
        "{}\n{}",
        verdict.render(console, &format!("Migration `{}`: {state}", v.name)),
        table.render(console)
    )
    .trim_end()
    .to_owned()
}

fn refusal() -> anyhow::Error {
    anyhow!(
        "approving a migration needs an interactive terminal; run `databee migrate approve` yourself"
    )
}

/// Fails unless input and output are a terminal: an agent or a script must never approve.
pub fn ensure_terminal() -> Result<()> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err(refusal());
    }
    Ok(())
}

/// Asks a human on the terminal.
pub fn confirm_on_terminal(p: &PreviewReport) -> Result<bool> {
    ensure_terminal()?;
    let console = ui::err();
    eprintln!("{}\n", render_preview(console, p));
    let expected = &p.plan_hash[..8];
    let answer = Challenge::new(
        format!("Type the first 8 characters of the hash ({expected}) to approve this migration:"),
        expected,
    )
    .with_header(Verdict::Warning, format!("Approve migration `{}`", p.name))
    .run(console)?;
    match answer {
        Answer::Confirmed => Ok(true),
        Answer::Declined => Ok(false),
        Answer::Unavailable => Err(refusal()),
    }
}
