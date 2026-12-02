//! Plan files, hashes and approvals; needs no database.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::path::Path;

use databee_core::{
    AlterRequest, approve_plan, generate_alter, is_approved, load_plan, project, show_plan,
    snapshot,
};
use databee_model::*;

/// A project with the fixture model, snapshot `v1`, and a renamed `order` table saved on top.
fn prepared(dir: &Path) -> Project {
    let (model, _) = fixture::project();
    project::save(dir, &model).unwrap();
    snapshot(dir, Some("v1")).unwrap();
    let mut changed = model;
    changed
        .entities
        .iter_mut()
        .find(|e| e.name == "order")
        .unwrap()
        .name = "purchase".into();
    project::save(dir, &changed).unwrap();
    changed
}

fn request<'a>(dir: &'a Path, name: &'a str) -> AlterRequest<'a> {
    AlterRequest {
        project_dir: dir,
        from: None,
        to: None,
        renames: &[],
        name: Some(name),
    }
}

#[test]
fn generate_writes_plan_and_script_with_a_stable_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    prepared(&dir);

    let report = generate_alter(request(&dir, "rename")).unwrap();
    assert_eq!(report.from, "snapshot:v1");
    assert_eq!(report.to, "current");
    assert_eq!(report.steps, 1);
    assert!(report.applicable);
    // The migration lint findings come with the report.
    assert_eq!(
        report
            .diagnostics
            .iter()
            .map(|d| d.rule_id.as_str())
            .collect::<Vec<_>>(),
        ["PGM001"]
    );
    let sql = std::fs::read_to_string(dir.join("plans/rename.sql")).unwrap();
    assert!(sql.contains("RENAME TO \"purchase\""), "{sql}");
    assert!(sql.starts_with(&format!("-- plan hash {}", report.plan_hash)));

    let loaded = load_plan(&dir, "rename").unwrap();
    assert!(loaded.intact());
    assert_eq!(loaded.hash, report.plan_hash);
    assert_eq!(loaded.hash.len(), 64);
    assert_eq!(loaded.file.plan.from_hash.len(), 64);
    // The plan carries both models.
    assert_eq!(
        loaded.file.source_model().unwrap().entities[1].name,
        "order"
    );
    assert_eq!(
        loaded.file.target_model().unwrap().entities[1].name,
        "purchase"
    );

    // The same inputs give the same hash; the name is part of the content.
    let again = generate_alter(request(&dir, "rename")).unwrap();
    assert_eq!(again.plan_hash, report.plan_hash);
    let other = generate_alter(request(&dir, "other")).unwrap();
    assert_ne!(other.plan_hash, report.plan_hash);
}

#[test]
fn needs_a_snapshot_and_valid_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let (model, _) = fixture::project();
    project::save(&dir, &model).unwrap();
    let err = generate_alter(request(&dir, "x")).unwrap_err().to_string();
    assert!(err.contains("databee snapshot"), "{err}");

    snapshot(&dir, Some("v1")).unwrap();
    let bad = AlterRequest {
        renames: &["no-equals".to_owned()],
        ..request(&dir, "x")
    };
    assert!(
        generate_alter(bad)
            .unwrap_err()
            .to_string()
            .contains("old=new")
    );
    let missing = AlterRequest {
        from: Some("nope"),
        ..request(&dir, "x")
    };
    assert!(generate_alter(missing).is_err());
    // From and to may both be snapshots.
    snapshot(&dir, Some("v2")).unwrap();
    let both = AlterRequest {
        from: Some("v1"),
        to: Some("v2"),
        ..request(&dir, "x")
    };
    let r = generate_alter(both).unwrap();
    assert_eq!((r.steps, r.to.as_str()), (0, "snapshot:v2"));
}

#[test]
fn approval_is_bound_to_the_plan_hash_and_stored_outside_the_project() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    prepared(&dir);
    let report = generate_alter(request(&dir, "rename")).unwrap();
    assert!(!is_approved(&config, &report.plan_hash));
    assert!(!show_plan(&dir, &config, "rename").unwrap().approved);

    // Declined: nothing is written.
    let declined = approve_plan(&dir, &config, "rename", &mut |_| false);
    assert!(declined.is_err());
    assert!(!config.join("approvals").exists());

    let mut seen = None;
    let approval = approve_plan(&dir, &config, "rename", &mut |show| {
        seen = Some((show.plan_hash.clone(), show.steps.len()));
        true
    })
    .unwrap();
    assert_eq!(seen, Some((report.plan_hash.clone(), 1)));
    assert_eq!(
        approval.approval_file,
        config.join(format!("approvals/{}.toml", report.plan_hash))
    );
    let text = std::fs::read_to_string(&approval.approval_file).unwrap();
    assert!(text.contains("plan = \"rename\""), "{text}");
    assert!(text.contains("approved_at = \""), "{text}");
    assert!(text.contains("project = "), "{text}");
    assert!(is_approved(&config, &report.plan_hash));
    assert!(show_plan(&dir, &config, "rename").unwrap().approved);
    // Nothing of the approval lives in the project.
    assert!(!dir.join("approvals").exists());
    assert!(
        !std::fs::read_to_string(dir.join("plans/rename.json"))
            .unwrap()
            .contains("approved")
    );
}

#[test]
fn a_changed_plan_has_another_hash_and_cannot_be_approved() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    prepared(&dir);
    let report = generate_alter(request(&dir, "rename")).unwrap();
    approve_plan(&dir, &config, "rename", &mut |_| true).unwrap();

    // Someone edits the SQL of the plan.
    let path = dir.join("plans/rename.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let tampered = text.replace("RENAME TO \\\"purchase\\\"", "RENAME TO \\\"purchase2\\\"");
    assert_ne!(tampered, text);
    std::fs::write(&path, tampered).unwrap();

    let loaded = load_plan(&dir, "rename").unwrap();
    assert!(!loaded.intact());
    assert_ne!(loaded.hash, report.plan_hash);
    assert!(!is_approved(&config, &loaded.hash));
    let show = show_plan(&dir, &config, "rename").unwrap();
    assert!(!show.approved && !show.intact);
    let err = approve_plan(&dir, &config, "rename", &mut |_| true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("changed after it was generated"), "{err}");
}

#[test]
fn a_plan_with_errors_cannot_be_approved() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    let (mut model, mut ids) = fixture::project();
    project::save(&dir, &model).unwrap();
    snapshot(&dir, Some("v1")).unwrap();
    let col = fixture::field(&mut ids, "region", LogicalType::Text { max_len: None });
    model
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap()
        .fields
        .push(col);
    project::save(&dir, &model).unwrap();

    let report = generate_alter(request(&dir, "backfill")).unwrap();
    assert!(!report.applicable);
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-ALT-001"));
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "PGM003"));
    assert!(report.backfills == 1);
    let err = approve_plan(&dir, &config, "backfill", &mut |_| true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("has errors"), "{err}");
    assert!(!config.exists());
}
