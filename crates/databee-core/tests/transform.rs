//! `transform` and `analyze` through the core: the files written, the status, the refusals,
//! and (with MySQL/MariaDB and PostgreSQL servers) the whole way from a pulled MySQL schema
//! to an empty PostgreSQL database.

#[path = "../../../tests/common/mysql.rs"]
mod mysql;
#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::path::{Path, PathBuf};

use databee_core::{
    PullRequest, analyze_compatibility, analyze_fit, generate_ddl, init_with_dialect, pull,
    transform_confined, transform_project,
};
use databee_model::Dialect;
use databee_transform::Status;
use sqlx::{AssertSqlSafe, Connection, Executor};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// A copy of a fixture project, so the test can add a mapping to it.
fn copy_project(name: &str, to: &Path) {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            if path.is_dir() {
                copy(&path, &target);
            } else {
                std::fs::copy(&path, &target).unwrap();
            }
        }
    }
    copy(&fixture(name), to);
}

const COMPLETE: &str = r#"
[defaults]
tinyint1 = "bool"
enum_strategy = "pg_enum"
set_strategy = "text_array"
bigint_unsigned = "bigint"
zero_date = "null"
case_insensitive_unique = "lower_index"
prefix_index = "full"
fulltext = "tsvector"
spatial = "text"
"#;

#[test]
fn open_decisions_are_written_and_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let into = tmp.path().join("pg");
    let report = transform_project(&fixture("shop_mysql_model"), "postgres", &into, None).unwrap();
    assert_eq!(report.status, Status::Incomplete);
    assert!(report.counts.manual > 0);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-TRF-012" && d.severity == databee_model::Severity::Error)
    );
    for file in [
        "project.toml",
        "transform/report.json",
        "transform/data-rules.json",
        "mappings/mysql-to-postgres.toml",
        ".databee/schemas/mapping.schema.json",
    ] {
        assert!(into.join(file).is_file(), "{file}");
    }
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(into.join("transform/report.json")).unwrap())
            .unwrap();
    assert_eq!(stored["status"], "incomplete");
    // The model is there and valid, with the placeholders.
    let loaded = databee_core::project::open(&into).unwrap();
    assert!(loaded.diagnostics.iter().all(|d| !d.is_error()));
    assert_eq!(loaded.project.dialect, Dialect::Postgres);
}

#[test]
fn mapping_in_the_project_is_found_and_completes_the_transformation() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src");
    copy_project("shop_mysql_model", &source);
    std::fs::create_dir_all(source.join("mappings")).unwrap();
    std::fs::write(source.join("mappings/mysql-to-postgres.toml"), COMPLETE).unwrap();
    let into = tmp.path().join("pg");
    let report = transform_project(&source, "postgres", &into, None).unwrap();
    assert_eq!(report.status, Status::Complete, "{:?}", report.diagnostics);
    assert_eq!(report.counts.manual, 0);
    assert!(report.mapping.is_some());
    // The effective mapping travels with the target project.
    let stored = std::fs::read_to_string(into.join("mappings/mysql-to-postgres.toml")).unwrap();
    assert!(stored.contains("enum_strategy = \"pg_enum\""));
    let ddl = generate_ddl(&into).unwrap();
    assert!(ddl.sql.contains("CREATE TYPE"));
    assert!(!ddl.diagnostics.iter().any(|d| d.is_error()));
}

#[test]
fn compatibility_report_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src");
    copy_project("shop_mysql_model", &source);
    let before = std::fs::read_dir(&source).unwrap().count();
    let report = analyze_compatibility(&source, "postgres", None).unwrap();
    assert_eq!(report.status, Status::Incomplete);
    assert!(report.conversions.iter().any(|c| c.code == "DB-TRF-012"));
    assert_eq!(std::fs::read_dir(&source).unwrap().count(), before);
}

/// The compatibility report of a SQL Server project names what does not move: native columns
/// with their open decision and objects the model only knows as gaps.
#[test]
fn sqlserver_compatibility_report_lists_what_cannot_be_transferred() {
    let r = analyze_compatibility(&fixture("shop_mssql_model"), "postgres", None).unwrap();
    assert_eq!(r.source_dialect, Dialect::Mssql);
    assert_eq!(r.status, Status::Incomplete);
    let find = |code: &str, object: &str| {
        r.conversions
            .iter()
            .find(|c| c.code == code && c.object == object)
            .unwrap_or_else(|| panic!("{code} {object}"))
    };
    for (code, object, class) in [
        ("DB-TRF-039", "shop.category.node", "manual"),
        ("DB-TRF-039", "shop.setting.value", "manual"),
        ("DB-TRF-021", "shop.usp_recent_orders", "unsupported"),
        ("DB-TRF-021", "shop.order.tr_order_touch", "unsupported"),
    ] {
        let c = find(code, object);
        assert_eq!(c.class.as_str(), class, "{object}");
        assert!(!c.message.is_empty());
    }
    assert!(
        r.diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-TRF-021" && d.message.contains("procedure"))
    );
    // The mapping of the fixtures completes it; the gaps stay as warnings.
    let mapping = fixture("mappings/shop_mssql_to_postgres.toml");
    let r =
        analyze_compatibility(&fixture("shop_mssql_model"), "postgres", Some(&mapping)).unwrap();
    assert_eq!(r.status, Status::Complete);
    assert!(r.counts.unsupported >= 10);
    // No other target, and SQL Server is no target.
    for to in ["mysql", "sqlite", "mssql"] {
        assert!(analyze_compatibility(&fixture("shop_mssql_model"), to, None).is_err());
    }
}

#[test]
fn sqlserver_transform_writes_the_project_the_migration_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let into = tmp.path().join("pg");
    let mapping = fixture("mappings/shop_mssql_to_postgres.toml");
    let report = transform_project(
        &fixture("shop_mssql_model"),
        "postgres",
        &into,
        Some(&mapping),
    )
    .unwrap();
    assert_eq!(report.status, Status::Complete);
    for file in [
        "project.toml",
        "transform/report.json",
        "transform/data-rules.json",
        "mappings/mssql-to-postgres.toml",
    ] {
        assert!(into.join(file).is_file(), "{file}");
    }
    let ddl = generate_ddl(&into).unwrap();
    assert_eq!(ddl.dialect, Dialect::Postgres);
    assert!(
        ddl.sql
            .contains("GENERATED BY DEFAULT AS IDENTITY (START WITH 1000 INCREMENT BY 5)")
    );
}

#[test]
fn transform_refuses_a_directory_it_did_not_create() {
    let tmp = tempfile::tempdir().unwrap();
    let into = tmp.path().join("other");
    std::fs::create_dir_all(&into).unwrap();
    std::fs::write(into.join("notes.txt"), "mine").unwrap();
    let err = transform_project(&fixture("shop_mysql_model"), "postgres", &into, None).unwrap_err();
    assert!(err.to_string().contains("not empty"), "{err}");
    assert!(into.join("notes.txt").is_file());
    assert!(!into.join("project.toml").exists());

    // An empty directory and an earlier result are fine.
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    transform_project(&fixture("shop_mysql_model"), "postgres", &empty, None).unwrap();
    transform_project(&fixture("shop_mysql_model"), "postgres", &empty, None).unwrap();

    // The source project itself, and the same dialect, are refused.
    let source = tmp.path().join("src");
    copy_project("shop_mysql_model", &source);
    assert!(transform_project(&source, "postgres", &source, None).is_err());
    let err = transform_project(&source, "mysql", &tmp.path().join("same"), None).unwrap_err();
    assert!(err.to_string().contains("already"), "{err}");
    assert!(transform_project(&source, "oracle", &tmp.path().join("x"), None).is_err());
}

#[test]
fn confined_transform_stays_below_out() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src");
    copy_project("shop_mysql_model", &source);
    let report = transform_confined(&source, "postgres", "first", None).unwrap();
    assert!(report.into.ends_with("out/transform/first"));
    assert!(source.join("out/transform/first/project.toml").is_file());
    for bad in ["../x", "a/b", "", ".hidden", "x y"] {
        assert!(
            transform_confined(&source, "postgres", bad, None).is_err(),
            "{bad}"
        );
    }
    assert!(transform_confined(&source, "postgres", "ok", Some("../evil.toml")).is_err());
    assert!(transform_confined(&source, "postgres", "ok", Some("missing.toml")).is_err());
}

#[test]
fn fit_runs_on_a_project() {
    let report = analyze_fit(&fixture("neutral_model")).unwrap();
    assert_eq!(report.targets.len(), 5);
}

/// Pulls the `shop` fixture from MySQL or MariaDB, transforms it with a complete mapping,
/// emits PostgreSQL DDL and applies it to an empty PostgreSQL database.
#[tokio::test]
async fn pulled_shop_runs_on_an_empty_postgres() {
    let servers = mysql::servers();
    if servers.is_empty() {
        return;
    }
    for (server, url) in servers {
        let Some(pg_db) =
            pg::TestDb::create_for_cross("pulled_shop_runs_on_an_empty_postgres").await
        else {
            return;
        };
        let db = mysql::TestDb::create("transform", server, &url).await;
        db.load_fixture().await;
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        init_with_dialect(&source, Some("shop"), Dialect::Mysql).unwrap();
        pull(PullRequest {
            project_dir: &source,
            config_dir: &tmp.path().join("config"),
            connection: None,
            url: Some(&db.url),
            schemas: &[],
        })
        .await
        .unwrap();

        // Without decisions the plan shows what is open.
        let open = analyze_compatibility(&source, "postgres", None).unwrap();
        assert_eq!(open.status, Status::Incomplete, "{server:?}");
        let manual: Vec<&str> = open
            .conversions
            .iter()
            .filter(|c| c.class == databee_transform::Class::Manual)
            .map(|c| c.code)
            .collect();
        for code in [
            "DB-TRF-006",
            "DB-TRF-007",
            "DB-TRF-008",
            "DB-TRF-009",
            "DB-TRF-010",
            "DB-TRF-012",
        ] {
            assert!(
                manual.contains(&code),
                "{server:?}: {code} not open in {manual:?}"
            );
        }

        let mapping = tmp.path().join("mapping.toml");
        std::fs::write(&mapping, COMPLETE).unwrap();
        let into = tmp.path().join("pg");
        let report = transform_project(&source, "postgres", &into, Some(&mapping)).unwrap();
        assert_eq!(
            report.status,
            Status::Complete,
            "{server:?}: {:?}",
            report.diagnostics
        );

        let ddl = generate_ddl(&into).unwrap();
        assert!(
            !ddl.diagnostics.iter().any(|d| d.is_error()),
            "{server:?}: {:?}",
            ddl.diagnostics
        );
        let mut conn = sqlx::PgConnection::connect(&pg_db.url).await.unwrap();
        for statement in ddl
            .sql
            .split(";\n\n")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            conn.execute(AssertSqlSafe(statement.to_owned()))
                .await
                .unwrap_or_else(|e| panic!("{server:?}: {e}\n{statement}"));
        }
    }
}
