#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::fs;

use databee_core::project::{open, save};
use fixture::*;

#[test]
fn save_writes_schemas_and_schema_references() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    for kind in ["entity", "namespaces", "types", "domains"] {
        let path = dir
            .path()
            .join(format!(".databee/schemas/{kind}.schema.json"));
        let text = fs::read_to_string(&path).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap();
    }
    let order = fs::read_to_string(dir.path().join("schema/public/order.json")).unwrap();
    assert!(order.contains(
        "\"$schema\": \"https://casoon.github.io/databee/schemas/0.1/entity.schema.json\""
    ));
    assert!(open(dir.path()).unwrap().diagnostics.is_empty());
}

#[test]
fn second_save_leaves_schema_files_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    let path = dir.path().join(".databee/schemas/entity.schema.json");
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    save(dir.path(), &project).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
}
