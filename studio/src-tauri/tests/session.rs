//! The commands against a temporary project. They go through `Session`, which the Tauri
//! command wrappers call one to one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use databee_core::{Changeset, init};
use databee_studio_lib::session::Session;
use databee_studio_lib::watch::Change;
use databee_viz::Position;
use serde_json::{Value, json};

fn int(bits: u32) -> Value {
    json!({"kind": "int", "bits": bits})
}

fn cs(base: &str, ops: Value) -> Changeset {
    serde_json::from_value(json!({"base_revision": base, "ops": ops})).unwrap()
}

fn base_ops() -> Value {
    json!([
        {"op": "add_namespace", "name": "public", "ref": "ns"},
        {"op": "add_entity", "namespace": "@ns", "name": "customer", "ref": "c",
         "fields": [{"name": "id", "type": int(64)}, {"name": "note", "type": {"kind": "text"}, "nullable": true}],
         "primary_key": ["id"]},
        {"op": "add_entity", "namespace": "@ns", "name": "order", "ref": "o",
         "fields": [{"name": "id", "type": int(64)}, {"name": "customer_id", "type": int(64)}],
         "primary_key": ["id"]},
        {"op": "add_foreign_key", "entity": "@o", "fields": ["customer_id"], "target_entity": "@c"}
    ])
}

/// An open project with the base schema applied; changes from outside are sent to `rx`.
fn open() -> (tempfile::TempDir, PathBuf, Session, mpsc::Receiver<Change>) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    init(&dir, Some("shop")).unwrap();
    let (tx, rx) = mpsc::channel();
    let session = Session::default();
    let info = session
        .open(&dir, move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
    let report = session
        .apply_changeset(cs(&info.revision, base_ops()))
        .unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    (tmp, dir, session, rx)
}

#[test]
fn commands_fail_without_an_open_project() {
    let session = Session::default();
    assert_eq!(session.schema_get().unwrap_err(), "no project is open");
    assert!(
        session
            .open(&PathBuf::from("/nonexistent/x"), |_| {})
            .is_err()
    );
}

#[test]
fn read_commands_describe_the_project() {
    let (_tmp, _dir, session, _rx) = open();
    let schema = session.schema_get().unwrap();
    assert_eq!(schema.project, "shop");
    assert_eq!(schema.revision, session.revision().unwrap());
    let names: Vec<_> = schema
        .entities
        .iter()
        .map(|e| e.qualified_name.as_str())
        .collect();
    assert_eq!(names, ["public.customer", "public.order"]);
    // Types and cardinalities come from the renderer, not from the UI.
    let customer = &schema.entities[0];
    assert_eq!(customer.fields[0].type_text, "bigint");
    let fk = &schema.entities[1].foreign_keys[0];
    assert_eq!((fk.child_cardinality, fk.parent_cardinality), ("0..n", "1"));
    assert!(
        session
            .validate()
            .unwrap()
            .diagnostics
            .iter()
            .all(|d| !d.is_error())
    );
    // The foreign key has no index: a lint finding on the foreign key.
    let lint = session.lint().unwrap();
    assert!(
        lint.diagnostics
            .iter()
            .any(|d| d.rule_id == "PG002" && d.fix.is_some())
    );
}

#[test]
fn changesets_need_the_current_revision_and_undo_restores() {
    let (_tmp, _dir, session, _rx) = open();
    let before = session.revision().unwrap();
    let ops = json!([{"op": "add_field", "entity": "public.customer",
                      "field": {"name": "email", "type": {"kind": "text"}, "nullable": true}}]);
    let stale = session
        .apply_changeset(cs("not-the-revision", ops.clone()))
        .unwrap();
    assert!(!stale.applied);
    assert_eq!(stale.diagnostics[0].rule_id, "DB-CHG-001");
    assert_eq!(session.revision().unwrap(), before);

    let done = session.apply_changeset(cs(&before, ops)).unwrap();
    assert!(done.applied);
    assert_ne!(session.revision().unwrap(), before);
    assert!(session.undo_status().unwrap().available);
    assert!(session.undo().unwrap().undone);
    assert_eq!(session.revision().unwrap(), before);
}

#[test]
fn grouped_changesets_are_undone_in_one_step() {
    let (_tmp, _dir, session, _rx) = open();
    let before = session.revision().unwrap();
    for name in ["email", "phone"] {
        let mut changeset = cs(
            &session.revision().unwrap(),
            json!([{"op": "add_field", "entity": "public.customer",
                    "field": {"name": name, "type": {"kind": "text"}, "nullable": true}}]),
        );
        changeset.group = Some("form".to_owned());
        assert!(session.apply_changeset(changeset).unwrap().applied);
    }
    assert_eq!(session.undo_status().unwrap().history_entries, [3, 2]);
    assert_eq!(session.undo().unwrap().history_entries, [3, 2]);
    assert_eq!(session.revision().unwrap(), before);
}

/// Snapshots the base schema, applies `ops` and returns the steps of the ALTER plan as JSON.
fn plan_steps(session: &Session, name: &str, ops: Value) -> (usize, Value) {
    session.snapshot(Some(name)).unwrap();
    let rev = session.revision().unwrap();
    assert!(session.apply_changeset(cs(&rev, ops)).unwrap().applied);
    let alter = session
        .generate_alter(Some(name), None, &[], Some(name))
        .unwrap();
    assert!(alter.applicable, "{alter:?}");
    let show = serde_json::to_value(session.plan_show(name).unwrap()).unwrap();
    (alter.destructive, show)
}

#[test]
fn apply_fix_adds_the_missing_index_and_rejects_a_stale_revision() {
    let (_tmp, _dir, session, _rx) = open();
    let rev = session.revision().unwrap();
    let finding = session
        .lint()
        .unwrap()
        .diagnostics
        .into_iter()
        .find(|d| d.rule_id == "PG002")
        .unwrap();
    let stale = session
        .apply_fix(
            "old",
            &finding.rule_id,
            finding.target,
            finding.json_path.as_deref(),
        )
        .unwrap();
    assert!(!stale.applied);
    assert_eq!(stale.diagnostics[0].rule_id, "DB-CHG-001");

    let fixed = session
        .apply_fix(
            &rev,
            &finding.rule_id,
            finding.target,
            finding.json_path.as_deref(),
        )
        .unwrap();
    assert!(fixed.applied, "{:?}", fixed.diagnostics);
    assert_ne!(fixed.revision, rev);
    assert!(
        session
            .lint()
            .unwrap()
            .diagnostics
            .iter()
            .all(|d| d.rule_id != "PG002")
    );
}

#[test]
fn layout_save_stores_positions_and_wins_over_the_auto_layout() {
    let (_tmp, dir, session, _rx) = open();
    let auto = session.layout_auto().unwrap();
    assert_eq!(auto.len(), 2);
    assert!(session.layout_get().unwrap().saved.is_empty());

    let id = auto[0].id;
    let before = session.revision().unwrap();
    session
        .layout_save(BTreeMap::from([(
            id,
            Position {
                x: 1200.0,
                y: 480.0,
            },
        )]))
        .unwrap();
    assert_eq!(
        session.layout_get().unwrap().saved[&id],
        Position {
            x: 1200.0,
            y: 480.0
        }
    );
    let moved = session.layout_auto().unwrap();
    let b = moved.iter().find(|b| b.id == id).unwrap();
    assert_eq!((b.x, b.y), (1200, 480));
    // Layout is not part of the schema revision.
    assert_eq!(session.revision().unwrap(), before);
    assert!(dir.join("diagrams/layout.json").exists());
}

#[test]
fn ddl_snapshot_alter_show_and_approve() {
    let config = tempfile::tempdir().unwrap();
    // SAFETY: this is the only test in this binary that reads the configuration directory.
    unsafe { std::env::set_var("DATABEE_CONFIG_DIR", config.path()) };
    let (_tmp, _dir, session, _rx) = open();

    let ddl = session.generate_ddl().unwrap();
    assert!(ddl.sql.contains("CREATE TABLE"), "{}", ddl.sql);

    let snap = session.snapshot(Some("v1")).unwrap();
    assert_eq!(snap.name, "v1");
    assert_eq!(session.snapshot_list().unwrap(), ["v1"]);
    let rev = session.revision().unwrap();
    let ops = json!([{"op": "add_field", "entity": "public.customer",
                      "field": {"name": "email", "type": {"kind": "text"}, "nullable": true}}]);
    assert!(session.apply_changeset(cs(&rev, ops)).unwrap().applied);

    let alter = session
        .generate_alter(None, None, &[], Some("add-email"))
        .unwrap();
    assert!(alter.applicable && alter.steps > 0 && alter.destructive == 0);
    let show = session.plan_show("add-email").unwrap();
    assert_eq!(show.plan_hash, alter.plan_hash);
    assert!(!show.approved);

    // The dialog must send the hash it showed.
    let wrong = session
        .plan_approve("add-email", "deadbeef", None)
        .unwrap_err();
    assert!(wrong.contains("approval declined"), "{wrong}");
    assert!(!session.plan_show("add-email").unwrap().approved);
    let ok = session
        .plan_approve("add-email", &show.plan_hash, None)
        .unwrap();
    assert_eq!(ok.plan_hash, show.plan_hash);
    assert!(session.plan_show("add-email").unwrap().approved);

    // A destructive plan needs the plan name typed in the dialog.
    session.snapshot(Some("v2")).unwrap();
    let rev = session.revision().unwrap();
    let drop = json!([{"op": "drop_field", "field": "public.customer.note"}]);
    assert!(session.apply_changeset(cs(&rev, drop)).unwrap().applied);
    let alter = session
        .generate_alter(Some("v2"), None, &[], Some("drop-note"))
        .unwrap();
    assert!(alter.destructive > 0, "{alter:?}");
    let hash = session.plan_show("drop-note").unwrap().plan_hash;
    assert!(session.plan_approve("drop-note", &hash, None).is_err());
    assert!(
        session
            .plan_approve("drop-note", &hash, Some("other"))
            .is_err()
    );
    session
        .plan_approve("drop-note", &hash, Some("drop-note"))
        .unwrap();

    renames_are_planned_as_renames();
}

/// Renames keep the model ID, so the ALTER plan renames instead of dropping and adding. Part of
/// the test above because `plan_show` reads the configuration directory.
fn renames_are_planned_as_renames() {
    let (_tmp, _dir, session, _rx) = open();
    let rename = json!([
        {"op": "rename_entity", "entity": "public.customer", "new_name": "client"},
        {"op": "rename_field", "field": "public.client.note", "new_name": "remark"}
    ]);
    let (destructive, show) = plan_steps(&session, "rename", rename);
    let sql: Vec<&str> = show["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["sql"].as_str().unwrap())
        .collect();
    assert_eq!(destructive, 0, "{sql:?}");
    assert!(sql.iter().any(|s| s.contains("RENAME TO")), "{sql:?}");
    assert!(sql.iter().any(|s| s.contains("RENAME COLUMN")), "{sql:?}");
    assert!(
        sql.iter()
            .all(|s| !s.contains("DROP TABLE") && !s.contains("CREATE TABLE")),
        "{sql:?}"
    );

    let mixed = json!([
        {"op": "rename_entity", "entity": "public.client", "new_name": "buyer"},
        {"op": "drop_field", "field": "public.buyer.remark"}
    ]);
    let (destructive, show) = plan_steps(&session, "mixed", mixed);
    let steps = show["steps"].as_array().unwrap();
    assert_eq!(destructive, 1, "{steps:?}");
    for step in steps {
        let sql = step["sql"].as_str().unwrap();
        assert_eq!(
            step["destructive"],
            sql.contains("DROP COLUMN"),
            "{steps:?}"
        );
    }
    assert!(
        steps
            .iter()
            .any(|s| s["sql"].as_str().unwrap().contains("RENAME TO")),
        "{steps:?}"
    );
}

#[test]
fn the_watcher_reports_foreign_changes_but_not_our_own() {
    let (_tmp, dir, session, rx) = open();
    // Everything up to here, and our own writes below, stay silent.
    let rev = session.revision().unwrap();
    let ops = json!([{"op": "add_field", "entity": "public.customer",
                      "field": {"name": "email", "type": {"kind": "text"}, "nullable": true}}]);
    assert!(session.apply_changeset(cs(&rev, ops)).unwrap().applied);
    let id = session.layout_auto().unwrap()[0].id;
    session
        .layout_save(BTreeMap::from([(id, Position { x: 8.0, y: 8.0 })]))
        .unwrap();
    assert!(
        rx.recv_timeout(Duration::from_millis(1500)).is_err(),
        "own write was reported"
    );

    // Another process (here: core directly) changes the model.
    let current = session.revision().unwrap();
    let ops = json!([{"op": "add_field", "entity": "public.order",
                      "field": {"name": "note", "type": {"kind": "text"}, "nullable": true}}]);
    let report = databee_core::apply_changeset_system(&dir, &cs(&current, ops)).unwrap();
    assert!(report.applied);
    let change = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("foreign change reported");
    assert!(change.schema_changed);
    assert_eq!(change.revision.as_deref(), Some(report.revision.as_str()));
    // One change, one event (debounced), and the session is now up to date.
    assert!(rx.recv_timeout(Duration::from_millis(1000)).is_err());

    // A layout change from outside is reported as a layout change only.
    let mut layout = databee_core::layout::read_layout(&dir).unwrap().unwrap();
    layout.entities.insert(id, Position { x: 640.0, y: 16.0 });
    let project = databee_core::project::open(&dir).unwrap().project;
    databee_core::layout::save_layout(&dir, &layout, &project).unwrap();
    let change = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("layout change reported");
    assert!(change.layout_changed && !change.schema_changed);
}

#[test]
fn an_imported_mongodb_project_opens() {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            if path.is_dir() {
                copy(&path, &target);
            } else {
                std::fs::copy(&path, target).unwrap();
            }
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mongodb_model"),
        &dir,
    );
    let session = Session::default();
    session.open(&dir, |_| {}).unwrap();

    let schema = session.schema_get().unwrap();
    assert_eq!(schema.dialect.as_str(), "mongodb");
    assert_eq!(schema.entities.len(), 5);
    session.lint().unwrap();
    let findings = session.validate().unwrap().diagnostics;
    assert!(findings.iter().all(|d| !d.is_error()), "{findings:?}");
    assert_eq!(session.layout_auto().unwrap().len(), 5);
    assert!(!session.undo_status().unwrap().available);
}

#[test]
fn partial_expression_indexes_are_shown_generated_and_dropped() {
    let (_tmp, _dir, session, _rx) = open();
    let rev = session.revision().unwrap();
    let ops = json!([
        {"op": "add_field", "entity": "public.customer",
         "field": {"name": "email", "type": {"kind": "text"}, "nullable": true}},
        {"op": "add_index", "entity": "public.customer", "name": "customer_email_lower",
         "parts": [{"expr": "lower(email)"}], "predicate": "email IS NOT NULL"}
    ]);
    let report = session.apply_changeset(cs(&rev, ops)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);

    let schema = session.schema_get().unwrap();
    let index = &schema.entities[0].indexes[0];
    assert_eq!(index.parts, ["lower(email)"]);
    assert_eq!(index.predicate.as_deref(), Some("email IS NOT NULL"));
    let sql = session.generate_ddl().unwrap().sql;
    let create = sql
        .lines()
        .find(|l| l.contains("customer_email_lower"))
        .unwrap_or_else(|| panic!("{sql}"));
    assert!(create.contains("lower(email)"), "{sql}");
    assert!(sql.contains("email IS NOT NULL"), "{sql}");

    let drop = json!([{"op": "drop_index", "entity": "public.customer",
                      "index": index.id.to_string()}]);
    let report = session
        .apply_changeset(cs(&session.revision().unwrap(), drop))
        .unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    assert!(session.schema_get().unwrap().entities[0].indexes.is_empty());
    assert!(
        !session
            .generate_ddl()
            .unwrap()
            .sql
            .contains("customer_email_lower")
    );
}

/// The operation shapes the editor builds (`edit.ts`), against the real core: objects by ID,
/// a namespace created together with the first entity, `null` removing a default.
#[test]
fn editor_changesets_are_accepted_by_the_core() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("fresh");
    init(&dir, Some("fresh")).unwrap();
    let session = Session::default();
    let info = session.open(&dir, |_| {}).unwrap();
    let first = json!([
        {"op": "add_namespace", "name": "public", "ref": "ns"},
        {"op": "add_entity", "namespace": "@ns", "name": "job", "ref": "new",
         "fields": [{"name": "id", "type": int(64), "nullable": false},
                    {"name": "note", "type": {"kind": "text"}, "nullable": true, "default": "'x'"}],
         "primary_key": ["id"]},
        {"op": "add_entity", "namespace": "@ns", "name": "owner", "ref": "owner",
         "fields": [{"name": "id", "type": int(64), "nullable": false}], "primary_key": ["id"]}
    ]);
    let report = session.apply_changeset(cs(&info.revision, first)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    let (job, owner) = (report.labels["new"].clone(), report.labels["owner"].clone());

    let schema = session.schema_get().unwrap();
    let job_view = schema
        .entities
        .iter()
        .find(|e| e.id.to_string() == job)
        .unwrap();
    let note = job_view.fields[1].id.to_string();
    let edit = json!([
        {"op": "rename_entity", "entity": job, "new_name": "task"},
        {"op": "alter_field", "field": note, "default": null, "comment": "free text"},
        {"op": "set_comment", "target": job, "comment": "Work items"},
        {"op": "add_field", "entity": job, "field": {"name": "owner_id", "type": int(64), "nullable": false}},
        {"op": "add_foreign_key", "entity": job, "fields": ["owner_id"], "target_entity": owner,
         "target_fields": ["id"], "on_delete": "cascade", "on_update": "no_action"},
        {"op": "add_index", "entity": job, "parts": ["owner_id"], "unique": false},
        {"op": "add_unique", "entity": job, "fields": ["note"]}
    ]);
    let rev = session.revision().unwrap();
    let report = session.apply_changeset(cs(&rev, edit)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    let schema = session.schema_get().unwrap();
    let task = schema
        .entities
        .iter()
        .find(|e| e.id.to_string() == job)
        .unwrap();
    assert_eq!(task.name, "task");
    assert_eq!(task.fields[1].default, None);
    assert_eq!(
        serde_json::to_value(task.foreign_keys[0].on_delete).unwrap(),
        "cascade"
    );
}
