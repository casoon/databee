//! Migration safety rules of `lint_plan`.

use databee_lint::{PLAN_RULES, lint_plan};
use databee_model::*;
use databee_postgres::{AlterPlan, LockLevel, Step};

fn step(sql: &str, lock: LockLevel) -> Step {
    Step {
        sql: sql.into(),
        object: None,
        transactional: true,
        lock,
        destructive: false,
        rewrite: false,
        backfill_required: false,
        note: None,
    }
}

fn plan(steps: Vec<Step>) -> AlterPlan {
    AlterPlan {
        from_hash: String::new(),
        to_hash: String::new(),
        steps,
        diagnostics: vec![],
    }
}

fn found(diags: &[Diagnostic]) -> Vec<(&str, Severity)> {
    diags
        .iter()
        .map(|d| (d.rule_id.as_str(), d.severity))
        .collect()
}

#[test]
fn each_rule_has_its_severity() {
    let mut narrowing = step(
        "ALTER TABLE t ALTER COLUMN c TYPE integer",
        LockLevel::AccessExclusive,
    );
    narrowing.rewrite = true;
    narrowing.destructive = true;
    let mut backfill = step("ALTER TABLE t ADD COLUMN c text NOT NULL", LockLevel::None);
    backfill.backfill_required = true;
    let plain_index = step(
        "CREATE INDEX CONCURRENTLY i ON t (c)",
        LockLevel::ShareUpdateExclusive,
    );

    let diags = lint_plan(
        &plan(vec![plain_index, narrowing, backfill]),
        &LintConfig::default(),
    );
    assert_eq!(
        found(&diags),
        [
            ("PGM001", Severity::Info),
            ("PGM002", Severity::Warning),
            ("PGM004", Severity::Warning),
            ("PGM003", Severity::Error),
        ]
    );
    assert!(
        diags[0].message.starts_with("step 2:"),
        "{}",
        diags[0].message
    );
    assert!(
        diags[3].message.starts_with("step 3:"),
        "{}",
        diags[3].message
    );
    assert_eq!(
        PLAN_RULES.iter().map(|r| r.0).collect::<Vec<_>>(),
        ["PGM001", "PGM002", "PGM003", "PGM004"]
    );
}

#[test]
fn config_changes_severity_and_suppresses_per_object() {
    let mut a = step("DROP TABLE a", LockLevel::AccessExclusive);
    a.destructive = true;
    a.object = Some(SeqIdGen::new().next_id());
    let target = a.object.unwrap();
    let mut b = step("DROP TABLE b", LockLevel::AccessExclusive);
    b.destructive = true;
    let p = plan(vec![a, b]);

    let mut config = LintConfig::default();
    config.severity.insert("PGM001".into(), RuleSeverity::Off);
    config.severity.insert("PGM004".into(), RuleSeverity::Error);
    let diags = lint_plan(&p, &config);
    assert_eq!(
        found(&diags),
        [("PGM004", Severity::Error), ("PGM004", Severity::Error)]
    );

    config.suppress.push(Suppression {
        rule: "PGM004".into(),
        target,
        reason: Some("table is empty".into()),
    });
    let diags = lint_plan(&p, &config);
    assert_eq!(found(&diags), [("PGM004", Severity::Error)]);
    assert!(diags[0].message.starts_with("step 2:"));
}
