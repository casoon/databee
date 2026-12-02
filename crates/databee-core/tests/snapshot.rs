#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_core::{list_snapshots, load_snapshot, project, snapshot};

#[test]
fn snapshot_copies_model_files_and_loads_like_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let (model, _) = fixture::project();
    project::save(dir.path(), &model).unwrap();

    let report = snapshot(dir.path(), Some("v1")).unwrap();
    assert_eq!(report.name, "v1");
    let snap = dir.path().join("snapshots/v1");
    assert!(snap.join("project.toml").is_file());
    assert!(snap.join("schema/public/customer.json").is_file());
    assert!(!snap.join("snapshots").exists());

    let loaded = load_snapshot(dir.path(), "v1").unwrap();
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.project, model);
}

#[test]
fn snapshots_are_immutable_and_default_to_a_utc_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let (model, _) = fixture::project();
    project::save(dir.path(), &model).unwrap();

    snapshot(dir.path(), Some("v1")).unwrap();
    let err = snapshot(dir.path(), Some("v1")).unwrap_err().to_string();
    assert!(err.contains("already exists"), "{err}");

    let auto = snapshot(dir.path(), None).unwrap();
    assert_eq!(auto.name.len(), 15, "{}", auto.name);
    assert_eq!(auto.name.as_bytes()[8], b'-');
    assert_eq!(
        list_snapshots(dir.path()).unwrap(),
        ["v1", auto.name.as_str()]
    );
    assert!(load_snapshot(dir.path(), "missing").is_err());
    assert!(snapshot(dir.path(), Some("../x")).is_err());
}
