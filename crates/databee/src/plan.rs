//! `generate alter` and `plan show|approve|apply`.

use std::io::IsTerminal;

use anyhow::{Result, anyhow};
use databee_core::{PlanShow, Step};
use databee_model::counted;
use runemark::{Answer, Challenge, Console, KeyValues, Tone, Verdict};

use crate::ui;

fn flags(console: Console, step: &Step) -> String {
    let mut flags = Vec::new();
    if !step.transactional {
        flags.push(console.paint(Tone::Warning, "outside a transaction"));
    }
    let lock = format!("lock: {}", step.lock.as_str());
    let lock_tone = if step.lock.as_str() == "ACCESS EXCLUSIVE" {
        Tone::Warning
    } else {
        Tone::Muted
    };
    flags.push(console.paint(lock_tone, lock));
    if step.destructive {
        flags.push(console.paint(Tone::Error, "DESTRUCTIVE"));
    }
    if step.rewrite {
        flags.push(console.paint(Tone::Warning, "rewrites the table"));
    }
    if step.backfill_required {
        flags.push(console.paint(Tone::Warning, "needs a backfill"));
    }
    flags.join("; ")
}

/// Steps, risks and hash of a plan, for `plan show` and before an approval.
pub fn render_show(console: Console, show: &PlanShow) -> String {
    let (status_tone, status) = if !show.intact {
        (
            Tone::Error,
            "CHANGED after it was generated; it cannot be approved or applied",
        )
    } else if show.approved {
        (Tone::Success, "approved")
    } else {
        (Tone::Warning, "not approved")
    };
    let mut out = format!(
        "{}\n",
        console.paint(Tone::Title, format!("Plan `{}`", show.name))
    );
    out.push_str(
        &KeyValues::new()
            .add("hash", &show.plan_hash)
            .add("from", &show.from)
            .add("to", &show.to)
            .add_toned("status", status_tone, status)
            .add("steps", show.steps.len().to_string())
            .render(console),
    );
    for (i, step) in show.steps.iter().enumerate() {
        out.push_str(&format!(
            "\n{} {}\n",
            console.paint(Tone::Muted, format!("{:>3}.", i + 1)),
            step.sql.replace('\n', "\n     ")
        ));
        out.push_str(&format!("     [{}]\n", flags(console, step)));
        if let Some(note) = &step.note {
            out.push_str(&format!(
                "     {} {note}\n",
                console.paint(Tone::Muted, "note:")
            ));
        }
    }
    out.push('\n');
    out.push_str(&risk_line(console, show));
    out
}

fn risk_line(console: Console, show: &PlanShow) -> String {
    let destructive = show.steps.iter().filter(|s| s.destructive).count();
    let rewrites = show.steps.iter().filter(|s| s.rewrite).count();
    let (verdict, message) = if !show.intact {
        (
            Verdict::Failed,
            "The plan was changed after it was generated".to_owned(),
        )
    } else if destructive + rewrites > 0 {
        (
            Verdict::Warning,
            format!(
                "Risks: {} destructive, {} that {} a table",
                counted(destructive, "step", "steps"),
                counted(rewrites, "step", "steps"),
                if rewrites == 1 { "rewrites" } else { "rewrite" }
            ),
        )
    } else {
        (
            Verdict::Passed,
            "No destructive or table-rewriting steps".to_owned(),
        )
    };
    verdict.render(console, &message)
}

/// Asks a human on the terminal. Errors without one: an agent or a script
/// must never be able to approve a plan.
pub fn confirm_on_terminal(show: &PlanShow) -> Result<bool> {
    ensure_terminal()?;
    let console = ui::err();
    eprintln!("{}\n", render_show(console, show));
    let expected = &show.plan_hash[..8];
    let destructive = show.steps.iter().any(|s| s.destructive);
    let (verdict, header) = if destructive {
        (
            Verdict::Failed,
            format!("Approve plan `{}` (DESTRUCTIVE)", show.name),
        )
    } else {
        (Verdict::Warning, format!("Approve plan `{}`", show.name))
    };
    let answer = Challenge::new(
        format!("Type the first 8 characters of the hash ({expected}) to approve this plan:"),
        expected,
    )
    .with_header(verdict, header)
    .run(console)?;
    match answer {
        Answer::Confirmed => Ok(true),
        Answer::Declined => Ok(false),
        Answer::Unavailable => Err(refusal()),
    }
}

fn refusal() -> anyhow::Error {
    anyhow!("approving a plan needs an interactive terminal; run `databee plan approve` yourself")
}

/// Fails unless input and output are a terminal.
pub fn ensure_terminal() -> Result<()> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err(refusal());
    }
    Ok(())
}
