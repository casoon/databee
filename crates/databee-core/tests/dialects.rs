//! MySQL, MariaDB and SQLite through the core: pull by URL scheme, DDL per dialect, exports.
//! MySQL and MariaDB need `DATABEE_TEST_MYSQL_URL` / `DATABEE_TEST_MARIADB_URL`; SQLite always runs.

#[path = "../../../tests/common/mysql.rs"]
mod mysql;
#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;

use std::path::{Path, PathBuf};

use databee_core::{
    ExportRequest, PullRequest, generate_ddl, generate_ddl_for, init, init_with_dialect, inspect,
    pull, run_export,
};
use databee_model::Dialect;
use sqlx::{AssertSqlSafe, Connection, Row};

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
}

fn env(profile: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("shop")).unwrap();
    std::fs::create_dir_all(dir.join("exports")).unwrap();
    std::fs::write(dir.join("exports/all.toml"), profile).unwrap();
    Env {
        _tmp: tmp,
        dir,
        config,
    }
}

async fn pull_url(env: &Env, url: &str) -> databee_core::PullReport {
    pull(PullRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        connection: None,
        url: Some(url),
        schemas: &[],
    })
    .await
    .unwrap()
}

async fn export(env: &Env, url: &str, output: &Path) -> databee_core::ExportReport {
    run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile: "all",
        connection: None,
        url: Some(url),
        output: Some(output),
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap()
}

const PROFILE: &str = r#"
[[data]]
entities = ["*"]
format = "csv"
[[data]]
entities = ["*"]
format = "ndjson"
[[data]]
entities = ["*"]
format = "sql-insert"
[[schema]]
kind = "ddl"
[[schema]]
kind = "json-schema"
[[schema]]
kind = "dictionary"
"#;

fn project_toml(env: &Env) -> String {
    std::fs::read_to_string(env.dir.join("project.toml")).unwrap()
}

#[tokio::test]
async fn sqlite_is_pulled_generated_and_exported() {
    let db = sqlite::TestDb::create("core_shop");
    db.load_fixture().await;
    db.load_data().await;
    let env = env(PROFILE);

    // The dialect comes from the URL scheme; the empty project adopts it.
    let report = pull_url(&env, &db.url).await;
    assert_eq!(report.summary.entities, 6);
    assert!(project_toml(&env).contains("dialect = \"sqlite\""));
    let again = pull_url(&env, &db.url).await;
    assert!(again.removed.is_empty());
    assert_eq!(inspect(&env.dir).unwrap().summary.entities, 6);

    // DDL in the dialect of the project; another dialect reports what it cannot carry.
    let ddl = generate_ddl(&env.dir).unwrap();
    assert_eq!(ddl.dialect, Dialect::Sqlite);
    assert!(ddl.sql.contains("CREATE TABLE \"customer\""), "{}", ddl.sql);
    assert!(ddl.sql.contains("WITHOUT ROWID"));
    assert!(ddl.sql.contains("AUTOINCREMENT"));
    let pg = generate_ddl_for(&env.dir, Some(Dialect::Postgres)).unwrap();
    assert!(pg.sql.is_empty());
    assert!(
        pg.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-001"),
        "{:?}",
        pg.diagnostics
    );
    assert!(pg.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-006"));
    let my = generate_ddl_for(&env.dir, Some(Dialect::Mysql)).unwrap();
    assert!(my.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-006"));
    assert!(
        my.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-007"),
        "{:?}",
        my.diagnostics
    );

    // Exports read through the SQLite reader.
    let out = env.dir.join("out/run");
    let r = export(&env, &db.url, &out).await;
    assert!(r.written, "{:?}", r.diagnostics);
    let ndjson = std::fs::read_to_string(out.join("data/main.customer.ndjson")).unwrap();
    let first: serde_json::Value = serde_json::from_str(ndjson.lines().next().unwrap()).unwrap();
    assert_eq!(first["id"], 1);
    assert_eq!(first["is_active"], true);
    assert_eq!(first["name"], "Ann 'Anna' Lee");
    assert_eq!(first["avatar"], "AP8Q");
    let csv = std::fs::read_to_string(out.join("data/main.customer.csv")).unwrap();
    assert!(csv.starts_with("id,email,name,is_active,"), "{csv}");
    let ddl_file = std::fs::read_to_string(out.join("schema/schema.sql")).unwrap();
    assert_eq!(ddl_file, ddl.sql);

    // The SQL import recreates the rows.
    let target = sqlite::TestDb::create("core_shop_copy");
    target.run_script(&ddl.sql).await;
    for entity in &r.load_order {
        let file = format!("data/{}.insert.sql", entity.to_lowercase());
        target
            .run_script(&std::fs::read_to_string(out.join(&file)).unwrap())
            .await;
    }
    let mut conn = sqlx::SqliteConnection::connect(&target.url).await.unwrap();
    for (table, rows) in [
        ("customer", 3),
        ("product", 2),
        ("orders", 2),
        ("order_item", 3),
        ("tag", 2),
        ("loose", 3),
    ] {
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(n, rows, "{table}");
    }
    let avatar: Vec<u8> = sqlx::query_scalar("SELECT avatar FROM customer WHERE id = 1")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(avatar, [0x00, 0xff, 0x10]);
}

#[tokio::test]
async fn sql_copy_is_postgres_only() {
    let db = sqlite::TestDb::create("core_copy");
    db.load_fixture().await;
    let env = env("[[data]]\nentities = [\"*\"]\nformat = \"sql-copy\"\n");
    pull_url(&env, &db.url).await;
    let out = env.dir.join("out/run");
    let r = export(&env, &db.url, &out).await;
    assert!(!r.written);
    assert!(
        r.diagnostics.iter().any(|d| d.rule_id == "DB-EXP-009"),
        "{:?}",
        r.diagnostics
    );
    assert!(!out.exists());
}

#[tokio::test]
async fn a_project_with_objects_keeps_its_dialect() {
    let db = sqlite::TestDb::create("core_dialect");
    db.load_fixture().await;
    let env = env(PROFILE);
    pull_url(&env, &db.url).await;
    // Another dialect cannot be pulled into the same project.
    let err = pull(PullRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        connection: None,
        url: Some("mysql://root@127.0.0.1:1/none"),
        schemas: &[],
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("dialect"), "{err}");
    // `init --dialect` starts a project of that dialect.
    let tmp = tempfile::tempdir().unwrap();
    init_with_dialect(&tmp.path().join("m"), Some("m"), Dialect::Mysql).unwrap();
    let text = std::fs::read_to_string(tmp.path().join("m/project.toml")).unwrap();
    assert!(text.contains("dialect = \"mysql\""), "{text}");
}

#[tokio::test]
async fn mysql_is_pulled_generated_and_exported() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("core_mysql", server, &url).await;
        db.load_fixture().await;
        db.load_data().await;
        let env = env(PROFILE);
        // MariaDB is reached through its own scheme as well.
        let pull_url_text = if server == mysql::Server::Mariadb {
            db.url.replacen("mysql://", "mariadb://", 1)
        } else {
            db.url.clone()
        };
        let report = pull_url(&env, &pull_url_text).await;
        assert!(report.summary.entities >= 7);
        assert!(project_toml(&env).contains("dialect = \"mysql\""));
        let again = pull_url(&env, &db.url).await;
        assert!(again.removed.is_empty(), "{:?}", again.removed);

        let ddl = generate_ddl(&env.dir).unwrap();
        assert_eq!(ddl.dialect, Dialect::Mysql);
        assert!(ddl.sql.contains("CREATE TABLE `customer`"), "{}", ddl.sql);
        let pg = generate_ddl_for(&env.dir, Some(Dialect::Postgres)).unwrap();
        assert!(pg.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-006"));

        // Restrict the data to tables whose values a SQL literal can carry (no geometry).
        let entities: Vec<String> = [
            "customer",
            "orders",
            "order_item",
            "category",
            "legacy_event",
        ]
        .iter()
        .map(|t| format!("\"{}.{t}\"", db.name))
        .collect();
        let profile: String = ["csv", "ndjson", "sql-insert"]
            .iter()
            .map(|f| {
                format!(
                    "[[data]]\nentities = [{}]\nformat = \"{f}\"\n",
                    entities.join(", ")
                )
            })
            .collect();
        std::fs::write(env.dir.join("exports/all.toml"), &profile).unwrap();
        let out = env.dir.join("out/run");
        let r = export(&env, &db.url, &out).await;
        assert!(r.written, "{:?}", r.diagnostics);
        let ns = &db.name;
        let ndjson =
            std::fs::read_to_string(out.join(format!("data/{ns}.legacy_event.ndjson"))).unwrap();
        assert!(
            ndjson.contains("\"0000-00-00 00:00:00\"") || ndjson.contains("0000-00-00T00:00:00"),
            "{ndjson}"
        );
        let customers =
            std::fs::read_to_string(out.join(format!("data/{ns}.customer.ndjson"))).unwrap();
        let ann: serde_json::Value =
            serde_json::from_str(customers.lines().next().unwrap()).unwrap();
        assert_eq!(ann["id"], 1);
        assert_eq!(ann["is_active"], 1);
        assert_eq!(ann["name"], "Ann 'Anna' Lee");
        assert_eq!(ann["flags"], 5);
        assert_eq!(ann["created_at"], "2024-01-02T03:04:05Z");

        // Re-import: the DDL of the project, then the SQL files in load order.
        let target = mysql::TestDb::create("core_mysql_copy", server, &url).await;
        let mut script = String::from(
            "SET SESSION sql_mode = 'NO_ENGINE_SUBSTITUTION'; SET SESSION time_zone = '+00:00'; SET SESSION foreign_key_checks = 0;\n",
        );
        script.push_str(&ddl.sql);
        for entity in &r.load_order {
            let file = format!("data/{}.insert.sql", entity.to_lowercase());
            let sql = std::fs::read_to_string(out.join(&file)).unwrap();
            assert!(sql.starts_with(&format!("INSERT INTO `{ns}`.")), "{sql}");
            // The data is written for the database it was read from.
            script.push_str(&sql.replace(&format!("`{ns}`."), ""));
        }
        let ddl_all = ddl.sql.replace(&format!("`{ns}`."), "");
        let _ = ddl_all;
        target.run_script(&script).await;
        let mut conn = target.connect().await;
        for (table, rows) in [
            ("customer", 3),
            ("orders", 2),
            ("order_item", 3),
            ("category", 2),
            ("legacy_event", 2),
        ] {
            let n: i64 = sqlx::query(AssertSqlSafe(format!(
                "SELECT CAST(count(*) AS SIGNED) FROM {table}"
            )))
            .fetch_one(&mut conn)
            .await
            .unwrap()
            .get(0);
            assert_eq!(n, rows, "{table}");
        }
        let flags: u64 = sqlx::query("SELECT CAST(flags AS UNSIGNED) FROM customer WHERE id = 1")
            .fetch_one(&mut conn)
            .await
            .unwrap()
            .get(0);
        assert_eq!(flags, 5);
        let name: String = sqlx::query("SELECT name FROM customer WHERE id = 1")
            .fetch_one(&mut conn)
            .await
            .unwrap()
            .get(0);
        assert_eq!(name, "Ann 'Anna' Lee");
    }
}
