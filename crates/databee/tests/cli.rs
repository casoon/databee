//! Black-box tests of the `databee` binary.

#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn databee(config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env("DATABEE_CONFIG_DIR", config)
        .env_remove("DATABASE_URL")
        .args(args)
        .output()
        .unwrap()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_str(&stdout(out)).unwrap_or_else(|e| panic!("{e}: {}", stdout(out)))
}

#[test]
fn init_and_inspect_an_empty_project() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let project = project.to_str().unwrap();
    let out = databee(
        tmp.path(),
        &["--project", project, "init", "--name", "demo"],
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("Created project `demo`"));

    let out = databee(tmp.path(), &["--project", project, "init"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("already exists"), "{}", stderr(&out));

    let out = databee(tmp.path(), &["--project", project, "--json", "inspect"]);
    assert_eq!(code(&out), 0);
    let v = json(&out);
    assert_eq!(v["ok"], true);
    assert_eq!(v["project"], "demo");
    assert_eq!(v["summary"]["entities"], 0);
    assert_eq!(v["diagnostics"], serde_json::json!([]));
}

#[test]
fn inspect_with_model_errors_exits_1() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let p = project.to_str().unwrap();
    assert_eq!(code(&databee(tmp.path(), &["--project", p, "init"])), 0);
    std::fs::create_dir_all(project.join("schema/public")).unwrap();
    std::fs::write(project.join("schema/public/broken.json"), "{ not json").unwrap();
    let out = databee(tmp.path(), &["--project", p, "--json", "inspect"]);
    assert_eq!(code(&out), 1);
    let v = json(&out);
    assert_eq!(v["ok"], false);
    assert_eq!(v["diagnostics"][0]["rule_id"], "DB-FMT-003");
}

#[test]
fn operating_errors_exit_2() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("none");
    let out = databee(tmp.path(), &["--project", p.to_str().unwrap(), "inspect"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("databee init"));
    let out = databee(
        tmp.path(),
        &["--project", p.to_str().unwrap(), "--json", "inspect"],
    );
    assert_eq!(code(&out), 2);
    assert_eq!(json(&out)["ok"], false);
    // clap usage errors also exit with 2.
    assert_eq!(code(&databee(tmp.path(), &["frobnicate"])), 2);
}

#[test]
fn pull_without_any_connection_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("p");
    let p = p.to_str().unwrap();
    assert_eq!(code(&databee(tmp.path(), &["--project", p, "init"])), 0);
    let out = databee(tmp.path(), &["--project", p, "pull"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("DATABASE_URL"), "{}", stderr(&out));
}

#[test]
fn connection_list_never_shows_passwords() {
    let tmp = tempfile::tempdir().unwrap();
    let out = databee(tmp.path(), &["connection", "list"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("No connections configured"));

    std::fs::write(
        tmp.path().join("connections.toml"),
        "[connections.a]\ndialect = \"postgres\"\nurl = \"postgres://me:urlsecret@db.example/app\"\n\n\
         [connections.b]\ndialect = \"postgres\"\nurl = \"postgres://me@db.example/app\"\npassword = \"env:B_PASSWORD\"\n\n\
         [connections.c]\ndialect = \"postgres\"\nurl = \"postgres://me@db.example/app\"\npassword = \"keychain:db\"\n",
    )
    .unwrap();
    for args in [
        &["connection", "list"][..],
        &["--json", "connection", "list"][..],
    ] {
        let out = databee(tmp.path(), args);
        assert_eq!(code(&out), 0, "{}", stderr(&out));
        let text = stdout(&out);
        assert!(!text.contains("urlsecret"), "{text}");
        assert!(text.contains("postgres://me:***@db.example/app"), "{text}");
        assert!(text.contains("env:B_PASSWORD"));
    }

    let out = databee(tmp.path(), &["connection", "test", "c"]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("not yet supported"),
        "{}",
        stderr(&out)
    );
    let out = databee(tmp.path(), &["connection", "test", "nope"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("unknown connection"));
    // A failing connection does not leak the URL password.
    let out = databee(tmp.path(), &["connection", "test", "a"]);
    assert_eq!(code(&out), 2);
    assert!(!stderr(&out).contains("urlsecret"), "{}", stderr(&out));
}

#[tokio::test]
async fn init_pull_inspect_roundtrip_with_connection_profile() {
    let Some(db) = pg::TestDb::create("init_pull_inspect_roundtrip_with_connection_profile").await
    else {
        return;
    };
    db.load_fixture().await;
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let p = project.to_str().unwrap();
    std::fs::write(
        tmp.path().join("connections.toml"),
        format!(
            "[connections.local]\ndialect = \"postgres\"\nurl = \"{}\"\n",
            db.url
        ),
    )
    .unwrap();

    assert_eq!(code(&databee(tmp.path(), &["--project", p, "init"])), 0);
    let out = databee(tmp.path(), &["connection", "test", "local"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("PostgreSQL"));

    let out = databee(
        tmp.path(),
        &["--project", p, "--json", "pull", "--connection", "local"],
    );
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let v = json(&out);
    assert_eq!(v["ok"], true);
    assert_eq!(v["summary"]["entities"], 2);
    assert_eq!(v["connection"], "local");
    let rules: Vec<_> = v["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["rule_id"].as_str().unwrap())
        .collect();
    assert!(rules.contains(&"DB-INT-001"));

    // Text output and --url, schema filter.
    let out = databee(
        tmp.path(),
        &[
            "--project",
            p,
            "pull",
            "--url",
            &db.url,
            "--schema",
            "public",
        ],
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("2 entities"));
    assert!(stdout(&out).contains("DB-INT-001"));
    let out = databee(
        tmp.path(),
        &[
            "--project",
            p,
            "pull",
            "--url",
            &db.url,
            "--schema",
            "missing",
        ],
    );
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("namespace `missing`"));

    let out = databee(tmp.path(), &["--project", p, "inspect"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("entities:    2"), "{}", stdout(&out));
}

#[test]
fn studio_reports_clearly_when_the_app_is_not_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let out = databee(
        tmp.path(),
        &["--project", project.to_str().unwrap(), "init"],
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let empty = tmp.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_databee"))
        .env("PATH", &empty)
        .env("DATABEE_STUDIO_APP_DIRS", &empty)
        .arg("studio")
        .arg(&project)
        .output()
        .unwrap();
    assert_eq!(code(&out), 2);
    let err = stderr(&out);
    assert!(err.contains("databee studio is not installed"), "{err}");
    assert!(err.contains("databee-studio"), "{err}");
}

#[test]
fn studio_needs_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    let out = databee(tmp.path(), &["studio", tmp.path().to_str().unwrap()]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("no databee project"),
        "{}",
        stderr(&out)
    );
}
