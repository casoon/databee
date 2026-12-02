//! `databee migrate` as a black box: the refusals need no database; the whole way from a
//! SQLite file into PostgreSQL needs `DATABEE_TEST_PG_URL` (or `DATABEE_TEST_CROSS_PG_URL`).

#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

fn databee(project: &Path, config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .env("DATABEE_CONFIG_DIR", config)
        .args(["--project", project.to_str().unwrap()])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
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

/// A transformed project of the `shop` fixture with a plan `x` written to `migrations/`.
fn project_with_plan(root: &Path) -> PathBuf {
    let mapping = root.join("mapping.toml");
    std::fs::write(&mapping, COMPLETE).unwrap();
    let into = root.join("pg");
    let out = Command::new(env!("CARGO_BIN_EXE_databee"))
        .args(["--project", fixture("shop_mysql_model").to_str().unwrap()])
        .args([
            "transform",
            "--to",
            "postgres",
            "--into",
            into.to_str().unwrap(),
        ])
        .args(["--mapping", mapping.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let target = databee_core::project::open(&into).unwrap().project;
    let rules: databee_migrate::StoredRules = serde_json::from_str(
        &std::fs::read_to_string(into.join("transform/data-rules.json")).unwrap(),
    )
    .unwrap();
    let plan = databee_migrate::build(databee_migrate::BuildInput {
        name: "x",
        target: &target,
        rules: &rules,
        source_dialect: databee_model::Dialect::Mysql,
        source_project: "shop",
        source_revision: "r",
        target_revision: "r",
        batch_size: 10,
    });
    std::fs::create_dir_all(into.join("migrations")).unwrap();
    std::fs::write(
        into.join("migrations/x.json"),
        serde_json::to_string_pretty(&plan).unwrap(),
    )
    .unwrap();
    into
}

#[test]
fn preview_shows_the_steps_and_nothing_can_approve_without_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let project = project_with_plan(tmp.path());

    let out = databee(&project, &config, &["migrate", "preview", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("not approved"), "{shown}");
    assert!(shown.contains("Copy shop.customer"), "{shown}");
    assert!(shown.contains("NOT VALID"), "{shown}");
    assert!(shown.contains("must not change"), "{shown}");
    let json = databee(&project, &config, &["--json", "migrate", "preview", "x"]);
    let json: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(json["approved"], false);
    assert_eq!(json["batch_size"], 10);

    let out = databee(&project, &config, &["migrate", "approve", "x"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("interactive terminal"),
        "{}",
        text(&out.stderr)
    );
    let out = databee(&project, &config, &["migrate", "approve", "x", "--yes"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(!config.join("approvals").exists());

    // Without an approval `execute` and `resume` stop before they connect anywhere.
    for verb in ["execute", "resume"] {
        let out = databee(
            &project,
            &config,
            &[
                "migrate",
                verb,
                "x",
                "--from",
                "mysql://nobody@127.0.0.1:1/none",
                "--to",
                "postgres://nobody@127.0.0.1:1/none",
            ],
        );
        assert_eq!(out.status.code(), Some(2));
        let err = text(&out.stderr);
        assert!(err.contains("not approved"), "{err}");
        assert!(!err.contains("connection"), "{err}");
    }
    let out = databee(&project, &config, &["migrate", "preview", "missing"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn sqlite_to_postgres_through_the_commands() {
    let Some(target) = futures_block(pg::TestDb::create_for_cross("cli migrate")) else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let db = tmp.path().join("small.db");
    let url = format!("sqlite:{}", db.display());
    let sql = "CREATE TABLE customer (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);
               CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customer (id));
               INSERT INTO customer VALUES (1, 'Ann'), (2, 'Bob');
               INSERT INTO orders VALUES (1, 1), (2, 2), (3, 2);";
    futures_block(async {
        use sqlx::{AssertSqlSafe, Connection};
        let options: sqlx::sqlite::SqliteConnectOptions = url.parse().unwrap();
        let mut conn = sqlx::SqliteConnection::connect_with(&options.create_if_missing(true))
            .await
            .unwrap();
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&mut conn)
            .await
            .unwrap();
    });
    let source = tmp.path().join("source");
    for args in [
        vec!["init", "--dialect", "sqlite", "--name", "small"],
        vec!["pull", "--url", url.as_str()],
    ] {
        let out = databee(&source, &config, &args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    let project = tmp.path().join("pg");
    let out = databee(
        &source,
        &config,
        &[
            "transform",
            "--to",
            "postgres",
            "--into",
            project.to_str().unwrap(),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );

    let out = databee(
        &project,
        &config,
        &[
            "--json",
            "migrate",
            "plan",
            "--from",
            &url,
            "--to",
            &target.url,
            "--name",
            "m",
            "--batch-size",
            "2",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let planned: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(planned["tables"], 2);

    let out = databee(
        &project,
        &config,
        &["--json", "migrate", "preview", "m", "--from", &url],
    );
    let preview: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(preview["total_rows"], 5);

    // A human approves; here the library does what the terminal would.
    databee_core::migrate_approve(&project, &config, "m", &mut |_| true).unwrap();
    let out = databee(
        &project,
        &config,
        &[
            "--json",
            "migrate",
            "execute",
            "m",
            "--from",
            &url,
            "--to",
            &target.url,
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let run: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(run["status"], "complete");
    assert_eq!(run["rows_written"], 5);

    let out = databee(
        &project,
        &config,
        &[
            "--json",
            "migrate",
            "verify",
            "m",
            "--from",
            &url,
            "--to",
            &target.url,
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let verified: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["foreign_keys_valid"], 1);
    let text_out = databee(
        &project,
        &config,
        &[
            "migrate",
            "verify",
            "m",
            "--from",
            &url,
            "--to",
            &target.url,
        ],
    );
    assert!(text(&text_out.stdout).contains("source and target match"));
}

fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}
