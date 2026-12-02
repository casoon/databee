//! `databee transform` and `databee analyze` as a black box; needs no database.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn fixture(name: &str) -> String {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    path.to_str().unwrap().to_owned()
}

const COMPLETE: &str = r#"
[defaults]
tinyint1 = "smallint"
enum_strategy = "text"
set_strategy = "text"
bigint_unsigned = "numeric20"
zero_date = "error"
case_insensitive_unique = "ignore"
prefix_index = "full"
fulltext = "drop"
spatial = "text"
"#;

#[test]
fn open_decisions_exit_with_1_and_name_the_decision() {
    let tmp = tempfile::tempdir().unwrap();
    let into = tmp.path().join("pg");
    let into = into.to_str().unwrap();
    let out = databee(&[
        "--project",
        &fixture("shop_mysql_model"),
        "transform",
        "--to",
        "postgres",
        "--into",
        into,
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["status"], "incomplete");
    assert_eq!(body["target_dialect"], "postgres");
    let diags = body["diagnostics"].as_array().unwrap();
    let open = diags
        .iter()
        .find(|d| d["rule_id"] == "DB-TRF-012" && d["severity"] == "error")
        .expect("the case-insensitive unique key is open");
    assert!(
        open["message"]
            .as_str()
            .unwrap()
            .contains("uq_customer_email")
    );
    assert!(
        open["rationale"]
            .as_str()
            .unwrap()
            .contains("case_insensitive_unique")
    );
    assert!(Path::new(into).join("project.toml").is_file());

    // Text mode: the summary first, then the findings.
    let again = databee(&[
        "--project",
        &fixture("shop_mysql_model"),
        "transform",
        "--to",
        "postgres",
        "--into",
        into,
    ]);
    assert_eq!(again.status.code(), Some(1));
    let out = text(&again.stdout);
    assert!(out.contains("incomplete"), "{out}");
    assert!(out.contains("error DB-TRF-012"), "{out}");
}

#[test]
fn a_complete_mapping_exits_with_0_and_a_second_run_overwrites() {
    let tmp = tempfile::tempdir().unwrap();
    let mapping = tmp.path().join("m.toml");
    std::fs::write(&mapping, COMPLETE).unwrap();
    let into = tmp.path().join("pg");
    let into = into.to_str().unwrap();
    for _ in 0..2 {
        let out = databee(&[
            "--project",
            &fixture("shop_mysql_model"),
            "transform",
            "--to",
            "postgres",
            "--into",
            into,
            "--mapping",
            mapping.to_str().unwrap(),
        ]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
        assert!(text(&out.stdout).contains("complete"));
    }
    // The result is a project of its own.
    let out = databee(&["--project", into, "validate"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    let out = databee(&["--project", into, "generate", "ddl"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("CREATE TABLE"));
}

#[test]
fn transform_refuses_a_foreign_directory_and_bad_input() {
    let tmp = tempfile::tempdir().unwrap();
    let occupied = tmp.path().join("occupied");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("keep.txt"), "x").unwrap();
    let out = databee(&[
        "--project",
        &fixture("shop_mysql_model"),
        "transform",
        "--to",
        "postgres",
        "--into",
        occupied.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("not empty"),
        "{}",
        text(&out.stderr)
    );
    assert!(occupied.join("keep.txt").is_file());

    let out = databee(&[
        "--project",
        &fixture("shop_mysql_model"),
        "transform",
        "--to",
        "mysql",
        "--into",
        tmp.path().join("x").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let out = databee(&[
        "--project",
        &fixture("shop_mysql_model"),
        "transform",
        "--to",
        "postgres",
        "--into",
        tmp.path().join("y").to_str().unwrap(),
        "--mapping",
        "/does/not/exist.toml",
    ]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn compatibility_reports_without_writing() {
    let out = databee(&[
        "--project",
        &fixture("shop_sqlite_model"),
        "analyze",
        "compatibility",
        "--to",
        "postgres",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(body["source_dialect"], "sqlite");
    assert!(body["conversions"].as_array().unwrap().len() > 30);
    assert!(body["counts"]["manual"].as_u64().unwrap() > 0);
}

#[test]
fn fit_scores_five_dialects() {
    let out = databee(&[
        "--project",
        &fixture("neutral_model"),
        "analyze",
        "fit",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(body["recommendation"], "postgres");
    assert_eq!(body["targets"].as_array().unwrap().len(), 5);
    let out = databee(&["--project", &fixture("neutral_model"), "analyze", "fit"]);
    let out = text(&out.stdout);
    assert!(out.contains("postgres: 98 (excellent)"), "{out}");
    assert!(out.contains("array columns"), "{out}");
}

#[test]
fn relationships_become_documents_by_decision_and_the_result_has_a_script() {
    let tmp = tempfile::tempdir().unwrap();
    let into = tmp.path().join("docs");
    let into = into.to_str().unwrap();
    let orders = fixture("orders_pg_model");
    let out = databee(&[
        "--project",
        &orders,
        "transform",
        "--to",
        "mongodb",
        "--into",
        into,
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(body["status"], "incomplete");
    let first = body["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["rule_id"] == "DB-TRF-032")
        .unwrap();
    let why = first["rationale"].as_str().unwrap();
    assert!(
        why.starts_with("set `relationship` to one of: embed, reference; recommended: "),
        "{why}"
    );

    let mapping = fixture("mappings/orders_pg_to_mongodb_embed.toml");
    let out = databee(&[
        "--project",
        &orders,
        "transform",
        "--to",
        "mongodb",
        "--into",
        into,
        "--mapping",
        &mapping,
        "--json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let out = databee(&["--project", into, "generate", "ddl"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let script = text(&out.stdout);
    assert!(script.contains("db.getSiblingDB(\"shop\")"), "{script}");
    assert!(script.contains("\"bsonType\": \"decimal\""), "{script}");
    assert!(
        script.contains("db.getCollection(\"products\").createIndex"),
        "{script}"
    );
    // The script of a relational project is refused until it is transformed.
    let out = databee(&[
        "--project",
        &orders,
        "generate",
        "ddl",
        "--dialect",
        "mongodb",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("DB-DDL-010") || text(&out.stderr).contains("DB-DDL-010"));
    // MongoDB to MySQL is not transformed.
    let out = databee(&[
        "--project",
        into,
        "transform",
        "--to",
        "mysql",
        "--into",
        &format!("{into}-my"),
    ]);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        text(&out.stderr).contains("PostgreSQL only"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn the_fit_of_a_collection_model_names_the_document_features() {
    let out = databee(&[
        "--project",
        &fixture("shop_mongodb_model"),
        "analyze",
        "fit",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = text(&out.stdout);
    assert!(out.contains("recommended mongodb"), "{out}");
    assert!(out.contains("nested fields"), "{out}");
    assert!(out.contains("union fields"), "{out}");
}

#[test]
fn a_sqlserver_model_is_transformed_into_postgres_only() {
    let tmp = tempfile::tempdir().unwrap();
    let into = tmp.path().join("pg");
    let into = into.to_str().unwrap();
    let project = fixture("shop_mssql_model");
    let mapping = fixture("mappings/shop_mssql_to_postgres.toml");
    let out = databee(&[
        "--project",
        &project,
        "transform",
        "--to",
        "postgres",
        "--into",
        into,
        "--mapping",
        &mapping,
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(body["status"], "complete");
    assert_eq!(body["source_dialect"], "mssql");
    assert!(Path::new(into).join("transform/data-rules.json").is_file());

    // Open decisions: the compatibility report names the columns and the objects.
    let out = databee(&[
        "--project",
        &project,
        "analyze",
        "compatibility",
        "--to",
        "postgres",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    let conversions = body["conversions"].as_array().unwrap();
    let has = |code: &str, object: &str, class: &str| {
        conversions
            .iter()
            .any(|c| c["code"] == code && c["object"] == object && c["class"] == class)
    };
    assert!(has("DB-TRF-039", "shop.all_types.c_hierarchyid", "manual"));
    assert!(has("DB-TRF-039", "shop.setting.value", "manual"));
    assert!(has("DB-TRF-021", "shop.usp_recent_orders", "unsupported"));
    assert!(has(
        "DB-TRF-021",
        "shop.order.tr_order_touch",
        "unsupported"
    ));

    // SQL Server is no target, and a SQL Server model goes nowhere but PostgreSQL.
    for to in ["mssql", "mysql", "sqlite"] {
        let out = databee(&[
            "--project",
            &project,
            "transform",
            "--to",
            to,
            "--into",
            into,
        ]);
        assert_ne!(out.status.code(), Some(0), "{to}");
        let err = text(&out.stderr);
        assert!(
            err.contains("not a target") || err.contains("into PostgreSQL only"),
            "{to}: {err}"
        );
    }
    let out = databee(&[
        "--project",
        &fixture("neutral_model"),
        "transform",
        "--to",
        "mssql",
        "--into",
        into,
    ]);
    assert_ne!(out.status.code(), Some(0));
    assert!(text(&out.stderr).contains("not a target"));

    // The fit has SQL Server as its fifth column.
    let out = databee(&["--project", &project, "analyze", "fit", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert!(
        body["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["dialect"] == "mssql")
    );
}
