//! Changesets on a project directory: atomic, revision checked, undoable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_core::{
    Changeset, apply_changeset_system, init, inspect, lint, revision, undo, undo_status, validate,
};
use serde_json::{Value, json};

fn project() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    init(&dir, Some("shop")).unwrap();
    (tmp, dir)
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if !path.ends_with(".databee/lock") {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[track_caller]
fn assert_same(actual: &BTreeMap<String, Vec<u8>>, expected: &BTreeMap<String, Vec<u8>>) {
    let keys = |m: &BTreeMap<String, Vec<u8>>| m.keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(actual), keys(expected), "set of files differs");
    for (path, bytes) in expected {
        assert!(actual[path] == *bytes, "{path} differs");
    }
}

fn changeset(base: &str, ops: Value, dry_run: bool) -> Changeset {
    serde_json::from_value(json!({"base_revision": base, "ops": ops, "dry_run": dry_run})).unwrap()
}

fn rev(dir: &Path) -> String {
    revision(dir).unwrap().revision
}

fn add_customer() -> Value {
    json!([
        {"op":"add_namespace","name":"public","ref":"ns"},
        {"op":"add_entity","namespace":"@ns","name":"customer","ref":"customer",
         "fields":[{"name":"id","type":{"kind":"int","bits":64}},
                   {"name":"email","type":{"kind":"text"}}],
         "primary_key":["id"]},
    ])
}

#[test]
fn init_ignores_the_databee_and_out_directories() {
    let (_tmp, dir) = project();
    let ignore = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|l| l == ".databee/"));
    // Data exports can hold personal data.
    assert!(ignore.lines().any(|l| l == "out/"));
}

#[test]
fn applies_writes_files_and_reports_labels_and_revision() {
    let (_tmp, dir) = project();
    let base = rev(&dir);
    let report = apply_changeset_system(&dir, &changeset(&base, add_customer(), false)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    assert_eq!(report.labels.len(), 2);
    assert_eq!(report.revision, rev(&dir));
    assert_ne!(report.revision, base);
    let paths: Vec<_> = report
        .changed_files
        .iter()
        .map(|f| f.path.as_str())
        .collect();
    assert!(paths.contains(&"schema/public/customer.json"), "{paths:?}");
    assert!(dir.join(".databee/history/000001.json").exists());
    let loaded = databee_core::project::open(&dir).unwrap();
    assert!(loaded.diagnostics.iter().all(|d| !d.is_error()));
}

#[test]
fn stale_base_revision_is_rejected_without_writing() {
    let (_tmp, dir) = project();
    let before = tree(&dir);
    let report =
        apply_changeset_system(&dir, &changeset(&"0".repeat(64), add_customer(), false)).unwrap();
    assert!(!report.applied);
    assert_eq!(report.diagnostics[0].rule_id, "DB-CHG-001");
    assert_same(&tree(&dir), &before);
}

#[test]
fn unresolved_references_are_all_reported_and_nothing_is_written() {
    let (_tmp, dir) = project();
    let before = tree(&dir);
    let ops = json!([
        {"op":"add_namespace","name":"public"},
        {"op":"drop_entity","entity":"public.nope"},
        {"op":"add_field","entity":"@gone","field":{"name":"x","type":{"kind":"bool"}}},
    ]);
    let report = apply_changeset_system(&dir, &changeset(&rev(&dir), ops, false)).unwrap();
    assert!(!report.applied);
    let codes: Vec<_> = report
        .diagnostics
        .iter()
        .map(|d| d.rule_id.as_str())
        .collect();
    assert_eq!(codes, ["DB-CHG-002", "DB-CHG-002"]);
    assert_same(&tree(&dir), &before);
}

#[test]
fn a_changeset_that_fails_validation_is_rejected_as_a_whole() {
    let (_tmp, dir) = project();
    let base = rev(&dir);
    assert!(
        apply_changeset_system(&dir, &changeset(&base, add_customer(), false))
            .unwrap()
            .applied
    );
    let before = tree(&dir);
    // The first operation is fine, the second creates a foreign key between incompatible types.
    let ops = json!([
        {"op":"add_entity","namespace":"public","name":"note","ref":"note",
         "fields":[{"name":"id","type":{"kind":"int","bits":64}},
                   {"name":"customer_id","type":{"kind":"text"}}],
         "primary_key":["id"]},
        {"op":"add_foreign_key","entity":"@note","fields":["customer_id"],
         "target_entity":"public.customer"},
    ]);
    let report = apply_changeset_system(&dir, &changeset(&rev(&dir), ops, false)).unwrap();
    assert!(!report.applied);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-VAL-007" && d.is_error()),
        "{:?}",
        report.diagnostics
    );
    assert_same(&tree(&dir), &before);
}

#[test]
fn dry_run_writes_nothing_and_keeps_the_revision() {
    let (_tmp, dir) = project();
    let before = tree(&dir);
    let base = rev(&dir);
    let dry = apply_changeset_system(&dir, &changeset(&base, add_customer(), true)).unwrap();
    assert!(!dry.applied && dry.dry_run);
    assert!(!dry.changed_files.is_empty());
    assert_same(&tree(&dir), &before);
    assert_eq!(dry.revision, base);
    assert_eq!(dry.labels.len(), 2);
}

#[test]
fn undo_restores_the_bytes_and_removes_the_entry() {
    let (_tmp, dir) = project();
    let start = tree(&dir);
    let base = rev(&dir);
    apply_changeset_system(&dir, &changeset(&base, add_customer(), false)).unwrap();
    let second = json!([
        {"op":"rename_entity","entity":"public.customer","new_name":"client"},
        {"op":"add_field","entity":"public.client","field":{"name":"note","type":{"kind":"text"},"nullable":true}},
    ]);
    let mid = tree(&dir);
    let report = apply_changeset_system(&dir, &changeset(&rev(&dir), second, false)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    // The rename moves the file.
    assert!(dir.join("schema/public/client.json").exists());
    assert!(!dir.join("schema/public/customer.json").exists());

    let undone = undo(&dir).unwrap();
    assert!(undone.undone, "{:?}", undone.diagnostics);
    assert_eq!(undone.history_entry, Some(2));
    assert_same(&tree(&dir), &mid);
    assert_eq!(undone.revision, rev(&dir));

    assert!(undo(&dir).unwrap().undone);
    let without_history: BTreeMap<_, _> = tree(&dir);
    assert_same(&without_history, &start);
    let nothing = undo(&dir).unwrap();
    assert!(!nothing.undone);
    assert_eq!(nothing.diagnostics[0].rule_id, "DB-CHG-003");
}

#[test]
fn undo_refuses_after_the_project_changed() {
    let (_tmp, dir) = project();
    apply_changeset_system(&dir, &changeset(&rev(&dir), add_customer(), false)).unwrap();
    // A hand edit: add a comment to the entity file.
    let file = dir.join("schema/public/customer.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    value["comment"] = json!("edited by hand");
    std::fs::write(&file, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    let before = tree(&dir);
    let report = undo(&dir).unwrap();
    assert!(!report.undone);
    assert_eq!(report.diagnostics[0].rule_id, "DB-CHG-003");
    assert_same(&tree(&dir), &before);
}

#[cfg(unix)]
#[test]
fn a_failing_write_restores_every_file_and_leaves_no_history() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, dir) = project();
    apply_changeset_system(&dir, &changeset(&rev(&dir), add_customer(), false)).unwrap();
    let before = tree(&dir);
    let locked = dir.join("schema/public");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Writing `schema/other/...` and `schema/namespaces.json` works, `schema/public/...` fails.
    let ops = json!([
        {"op":"add_namespace","name":"other","ref":"o"},
        {"op":"add_entity","namespace":"@o","name":"a","fields":[{"name":"id","type":{"kind":"int","bits":32}}],"primary_key":["id"]},
        {"op":"add_entity","namespace":"public","name":"b","fields":[{"name":"id","type":{"kind":"int","bits":32}}],"primary_key":["id"]},
    ]);
    let result = apply_changeset_system(&dir, &changeset(&rev(&dir), ops, false));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if result.is_ok() {
        // Running with rights that ignore permissions (e.g. root): nothing to test.
        return;
    }
    assert!(result.is_err());
    assert_same(&tree(&dir), &before);
    assert!(!dir.join("schema/other").exists());
}

#[test]
fn schema_get_lists_entities_and_the_revision() {
    let (_tmp, dir) = project();
    apply_changeset_system(&dir, &changeset(&rev(&dir), add_customer(), false)).unwrap();
    let view = databee_core::schema_get(&dir).unwrap();
    assert_eq!(view.revision, rev(&dir));
    let customer = &view.entities[0];
    assert_eq!(customer.qualified_name, "public.customer");
    assert_eq!(customer.primary_key.as_ref().unwrap().fields, ["id"]);
}

#[test]
fn apply_fix_rejects_stale_revisions_and_unknown_findings() {
    let (_tmp, dir) = project();
    let current = rev(&dir);
    let stale = databee_core::apply_fix(&dir, "0000", "PG-X", None, None).unwrap();
    assert!(!stale.applied);
    assert_eq!(stale.diagnostics[0].rule_id, "DB-CHG-001");
    assert_eq!(stale.revision, current);
    let err = databee_core::apply_fix(&dir, &current, "PG-X", None, None).unwrap_err();
    assert!(err.to_string().contains("no finding"));
}

#[test]
fn a_field_is_marked_sensitive_through_a_changeset_and_shows_in_schema_get() {
    let (_tmp, dir) = project();
    let mut ops = add_customer();
    ops.as_array_mut().unwrap()[1]["fields"][1]["sensitive"] = json!(true);
    let first = apply_changeset_system(&dir, &changeset(&rev(&dir), ops, false)).unwrap();
    assert!(first.applied, "{:?}", first.diagnostics);
    let view = databee_core::schema_get(&dir).unwrap();
    let fields = &view.entities[0].fields;
    assert!(!fields[0].sensitive && fields[1].sensitive);
    let text = std::fs::read_to_string(dir.join("schema/public/customer.json")).unwrap();
    assert_eq!(text.matches("\"sensitive\": true").count(), 1, "{text}");

    // Unmarking removes the key from the file again.
    let off = json!([{"op":"alter_field","field":"public.customer.email","sensitive":false}]);
    let second = apply_changeset_system(&dir, &changeset(&rev(&dir), off, false)).unwrap();
    assert!(second.applied, "{:?}", second.diagnostics);
    let text = std::fs::read_to_string(dir.join("schema/public/customer.json")).unwrap();
    assert!(!text.contains("sensitive"), "{text}");
}

fn add_unindexed_note() -> Value {
    json!([
        {"op":"add_entity","namespace":"public","name":"note","ref":"note",
         "fields":[{"name":"id","type":{"kind":"int","bits":64}},
                   {"name":"customer_id","type":{"kind":"int","bits":64}}],
         "primary_key":["id"]},
        {"op":"add_foreign_key","entity":"@note","fields":["customer_id"],
         "target_entity":"public.customer"},
    ])
}

#[test]
fn an_applied_fix_is_recorded_and_undone_before_the_changeset() {
    let (_tmp, dir) = project();
    apply_changeset_system(&dir, &changeset(&rev(&dir), add_customer(), false)).unwrap();
    let after_customer = tree(&dir);
    let report =
        apply_changeset_system(&dir, &changeset(&rev(&dir), add_unindexed_note(), false)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    let after_note = tree(&dir);

    let lint = databee_core::lint(&dir, false, None).unwrap();
    let finding = lint
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "PG002")
        .expect("PG002 finding");
    let fix = databee_core::apply_fix(
        &dir,
        &rev(&dir),
        "PG002",
        finding.target,
        finding.json_path.as_deref(),
    )
    .unwrap();
    assert!(fix.applied, "{:?}", fix.diagnostics);
    let after_fix = tree(&dir);
    assert_ne!(after_fix, after_note);
    assert!(
        !databee_core::lint(&dir, false, None)
            .unwrap()
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "PG002")
    );

    let first = undo(&dir).unwrap();
    assert!(first.undone, "{:?}", first.diagnostics);
    assert_eq!(first.history_entry, Some(3));
    assert_eq!(first.revision, rev(&dir));
    assert_same(
        &tree_without_history(&dir),
        &tree_without_history_of(&after_note),
    );

    let second = undo(&dir).unwrap();
    assert!(second.undone, "{:?}", second.diagnostics);
    assert_same(
        &tree_without_history(&dir),
        &tree_without_history_of(&after_customer),
    );
}

#[test]
fn a_fix_that_applies_nothing_writes_no_history_entry() {
    let (_tmp, dir) = project();
    apply_changeset_system(&dir, &changeset(&rev(&dir), add_customer(), false)).unwrap();
    let history = |dir: &Path| {
        std::fs::read_dir(dir.join(".databee/history"))
            .unwrap()
            .count()
    };
    let before = history(&dir);
    let report = databee_core::lint(&dir, true, None).unwrap();
    assert!(report.applied.is_empty());
    assert_eq!(history(&dir), before);
}

fn tree_without_history_of(t: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    t.iter()
        .filter(|(k, _)| !k.starts_with(".databee/"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn tree_without_history(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    tree_without_history_of(&tree(dir))
}

#[test]
fn undo_status_follows_history_and_the_project_revision() {
    let (_tmp, dir) = project();
    let empty = undo_status(&dir).unwrap();
    assert!(!empty.available && empty.history_entry.is_none());
    assert_eq!(empty.diagnostics[0].rule_id, "DB-CHG-003");

    apply_changeset_system(&dir, &changeset(&rev(&dir), add_customer(), false)).unwrap();
    let second = json!([{"op":"rename_entity","entity":"public.customer","new_name":"client"}]);
    apply_changeset_system(&dir, &changeset(&rev(&dir), second, false)).unwrap();
    let status = undo_status(&dir).unwrap();
    assert!(status.available, "{:?}", status.diagnostics);
    assert_eq!(status.history_entry, Some(2));
    assert!(status.diagnostics.is_empty());
    assert_eq!(status.revision, rev(&dir));

    let before = tree(&dir);
    undo_status(&dir).unwrap();
    assert_same(&tree(&dir), &before);

    assert!(undo(&dir).unwrap().undone);
    let after_undo = undo_status(&dir).unwrap();
    assert!(after_undo.available);
    assert_eq!(after_undo.history_entry, Some(1));

    let file = dir.join("schema/public/customer.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    value["comment"] = json!("edited by hand");
    std::fs::write(&file, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    let blocked = undo_status(&dir).unwrap();
    assert!(!blocked.available);
    assert_eq!(blocked.diagnostics[0].rule_id, "DB-CHG-003");
}

/// Applies `ops` with the given `group` to the current revision.
fn apply_grouped(dir: &Path, group: Option<&str>, ops: Value) {
    let mut cs = changeset(&rev(dir), ops, false);
    cs.group = group.map(str::to_owned);
    let report = apply_changeset_system(dir, &cs).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
}

fn add_text_field(name: &str) -> Value {
    json!([{"op":"add_field","entity":"public.customer",
            "field":{"name":name,"type":{"kind":"text"},"nullable":true}}])
}

#[test]
fn a_group_of_changesets_is_undone_in_one_step() {
    let (_tmp, dir) = project();
    apply_grouped(&dir, None, add_customer());
    let start = tree_without_history(&dir);
    let start_revision = rev(&dir);
    // `note.json` is created and then modified inside the group.
    apply_grouped(
        &dir,
        Some("g"),
        json!([{"op":"add_entity","namespace":"public","name":"note",
                "fields":[{"name":"id","type":{"kind":"int","bits":64}}],"primary_key":["id"]}]),
    );
    apply_grouped(
        &dir,
        Some("g"),
        json!([{"op":"add_field","entity":"public.note",
                "field":{"name":"body","type":{"kind":"text"},"nullable":true}}]),
    );
    apply_grouped(&dir, Some("g"), add_text_field("phone"));

    let before = tree(&dir);
    let status = undo_status(&dir).unwrap();
    assert_eq!(status.history_entry, Some(4));
    assert_eq!(status.history_entries, [4, 3, 2]);
    assert_same(&tree(&dir), &before);

    let undone = undo(&dir).unwrap();
    assert!(undone.undone, "{:?}", undone.diagnostics);
    assert_eq!(undone.history_entry, Some(4));
    assert_eq!(undone.history_entries, [4, 3, 2]);
    assert_eq!(undone.revision, start_revision);
    assert_eq!(rev(&dir), start_revision);
    assert_same(&tree_without_history(&dir), &start);
    assert_eq!(undo_status(&dir).unwrap().history_entries, [1]);
}

#[test]
fn different_and_missing_groups_are_not_merged() {
    let (_tmp, dir) = project();
    apply_grouped(&dir, None, add_customer());
    apply_grouped(&dir, Some("a"), add_text_field("one"));
    apply_grouped(&dir, Some("b"), add_text_field("two"));
    apply_grouped(&dir, None, add_text_field("three"));
    apply_grouped(&dir, None, add_text_field("four"));
    for expected in [5, 4, 3, 2, 1] {
        assert_eq!(undo(&dir).unwrap().history_entries, [expected]);
    }
    let empty = undo(&dir).unwrap();
    assert!(!empty.undone && empty.history_entries.is_empty());
}

#[test]
fn a_foreign_change_between_entries_of_a_group_breaks_the_chain() {
    let (_tmp, dir) = project();
    apply_grouped(&dir, None, add_customer());
    apply_grouped(&dir, Some("g"), add_text_field("one"));
    let file = dir.join("schema/public/customer.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    value["comment"] = json!("edited by hand");
    std::fs::write(&file, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    apply_grouped(&dir, Some("g"), add_text_field("two"));

    assert_eq!(undo_status(&dir).unwrap().history_entries, [3]);
    assert_eq!(undo(&dir).unwrap().history_entries, [3]);
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(kept.contains("edited by hand") && kept.contains("\"one\""));
    // The older entry of the group no longer leads to the current revision.
    let status = undo_status(&dir).unwrap();
    assert!(!status.available && status.history_entries.is_empty());
}

#[test]
fn history_entries_without_a_group_are_still_read() {
    let (_tmp, dir) = project();
    apply_grouped(&dir, None, add_customer());
    let old = std::fs::read_to_string(dir.join(".databee/history/000001.json")).unwrap();
    assert!(!old.contains("\"group\""), "{old}");
    apply_grouped(&dir, Some("g"), add_text_field("one"));
    assert_eq!(undo(&dir).unwrap().history_entries, [2]);
    assert_eq!(undo(&dir).unwrap().history_entries, [1]);
}

#[test]
fn a_group_that_replaces_an_entity_under_another_case_is_restored() {
    let (_tmp, dir) = project();
    apply_grouped(&dir, None, add_customer());
    let start = tree_without_history(&dir);
    apply_grouped(
        &dir,
        Some("g"),
        json!([{"op":"drop_entity","entity":"public.customer"}]),
    );
    apply_grouped(
        &dir,
        Some("g"),
        json!([{"op":"add_entity","namespace":"public","name":"Customer",
                "fields":[{"name":"id","type":{"kind":"int","bits":64}}],"primary_key":["id"]}]),
    );
    assert_eq!(undo(&dir).unwrap().history_entries, [3, 2]);
    assert_same(&tree_without_history(&dir), &start);
}

#[test]
fn init_refuses_model_files_without_a_manifest_and_writes_nothing() {
    for keep in ["schema/public/customer.json", "schema/types.json"] {
        let (_tmp, dir) = project();
        let base = rev(&dir);
        apply_changeset_system(&dir, &changeset(&base, add_customer(), false)).unwrap();
        let content = std::fs::read(dir.join(keep)).unwrap();
        std::fs::remove_dir_all(dir.join("schema")).unwrap();
        std::fs::create_dir_all(dir.join(keep).parent().unwrap()).unwrap();
        std::fs::write(dir.join(keep), content).unwrap();
        std::fs::remove_file(dir.join("project.toml")).unwrap();
        let before = tree(&dir);
        for error in [
            init(&dir, Some("shop")).unwrap_err(),
            inspect(&dir).unwrap_err(),
            validate(&dir, false).unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(
                message.contains("restore project.toml from version control"),
                "{message}"
            );
        }
        assert_same(&tree(&dir), &before);
    }
}

#[test]
fn init_ignores_json_files_that_are_no_model() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    std::fs::create_dir_all(dir.join("schema/api")).unwrap();
    std::fs::write(dir.join("schema/openapi.json"), "{}").unwrap();
    std::fs::write(dir.join("schema/api/user.json"), "{\"type\": \"object\"}").unwrap();
    let message = inspect(&dir).unwrap_err().to_string();
    assert!(message.ends_with("run `databee init` first"), "{message}");
    init(&dir, Some("shop")).unwrap();
    assert!(dir.join("schema/api/user.json").exists());
}

/// A folder spelled unlike the namespace is the same folder on a case-insensitive file system.
#[test]
fn a_folder_spelled_in_another_case_keeps_all_its_entities() {
    let (_tmp, dir) = project();
    let ops = json!([
        {"op":"add_namespace","name":"sales","ref":"ns"},
        {"op":"add_entity","namespace":"@ns","name":"customer",
         "fields":[{"name":"id","type":{"kind":"int","bits":64}}]},
        {"op":"add_entity","namespace":"@ns","name":"invoice",
         "fields":[{"name":"id","type":{"kind":"int","bits":64}}]},
    ]);
    let base = rev(&dir);
    assert!(
        apply_changeset_system(&dir, &changeset(&base, ops, false))
            .unwrap()
            .applied
    );
    let schema = dir.join("schema");
    std::fs::rename(schema.join("sales"), schema.join("interim")).unwrap();
    std::fs::rename(schema.join("interim"), schema.join("Sales")).unwrap();
    let (before, base) = (tree(&schema), rev(&dir));

    let ops = json!([{"op":"add_field","entity":"sales.customer",
                      "field":{"name":"email","type":{"kind":"text"}}}]);
    let report = apply_changeset_system(&dir, &changeset(&base, ops, false)).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
    let loaded = databee_core::project::open(&dir).unwrap();
    assert_eq!(loaded.project.entities.len(), 2, "{:?}", loaded.diagnostics);
    assert_eq!(rev(&dir), report.revision);

    assert!(undo(&dir).unwrap().undone);
    assert_eq!(rev(&dir), base);
    assert_same(&tree(&schema), &before);
}

#[test]
fn concurrent_changesets_with_one_base_revision_apply_exactly_once() {
    let (_tmp, dir) = project();
    let base = rev(&dir);
    let start = std::sync::Barrier::new(16);
    let results: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let (dir, base, start) = (&dir, &base, &start);
                scope.spawn(move || {
                    let name = format!("ns{i}");
                    let ops = json!([{"op":"add_namespace","name":name}]);
                    start.wait();
                    let report = apply_changeset_system(dir, &changeset(base, ops, false));
                    (name, report)
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut winners = Vec::new();
    for (name, report) in results {
        let report = report.unwrap();
        if report.applied {
            winners.push(name);
        } else {
            assert_eq!(report.diagnostics[0].rule_id, "DB-CHG-001");
        }
    }
    assert_eq!(winners.len(), 1, "{winners:?}");
    let loaded = databee_core::project::open(&dir).unwrap();
    assert_eq!(loaded.project.namespaces.len(), 1);
    assert_eq!(loaded.project.namespaces[0].name, winners[0]);
    let history = std::fs::read_dir(dir.join(".databee/history")).unwrap();
    assert_eq!(history.count(), 1);
}

#[test]
fn a_missing_project_gets_no_lock_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let ops = changeset(&"0".repeat(64), add_customer(), false);
    assert!(apply_changeset_system(tmp.path(), &ops).is_err());
    assert!(undo(tmp.path()).is_err());
    assert!(validate(tmp.path(), true).is_err());
    assert!(lint(tmp.path(), true, None).is_err());
    assert!(!tmp.path().join(".databee").exists());
}
