//! `databee generate ddl` as a black box; needs no database.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::path::Path;
use std::process::{Command, Output};

use databee_model::Extensions;
use serde_json::Value;

fn databee(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A project directory holding the shared fixture model.
fn project_dir(root: &Path, break_email_type: bool) -> String {
    let dir = root.join("p").to_str().unwrap().to_owned();
    assert!(
        databee(&["--project", &dir, "init", "--name", "orders"])
            .status
            .success()
    );
    let (mut project, _) = fixture::project();
    if break_email_type {
        let customer = project
            .entities
            .iter_mut()
            .find(|e| e.name == "customer")
            .unwrap();
        customer.fields[1].extensions = Extensions::default();
    }
    databee_core::project::save(Path::new(&dir), &project).unwrap();
    dir
}

#[test]
fn prints_the_script_to_stdout_and_diagnostics_to_stderr() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), false);
    let out = databee(&["--project", &dir, "generate", "ddl"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let sql = text(&out.stdout);
    assert!(
        sql.starts_with("CREATE TYPE \"public\".\"order_status\" AS ENUM"),
        "{sql}"
    );
    assert!(sql.contains("CREATE TABLE \"public\".\"order\" ("));
    assert!(sql.ends_with(";\n"));
    assert!(!sql.contains("DB-DDL-003"));
    assert!(
        text(&out.stderr).contains("warning DB-DDL-003"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn writes_to_a_file_with_output() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), false);
    let stdout = databee(&["--project", &dir, "generate", "ddl"]).stdout;
    let file = tmp.path().join("schema.sql");
    let out = databee(&[
        "--project",
        &dir,
        "generate",
        "ddl",
        "--output",
        file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).starts_with("Wrote 7 statements to "));
    assert_eq!(std::fs::read(&file).unwrap(), stdout);
}

#[test]
fn json_output_carries_script_and_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), false);
    let out = databee(&["--project", &dir, "--json", "generate", "ddl"]);
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["statements"], 7);
    assert!(v["sql"].as_str().unwrap().contains("CREATE TABLE"));
    assert_eq!(v["diagnostics"][0]["rule_id"], "DB-DDL-003");
    assert_eq!(v["diagnostics"][0]["severity"], "warning");
}

#[test]
fn error_diagnostics_exit_1_and_write_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), true);
    let file = tmp.path().join("schema.sql");
    let out = databee(&[
        "--project",
        &dir,
        "generate",
        "ddl",
        "--output",
        file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains("error DB-DDL-001"),
        "{}",
        text(&out.stderr)
    );
    assert!(!file.exists());

    let out = databee(&["--project", &dir, "--json", "generate", "ddl"]);
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["sql"], "");
    assert_eq!(v["diagnostics"][0]["rule_id"], "DB-DDL-001");
}

#[test]
fn missing_project_is_an_operating_error() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("none");
    let out = databee(&["--project", dir.to_str().unwrap(), "generate", "ddl"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn generate_code_writes_files_to_generated_and_reports_losses() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), false);
    let out = databee(&[
        "--project",
        &dir,
        "generate",
        "code",
        "--lang",
        "typescript",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let target = Path::new(&dir).join("generated/typescript");
    assert!(
        text(&out.stdout).contains("Wrote 1 file to"),
        "{}",
        text(&out.stdout)
    );
    let ts = std::fs::read_to_string(target.join("schema.ts")).unwrap();
    assert!(ts.contains("export const order = pgTable("), "{ts}");
    // The check constraint is reported on its object, on stderr.
    assert!(
        text(&out.stderr).contains("warning DB-GEN-002"),
        "{}",
        text(&out.stderr)
    );
    assert!(!text(&out.stdout).contains("DB-GEN-002"));
}

#[test]
fn generate_code_to_another_directory_with_json() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), false);
    let target = tmp.path().join("out");
    let out = databee(&[
        "--project",
        &dir,
        "--json",
        "generate",
        "code",
        "--lang",
        "rust",
        "--output",
        target.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["language"], "rust");
    assert_eq!(json["files"][0]["path"], "mod.rs");
    assert!(json["files"][0].get("content").is_none());
    assert!(json["diagnostics"].as_array().unwrap().is_empty());
    assert!(target.join("public.rs").is_file());
    assert!(!Path::new(&dir).join("generated").exists());
}

#[test]
fn generate_code_needs_a_valid_model_and_a_known_language() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = project_dir(tmp.path(), false);
    let out = databee(&["--project", &dir, "generate", "code", "--lang", "go"]);
    assert_eq!(out.status.code(), Some(2));

    // A broken entity file: nothing is written.
    std::fs::write(Path::new(&dir).join("schema/public/order.json"), "{").unwrap();
    let out = databee(&["--project", &dir, "generate", "code", "--lang", "python"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(!Path::new(&dir).join("generated").exists());
}
