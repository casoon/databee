//! A pulled field carries its native type in the dialect extension; `alter_field` must not be
//! overridden by it.

use std::path::{Path, PathBuf};

use databee_adapter::Dialect;
use databee_core::{
    AlterRequest, apply_changeset_system, generate_alter, generate_ddl, init_with_dialect, project,
    revision, snapshot, undo,
};
use databee_model::{Extension, Extensions};
use serde_json::{Value, json};

fn apply(dir: &Path, ops: Value) {
    let base = revision(dir).unwrap().revision;
    let changeset = serde_json::from_value(json!({"base_revision": base, "ops": ops})).unwrap();
    let report = apply_changeset_system(dir, &changeset).unwrap();
    assert!(report.applied, "{:?}", report.diagnostics);
}

/// A project whose field `public.t.code` looks as `pull` leaves a fixed-length column.
fn pulled(dialect: Dialect, data: Value) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    init_with_dialect(&dir, Some("shop"), dialect).unwrap();
    apply(
        &dir,
        json!([
            {"op":"add_namespace","name":"public","ref":"ns"},
            {"op":"add_entity","namespace":"@ns","name":"t",
             "fields":[{"name":"code","type":{"kind":"text","max_len":3}}]},
        ]),
    );
    let mut model = project::open(&dir).unwrap().project;
    model.entities[0].fields[0].extensions = Extensions(
        [(dialect.to_string(), Extension { version: 1, data })]
            .into_iter()
            .collect(),
    );
    project::save(&dir, &model).unwrap();
    (tmp, dir)
}

fn widen(dir: &Path) {
    apply(
        dir,
        json!([{"op":"alter_field","field":"public.t.code","type":{"kind":"text","max_len":50}}]),
    );
}

fn ddl(dir: &Path) -> String {
    let report = generate_ddl(dir).unwrap();
    assert!(!report.sql.is_empty(), "{:?}", report.diagnostics);
    report.sql
}

fn check(dialect: Dialect, data: Value, old: &str, new: &str) {
    let (_tmp, dir) = pulled(dialect, data);
    let before = ddl(&dir);
    assert!(before.contains(old), "{before}");

    widen(&dir);
    let after = ddl(&dir);
    assert!(after.contains(new) && !after.contains(old), "{after}");

    assert!(undo(&dir).unwrap().undone);
    assert_eq!(ddl(&dir), before);
}

#[test]
fn postgres_ddl_and_alter_plan_follow_the_new_type() {
    let data = json!({"type": "character(3)"});
    check(
        Dialect::Postgres,
        data.clone(),
        "character(3)",
        "character varying(50)",
    );

    let (_tmp, dir) = pulled(Dialect::Postgres, data);
    snapshot(&dir, Some("v1")).unwrap();
    widen(&dir);
    let report = generate_alter(AlterRequest {
        project_dir: &dir,
        from: None,
        to: None,
        renames: &[],
        name: Some("widen"),
    })
    .unwrap();
    assert_eq!(report.steps, 1, "{:?}", report.diagnostics);
    let script = std::fs::read_to_string(report.script_file).unwrap();
    assert!(
        script.contains(r#"ALTER COLUMN "code" TYPE character varying(50)"#),
        "{script}"
    );
}

#[test]
fn mysql_ddl_follows_the_new_type() {
    check(
        Dialect::Mysql,
        json!({"type": "char(3)"}),
        "char(3)",
        "varchar(50)",
    );
}

#[test]
fn mssql_ddl_follows_the_new_type() {
    check(
        Dialect::Mssql,
        json!({"type": "nchar(3)"}),
        "nchar(3)",
        "nvarchar(50)",
    );
}

#[test]
fn sqlite_ddl_follows_the_new_type() {
    check(
        Dialect::Sqlite,
        json!({"type": "CHAR(3)", "affinity": "text"}),
        "CHAR(3)",
        "VARCHAR(50)",
    );
}
