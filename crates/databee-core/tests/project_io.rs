#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::fs;

use databee_core::project::{ProjectError, open, save};
use databee_model::*;
use fixture::*;

#[test]
fn saved_fixture_opens_equal() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    let loaded = open(dir.path()).unwrap();
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.project, project);
    assert!(dir.path().join("schema/public/customer.json").is_file());
}

#[test]
fn rename_removes_old_file_and_keeps_reference() {
    let dir = tempfile::tempdir().unwrap();
    let (mut project, _) = project();
    save(dir.path(), &project).unwrap();
    let customer_id = find(&project, "customer").id;
    project
        .entities
        .iter_mut()
        .find(|e| e.id == customer_id)
        .unwrap()
        .name = "client".into();
    save(dir.path(), &project).unwrap();
    assert!(!dir.path().join("schema/public/customer.json").exists());
    assert!(dir.path().join("schema/public/client.json").is_file());
    let loaded = open(dir.path()).unwrap();
    assert!(loaded.diagnostics.is_empty());
    assert_eq!(
        find(&loaded.project, "order").foreign_keys[0].target_entity,
        customer_id
    );
}

#[test]
fn removed_entity_and_empty_namespace_dir_disappear() {
    let dir = tempfile::tempdir().unwrap();
    let (mut project, _) = project();
    save(dir.path(), &project).unwrap();
    project.entities.clear();
    project.types.clear();
    project.namespaces.clear();
    save(dir.path(), &project).unwrap();
    assert!(!dir.path().join("schema/public").exists());
}

#[test]
fn unknown_dialect_extension_is_byte_identical_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    let path = dir.path().join("schema/public/customer.json");
    let mut loaded = open(dir.path()).unwrap().project;
    loaded
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap()
        .extensions
        .0
        .insert(
            "futuredb".into(),
            Extension {
                version: 3,
                data: serde_json::json!({ "a": [1] }),
            },
        );
    save(dir.path(), &loaded).unwrap();
    let before = fs::read(&path).unwrap();
    let reopened = open(dir.path()).unwrap();
    save(dir.path(), &reopened.project).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(String::from_utf8(before).unwrap().contains("futuredb"));
}

#[test]
fn newer_format_version_is_rejected_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    fs::write(
        dir.path().join("project.toml"),
        "format_version = 2\nname = \"orders\"\n",
    )
    .unwrap();
    let Err(ProjectError::Invalid(diags)) = open(dir.path()) else {
        panic!("expected rejection");
    };
    assert_eq!(diags[0].rule_id, "DB-FMT-001");
}

#[test]
fn broken_entity_file_is_reported_others_load_and_file_survives_save() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    let order = dir.path().join("schema/public/order.json");
    fs::write(&order, "{ broken").unwrap();
    let loaded = open(dir.path()).unwrap();
    let broken = loaded
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "DB-FMT-003")
        .unwrap();
    assert_eq!(broken.file.as_deref(), Some("schema/public/order.json"));
    assert!(loaded.project.entities.iter().any(|e| e.name == "customer"));

    // Saving a project without `order` must not delete the hand-edited broken file.
    let mut rest = loaded.project;
    rest.entities.retain(|e| e.name == "customer");
    save(dir.path(), &rest).unwrap();
    assert_eq!(fs::read_to_string(&order).unwrap(), "{ broken");
}

#[test]
fn invalid_project_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (mut project, mut ids) = project();
    project.entities[1].foreign_keys[0].target_entity = ids.next_id();
    let Err(ProjectError::Invalid(diags)) = save(dir.path(), &project) else {
        panic!("expected rejection");
    };
    assert_eq!(diags[0].rule_id, "DB-VAL-002");
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[test]
fn missing_manifest_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let Err(ProjectError::Invalid(diags)) = open(dir.path()) else {
        panic!("expected error");
    };
    assert_eq!(diags[0].rule_id, "DB-FMT-004");
}
