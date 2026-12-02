//! `databee` against MongoDB: init, pull with sampling options, export, refusals (needs
//! `DATABEE_TEST_MONGODB_URL`).

#[path = "../../../tests/common/mongo.rs"]
mod mongo;

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn databee(config: &Path, project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env("DATABEE_CONFIG_DIR", config)
        .env_remove("DATABASE_URL")
        .arg("--project")
        .arg(project)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

#[tokio::test]
async fn pull_samples_and_export_writes_ndjson() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let tmp = tempfile::tempdir().unwrap();
    let (project, config) = (tmp.path().join("p"), tmp.path().join("config"));

    let out = databee(&config, &project, &["init", "--dialect", "mongodb"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // A sample of 5 documents is not the whole collection: nothing but `_id` is required.
    let out = databee(
        &config,
        &project,
        &[
            "--json",
            "pull",
            "--url",
            &db.url,
            "--sample-size",
            "5",
            "--sample-mode",
            "first",
        ],
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let body: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert!(
        body["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["rule_id"] == "DB-INT-005"),
        "{body}"
    );
    let customers = std::fs::read_dir(project.join("schema").join(&db.name))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap() == "customers.json")
        .unwrap();
    let customers: Value = serde_json::from_slice(&std::fs::read(customers).unwrap()).unwrap();
    let required: Vec<&str> = customers["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f.get("optional").is_none())
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(required, ["_id"]);

    // Whole collections now, and a bad sample size or mode.
    let out = databee(
        &config,
        &project,
        &["pull", "--url", &db.url, "--sample-mode", "first"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let out = databee(
        &config,
        &project,
        &["pull", "--url", &db.url, "--sample-size", "0"],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("at least 1"), "{}", stderr(&out));
    let out = databee(
        &config,
        &project,
        &["pull", "--url", &db.url, "--sample-mode", "some"],
    );
    assert!(!out.status.success());

    // Nothing relational is reported.
    for command in ["validate", "lint"] {
        let out = databee(&config, &project, &[command]);
        assert!(
            out.status.success(),
            "{command}: {}{}",
            stdout(&out),
            stderr(&out)
        );
    }

    // Export: a profile with a connection from connections.toml.
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("connections.toml"),
        format!("[connections.dev]\nurl = \"{}\"\n", db.url),
    )
    .unwrap();
    std::fs::create_dir_all(project.join("exports")).unwrap();
    std::fs::write(
        project.join("exports/docs.toml"),
        "connection = \"dev\"\n[[data]]\nentities = [\"*\"]\nformat = \"ndjson\"\n",
    )
    .unwrap();
    let output = tmp.path().join("export");
    let out = databee(
        &config,
        &project,
        &["export", "docs", "--output", output.to_str().unwrap()],
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let orders = output
        .join("data")
        .join(format!("{}.orders.ndjson", db.name));
    assert_eq!(std::fs::read_to_string(orders).unwrap().lines().count(), 6);

    // The script of the collections, the transformation and the fit.
    let out = databee(&config, &project, &["generate", "ddl"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(
        stdout(&out).contains("db.createCollection(\"orders\""),
        "{}",
        stdout(&out)
    );
    let out = databee(
        &config,
        &project,
        &["generate", "ddl", "--dialect", "postgres"],
    );
    assert!(!out.status.success());
    assert!(stdout(&out).contains("DB-DDL-010") || stderr(&out).contains("DB-DDL-010"));
    let out = databee(
        &config,
        &project,
        &["analyze", "compatibility", "--to", "postgres"],
    );
    // Open decisions are errors: nothing is guessed.
    assert!(!out.status.success());
    assert!(
        stdout(&out).contains("DB-TRF-027"),
        "{}{}",
        stdout(&out),
        stderr(&out)
    );
    let out = databee(
        &config,
        &project,
        &["analyze", "compatibility", "--to", "mysql"],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("PostgreSQL only"), "{}", stderr(&out));
    let out = databee(&config, &project, &["analyze", "fit"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("mongodb"), "{}", stdout(&out));
}
