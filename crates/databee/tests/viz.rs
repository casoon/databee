//! `visualize erd`, `generate dbml` and `import dbml` as black boxes; no database needed.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::path::Path;
use std::process::{Command, Output};

use databee_viz::{Layout, Position};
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

fn init(root: &Path) -> String {
    let dir = root.join("p").to_str().unwrap().to_owned();
    assert!(
        databee(&["--project", &dir, "init", "--name", "orders"])
            .status
            .success()
    );
    dir
}

/// A project directory holding the shared fixture model.
fn fixture_project(root: &Path) -> String {
    let dir = init(root);
    let (project, _) = fixture::project();
    databee_core::project::save(Path::new(&dir), &project).unwrap();
    dir
}

#[test]
fn erd_defaults_to_mermaid_on_stdout() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let out = databee(&["--project", &dir, "visualize", "erd"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let erd = text(&out.stdout);
    assert!(erd.starts_with("erDiagram\n"), "{erd}");
    assert!(
        erd.contains("customer ||--o{ order : \"order_customer_id_fkey\""),
        "{erd}"
    );
    assert!(erd.contains("bigint id PK"), "{erd}");
}

#[test]
fn erd_dot_uses_the_layout_and_writes_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let (project, _) = fixture::project();
    let mut layout = Layout::default();
    layout
        .entities
        .insert(project.entities[0].id, Position { x: 5.0, y: 7.5 });
    databee_core::layout::save_layout(Path::new(&dir), &layout, &project).unwrap();

    let file = tmp.path().join("erd.dot");
    let out = databee(&[
        "--project",
        &dir,
        "visualize",
        "erd",
        "--format",
        "dot",
        "--output",
        file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).starts_with("Wrote dot diagram to"));
    let dot = std::fs::read_to_string(&file).unwrap();
    assert!(dot.starts_with("digraph \"orders\" {"), "{dot}");
    assert!(dot.contains("pos=\"5,7.5!\""), "{dot}");
}

#[test]
fn erd_schema_filter_and_json() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let out = databee(&[
        "--project",
        &dir,
        "--json",
        "visualize",
        "erd",
        "--schema",
        "other",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["format"], "mermaid");
    assert_eq!(json["erd"], "erDiagram\n");

    let out = databee(&["--project", &dir, "visualize", "erd", "--format", "svg"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn erd_without_a_project_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_str().unwrap();
    let out = databee(&["--project", dir, "visualize", "erd"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("databee init"));
}

#[test]
fn dbml_exports_and_imports_into_an_empty_project() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let out = databee(&["--project", &dir, "generate", "dbml"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let dbml = text(&out.stdout);
    assert!(dbml.contains("Table customer {"), "{dbml}");
    assert!(dbml.contains("Ref: order.customer_id > customer.id [delete: restrict]"));

    let file = tmp.path().join("orders.dbml");
    let out = databee(&[
        "--project",
        &dir,
        "generate",
        "dbml",
        "--output",
        file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), dbml);

    // Importing into a project that already has a model is refused.
    let out = databee(&["--project", &dir, "import", "dbml", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("not empty"),
        "{}",
        text(&out.stderr)
    );

    // Importing into a fresh project reproduces the model.
    let fresh = tmp.path().join("fresh").to_str().unwrap().to_owned();
    assert!(
        databee(&["--project", &fresh, "init", "--name", "copy"])
            .status
            .success()
    );
    let out = databee(&[
        "--project",
        &fresh,
        "import",
        "dbml",
        file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("Imported 1 namespace, 2 entities"),
        "{}",
        text(&out.stdout)
    );
    let again = databee(&["--project", &fresh, "generate", "dbml"]);
    let again = text(&again.stdout);
    // Only the project name differs (the manifest keeps its own).
    assert_eq!(again.replace("Project copy", "Project orders"), dbml,);
}

#[test]
fn import_reports_warnings_with_the_line_and_errors_save_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = init(tmp.path());
    let file = tmp.path().join("a.dbml");
    std::fs::write(
        &file,
        "Table a {\n  id int [pk]\n}\n\nTableGroup g {\n  a\n}\n",
    )
    .unwrap();
    let out = databee(&["--project", &dir, "import", "dbml", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("warning DB-DBML-001: line 5:"), "{stdout}");
    assert!(Path::new(&dir).join("schema/public/a.json").is_file());

    let dir2 = tmp.path().join("p2").to_str().unwrap().to_owned();
    assert!(databee(&["--project", &dir2, "init"]).status.success());
    std::fs::write(&file, "Table a {\n  id int [pk\n}\n").unwrap();
    let out = databee(&["--project", &dir2, "import", "dbml", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stdout).contains("DB-DBML-002: line 3, column 1"),
        "{}",
        text(&out.stdout)
    );
    assert!(!Path::new(&dir2).join("schema/public").exists());
}

#[test]
fn generate_dbml_reports_losses_on_stderr_and_in_json() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = init(tmp.path());
    let (mut project, _) = fixture::project();
    project.entities[1].indexes[0].predicate = Some(databee_model::Expr::new("customer_id > 0"));
    databee_core::project::save(Path::new(&dir), &project).unwrap();
    let out = databee(&["--project", &dir, "generate", "dbml"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        text(&out.stderr).contains("warning DB-DBML-004"),
        "{}",
        text(&out.stderr)
    );
    assert!(!text(&out.stdout).contains("DB-DBML-004"));
    let out = databee(&["--project", &dir, "--json", "generate", "dbml"]);
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["diagnostics"][0]["rule_id"], "DB-DBML-004");
    assert_eq!(json["ok"], true);
}
