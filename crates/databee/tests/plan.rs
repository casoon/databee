//! `snapshot`, `generate alter` and `plan` as a black box; needs no database.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

fn databee(project: &str, config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .env("DATABEE_CONFIG_DIR", config)
        .args(["--project", project])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A project with snapshot `v1` and the `order` table renamed afterwards.
fn project_with_change(root: &Path, config: &Path) -> String {
    let dir = root.join("p").to_str().unwrap().to_owned();
    let (mut model, _) = fixture::project();
    databee_core::project::save(Path::new(&dir), &model).unwrap();
    let out = databee(&dir, config, &["snapshot", "v1"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    model
        .entities
        .iter_mut()
        .find(|e| e.name == "order")
        .unwrap()
        .name = "purchase".into();
    databee_core::project::save(Path::new(&dir), &model).unwrap();
    dir
}

#[test]
fn snapshot_refuses_an_existing_name() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let dir = project_with_change(tmp.path(), &config);
    let out = databee(&dir, &config, &["snapshot", "v1"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("already exists"));
    let auto = databee(&dir, &config, &["--json", "snapshot"]);
    let json: Value = serde_json::from_slice(&auto.stdout).unwrap();
    assert_eq!(json["name"].as_str().unwrap().len(), 15);
}

#[test]
fn generate_alter_and_show() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let dir = project_with_change(tmp.path(), &config);

    let out = databee(&dir, &config, &["generate", "alter", "--name", "rename"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("plans/rename.json"), "{stdout}");
    assert!(stdout.contains("1 step: 0 destructive"), "{stdout}");
    assert!(Path::new(&dir).join("plans/rename.sql").is_file());

    let out = databee(&dir, &config, &["plan", "show", "rename"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("status: not approved"), "{shown}");
    assert!(shown.contains("RENAME TO \"purchase\""), "{shown}");
    assert!(shown.contains("lock: ACCESS EXCLUSIVE"), "{shown}");
    assert!(!shown.contains('\x1b'), "{shown}");
    let styled = databee(
        &dir,
        &config,
        &["--color", "always", "plan", "show", "rename"],
    );
    assert!(text(&styled.stdout).contains('\x1b'));

    let json = databee(&dir, &config, &["--json", "plan", "show", "rename"]);
    let json: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(json["approved"], false);
    assert_eq!(json["steps"].as_array().unwrap().len(), 1);
}

#[test]
fn approving_without_a_terminal_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let dir = project_with_change(tmp.path(), &config);
    databee(&dir, &config, &["generate", "alter", "--name", "rename"]);

    let out = databee(&dir, &config, &["plan", "approve", "rename"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("interactive terminal"),
        "{}",
        text(&out.stderr)
    );
    assert!(!config.join("approvals").exists());

    // Even with the confirmation on stdin: no terminal, no approval.
    let mut child = Command::new(env!("CARGO_BIN_EXE_databee"))
        .env("DATABEE_CONFIG_DIR", &config)
        .args(["--project", &dir, "plan", "approve", "rename"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let _ = child.stdin.take().unwrap().write_all(b"yes\n");
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!config.join("approvals").exists());

    // There is no flag that skips the question.
    let out = databee(&dir, &config, &["plan", "approve", "rename", "--yes"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("--yes"));
    assert!(!config.join("approvals").exists());
}

#[test]
fn apply_without_an_approval_stops_before_connecting() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let dir = project_with_change(tmp.path(), &config);
    databee(&dir, &config, &["generate", "alter", "--name", "rename"]);
    let out = databee(
        &dir,
        &config,
        &[
            "plan",
            "apply",
            "rename",
            "--url",
            "postgres://nobody@127.0.0.1:1/none",
        ],
    );
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(err.contains("not approved"), "{err}");
    assert!(!err.contains("connection"), "{err}");
}
