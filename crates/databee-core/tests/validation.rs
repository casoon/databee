//! Hand-edited project files are reported precisely and do not take the rest down.
#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::fs;

use databee_core::project::{open, save};
use fixture::*;

fn saved() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    save(dir.path(), &project().0).unwrap();
    dir
}

#[test]
fn syntax_error_in_one_entity_file_leaves_the_rest_loaded() {
    let dir = saved();
    let path = dir.path().join("schema/public/order.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace("\"kind\": \"table\",", "\"kind\": \"table\" ,,"),
    )
    .unwrap();
    let loaded = open(dir.path()).unwrap();
    let d = loaded
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "DB-FMT-003")
        .unwrap();
    assert_eq!(d.file.as_deref(), Some("schema/public/order.json"));
    assert!(d.message.starts_with("invalid file:"), "{}", d.message);
    assert!(loaded.project.entities.iter().any(|e| e.name == "customer"));
}

#[test]
fn missing_required_field_is_named() {
    let dir = saved();
    let path = dir.path().join("schema/public/customer.json");
    let text = fs::read_to_string(&path).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v.as_object_mut().unwrap().remove("kind");
    fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let loaded = open(dir.path()).unwrap();
    let d = loaded
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "DB-FMT-003")
        .unwrap();
    assert_eq!(d.file.as_deref(), Some("schema/public/customer.json"));
    assert!(d.message.contains("missing field `kind`"), "{}", d.message);
    assert!(loaded.project.entities.iter().any(|e| e.name == "order"));
}

#[test]
fn unknown_id_is_reported_at_the_referencing_field() {
    let dir = saved();
    let path = dir.path().join("schema/public/order.json");
    let text = fs::read_to_string(&path).unwrap();
    let customer = find(&project().0, "customer").id.to_string();
    let ghost = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    fs::write(
        &path,
        text.replace(
            &format!("\"target_entity\": \"{customer}\""),
            &format!("\"target_entity\": \"{ghost}\""),
        ),
    )
    .unwrap();
    let loaded = open(dir.path()).unwrap();
    let d = loaded
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "DB-VAL-002")
        .unwrap();
    assert_eq!(d.file.as_deref(), Some("schema/public/order.json"));
    assert_eq!(
        d.json_path.as_deref(),
        Some("$.foreign_keys[0].target_entity")
    );
    assert!(d.message.contains(ghost));
    assert!(loaded.project.entities.iter().any(|e| e.name == "customer"));
}
