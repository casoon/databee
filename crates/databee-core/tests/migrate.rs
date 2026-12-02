//! Migration with data: MySQL/MariaDB and SQLite into PostgreSQL. Plan, preview, approval,
//! execution, an interrupted run that resumes, verification and the refusals.
//!
//! The cross-database tests need a MySQL or MariaDB server and a PostgreSQL server
//! (`DATABEE_TEST_CROSS_PG_URL`, else `DATABEE_TEST_PG_URL`); SQLite needs the PostgreSQL one.

#[path = "../../../tests/common/mysql.rs"]
mod mysql;
#[path = "../../../tests/common/pg.rs"]
mod pg;
#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;

use std::path::{Path, PathBuf};

use databee_core::{
    MigratePlanRequest, MigrateRunRequest, MigrateVerifyRequest, PullRequest, init_with_dialect,
    migrate_approve, migrate_plan, migrate_preview, migrate_run, migrate_verify, pull,
    transform_project,
};
use databee_model::Dialect;
use databee_transform::Status;
use sqlx::{AssertSqlSafe, Connection, Row};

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

/// Pulls `url` into a project and transforms it into `<tmp>/pg`.
async fn transformed(
    dialect: Dialect,
    url: &str,
    tmp: &Path,
    mapping: Option<&str>,
) -> (PathBuf, Status) {
    let source = tmp.join("source");
    init_with_dialect(&source, Some("shop"), dialect).unwrap();
    pull(PullRequest {
        project_dir: &source,
        config_dir: &tmp.join("config"),
        connection: None,
        url: Some(url),
        schemas: &[],
    })
    .await
    .unwrap();
    let mapping_file = mapping.map(|text| {
        let p = tmp.join("mapping.toml");
        std::fs::write(&p, text).unwrap();
        p
    });
    let into = tmp.join("pg");
    let report = transform_project(&source, "postgres", &into, mapping_file.as_deref()).unwrap();
    (into, report.status)
}

fn config(tmp: &Path) -> PathBuf {
    tmp.join("config")
}

async fn plan(
    project: &Path,
    tmp: &Path,
    from: &str,
    to: &str,
    name: &str,
    batch: u64,
) -> databee_core::MigratePlanReport {
    migrate_plan(MigratePlanRequest {
        project_dir: project,
        config_dir: &config(tmp),
        from,
        to,
        name: Some(name),
        batch_size: Some(batch),
    })
    .await
    .unwrap()
}

fn approve(project: &Path, tmp: &Path, name: &str) {
    migrate_approve(project, &config(tmp), name, &mut |_| true).unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn run(
    project: &Path,
    tmp: &Path,
    from: &str,
    to: &str,
    name: &str,
    resume: bool,
    stop_after: Option<usize>,
) -> Result<databee_core::MigrateRunReport, databee_core::CoreError> {
    migrate_run(MigrateRunRequest {
        project_dir: project,
        config_dir: &config(tmp),
        name,
        from,
        to,
        resume,
        stop_after_batches: stop_after,
    })
    .await
}

async fn verify(
    project: &Path,
    tmp: &Path,
    from: &str,
    to: &str,
    name: &str,
) -> databee_core::VerifyReport {
    migrate_verify(MigrateVerifyRequest {
        project_dir: project,
        config_dir: &config(tmp),
        name,
        from,
        to,
    })
    .await
    .unwrap()
}

async fn scalar(url: &str, sql: &str) -> String {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    let row = sqlx::query(AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut conn)
        .await
        .unwrap();
    row.try_get::<String, _>(0).unwrap()
}

fn checksums(report: &databee_core::VerifyReport) -> Vec<(String, u64, String)> {
    report
        .tables
        .iter()
        .map(|t| (t.table.clone(), t.target_rows, t.target_checksum.clone()))
        .collect()
}

/// The whole way for the `shop` fixture, with small batches: preview with row counts, the
/// result with checksums and the state of the sequences.
#[tokio::test]
async fn mysql_shop_migrates_and_verifies() {
    let servers = mysql::servers();
    if servers.is_empty() {
        return;
    }
    for (server, url) in servers {
        let Some(target) = pg::TestDb::create_for_cross("mysql_shop_migrates_and_verifies").await
        else {
            return;
        };
        let db = mysql::TestDb::create("migrate", server, &url).await;
        db.load_fixture().await;
        db.load_data().await;
        // PostgreSQL has no negative `time`.
        db.run_script("UPDATE all_types SET c_time = '12:34:56.789' WHERE id = 1")
            .await;
        let tmp = tempfile::tempdir().unwrap();
        let (project, status) =
            transformed(Dialect::Mysql, &db.url, tmp.path(), Some(COMPLETE)).await;
        assert_eq!(status, Status::Complete, "{server:?}");

        let report = plan(&project, tmp.path(), &db.url, &target.url, "shop", 2).await;
        assert!(report.applicable, "{server:?}: {:?}", report.diagnostics);
        assert!(project.join("migrations/shop.json").is_file());

        let preview = migrate_preview(&project, &config(tmp.path()), "shop", Some(&db.url))
            .await
            .unwrap();
        assert!(!preview.approved && preview.intact);
        assert!(preview.open_decisions.is_empty());
        let rows = |table: &str| {
            preview
                .steps
                .iter()
                .find(|s| s.table.as_deref() == Some(&format!("{}.{table}", db.name)))
                .and_then(|s| s.rows)
        };
        assert_eq!(rows("customer"), Some(3), "{server:?}");
        assert_eq!(rows("order_item"), Some(3));
        assert!(preview.total_rows.unwrap() >= 12);
        assert!(
            preview
                .steps
                .iter()
                .any(|s| s.kind == databee_migrate::StepKind::Post),
            "foreign keys and sequences come after the data"
        );

        // Not approved: refused.
        let err = run(
            &project,
            tmp.path(),
            &db.url,
            &target.url,
            "shop",
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("not approved"), "{err}");

        approve(&project, tmp.path(), "shop");
        let done = run(
            &project,
            tmp.path(),
            &db.url,
            &target.url,
            "shop",
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(done.status, "complete", "{server:?}: {done:?}");
        assert!(done.batches_written >= 6, "small batches: {done:?}");
        assert_eq!(done.post_steps_done, done.post_steps_total);

        let v = verify(&project, tmp.path(), &db.url, &target.url, "shop").await;
        assert!(v.ok, "{server:?}: {:#?}", v.diagnostics);
        assert!(v.foreign_keys_expected >= 4 && v.foreign_keys_valid == v.foreign_keys_expected);
        let customer = v
            .tables
            .iter()
            .find(|t| t.table.ends_with(".customer"))
            .unwrap();
        assert_eq!((customer.source_rows, customer.target_rows), (3, 3));
        assert_eq!(customer.source_checksum, customer.target_checksum);
        assert!(
            v.sequences.iter().all(|s| s.ok) && !v.sequences.is_empty(),
            "{:?}",
            v.sequences
        );
        // The identity of customer.id continues after the highest value.
        let schema = &db.name;
        let next = scalar(
            &target.url,
            &format!(
                "SELECT (SELECT last_value FROM pg_sequences WHERE schemaname = '{schema}' AND sequencename LIKE 'customer%')::text"
            ),
        )
        .await;
        assert_eq!(next, "3");
        // The bookkeeping is gone and the foreign keys are validated.
        assert_eq!(
            scalar(
                &target.url,
                "SELECT count(*)::text FROM information_schema.schemata WHERE schema_name = 'databee_migration'"
            )
            .await,
            "0"
        );
        assert_eq!(
            scalar(
                &target.url,
                "SELECT count(*)::text FROM pg_constraint WHERE contype = 'f' AND NOT convalidated"
            )
            .await,
            "0"
        );
        // The checkpoint file says complete; a second execute is refused.
        let cp: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(project.join(".databee/migrations/shop/checkpoint.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cp["status"], "complete");
        assert!(
            run(
                &project,
                tmp.path(),
                &db.url,
                &target.url,
                "shop",
                false,
                None
            )
            .await
            .is_err()
        );
    }
}

/// Tables of the interruption tests: a key of text values with mixed case (the order of the
/// source decides), a table without a key (with two equal rows) and one that needs many batches.
const EXTRA: &str = "
CREATE TABLE note (body VARCHAR(40) NOT NULL, n INT NOT NULL) ENGINE=InnoDB;
INSERT INTO note VALUES ('a',1),('a',1),('b',2),('c',3),('d',4),('e',5),('f',6);
CREATE TABLE code (code VARCHAR(20) NOT NULL, label VARCHAR(40) NULL, PRIMARY KEY (code))
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;
INSERT INTO code VALUES ('alpha','1'),('Bravo','2'),('charlie','3'),('Delta','4'),('echo','5'),('Foxtrot','6'),('golf',NULL);
CREATE TABLE ticket (id INT NOT NULL AUTO_INCREMENT, title VARCHAR(40) NOT NULL, PRIMARY KEY (id)) ENGINE=InnoDB;
";

async fn shop_with_extras(
    server: mysql::Server,
    url: &str,
    tmp: &Path,
) -> (mysql::TestDb, PathBuf) {
    let db = mysql::TestDb::create("migrate", server, url).await;
    db.load_fixture().await;
    db.load_data().await;
    db.run_script("UPDATE all_types SET c_time = '12:34:56.789' WHERE id = 1")
        .await;
    db.run_script(EXTRA).await;
    let tickets: Vec<String> = (1..=25).map(|n| format!("('ticket {n}')")).collect();
    db.run_script(&format!(
        "INSERT INTO ticket (title) VALUES {}",
        tickets.join(", ")
    ))
    .await;
    let (project, status) = transformed(Dialect::Mysql, &db.url, tmp, Some(COMPLETE)).await;
    assert_eq!(status, Status::Complete);
    (db, project)
}

/// An abort after some batches, resumed (again and again), ends with the data of an
/// uninterrupted run: same rows, same checksums, nothing twice.
#[tokio::test]
async fn interrupted_run_resumes_to_the_same_data() {
    let servers = mysql::servers();
    if servers.is_empty() {
        return;
    }
    for (server, url) in servers {
        let (Some(clean), Some(broken)) = (
            pg::TestDb::create_for_cross("interrupted_run_resumes (clean)").await,
            pg::TestDb::create_for_cross("interrupted_run_resumes (broken)").await,
        ) else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let (db, project) = shop_with_extras(server, &url, tmp.path()).await;
        plan(&project, tmp.path(), &db.url, &clean.url, "full", 3).await;
        let report = plan(&project, tmp.path(), &db.url, &broken.url, "cut", 3).await;
        // The table without a key is read by position and reported.
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule_id == "DB-MIG-004" && d.message.contains(".note")),
            "{:?}",
            report.diagnostics
        );
        approve(&project, tmp.path(), "full");
        approve(&project, tmp.path(), "cut");

        let all = run(
            &project,
            tmp.path(),
            &db.url,
            &clean.url,
            "full",
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(all.status, "complete", "{server:?}");
        let expected = verify(&project, tmp.path(), &db.url, &clean.url, "full").await;
        assert!(expected.ok, "{server:?}: {:#?}", expected.diagnostics);

        // Stops after 4 batches: some tables are done, one is cut in the middle.
        let first = run(
            &project,
            tmp.path(),
            &db.url,
            &broken.url,
            "cut",
            false,
            Some(4),
        )
        .await
        .unwrap();
        assert_eq!(first.status, "stopped", "{server:?}");
        assert_eq!(first.batches_written, 4);
        let cp: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(project.join(".databee/migrations/cut/checkpoint.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cp["status"], "stopped");
        let tables = cp["tables"].as_array().unwrap();
        assert!(tables.iter().any(|t| t["complete"] == true));
        assert!(
            tables
                .iter()
                .any(|t| t["complete"] == false && t["rows_done"].as_u64().unwrap() > 0),
            "{cp}"
        );
        // The progress table is in the target, with the batches that were committed.
        assert_ne!(
            scalar(
                &broken.url,
                "SELECT count(*)::text FROM databee_migration.progress"
            )
            .await,
            "0"
        );
        // Execute does not start again, resume needs something to resume.
        let err = run(
            &project,
            tmp.path(),
            &db.url,
            &broken.url,
            "cut",
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("migrate resume"), "{err}");
        let err = run(&project, tmp.path(), &db.url, &clean.url, "cut", true, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no progress"), "{err}");

        // Resume in pieces of 5 batches until it is done.
        let mut rounds = 0;
        loop {
            rounds += 1;
            assert!(rounds < 30, "does not finish");
            let r = run(
                &project,
                tmp.path(),
                &db.url,
                &broken.url,
                "cut",
                true,
                Some(5),
            )
            .await
            .unwrap();
            if r.status == "complete" {
                break;
            }
        }
        assert!(rounds >= 2, "{server:?}: resumed more than once");
        let got = verify(&project, tmp.path(), &db.url, &broken.url, "cut").await;
        assert!(got.ok, "{server:?}: {:#?}", got.diagnostics);
        assert_eq!(checksums(&got), checksums(&expected), "{server:?}");
        // Nothing twice: the table without a key has its 7 rows, the keyed ones theirs.
        for (table, rows) in [("note", "7"), ("ticket", "25"), ("code", "7")] {
            assert_eq!(
                scalar(
                    &broken.url,
                    &format!("SELECT count(*)::text FROM \"{}\".\"{table}\"", db.name)
                )
                .await,
                rows,
                "{server:?} {table}"
            );
        }
        // The identity continues after the highest value.
        let ticket_next = scalar(
            &broken.url,
            &format!(
                "SELECT nextval(pg_get_serial_sequence('\"{}\".\"ticket\"', 'id'))::text",
                db.name
            ),
        )
        .await;
        assert_eq!(ticket_next, "26");

        // A changed value, a lost row and an extra row are found.
        let mut conn = sqlx::PgConnection::connect(&broken.url).await.unwrap();
        let schema = &db.name;
        sqlx::raw_sql(AssertSqlSafe(format!(
            "UPDATE \"{schema}\".\"code\" SET label = 'x' WHERE code = 'alpha';
             DELETE FROM \"{schema}\".\"ticket\" WHERE id = 3;
             INSERT INTO \"{schema}\".\"note\" VALUES ('z', 9);"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        let bad = verify(&project, tmp.path(), &db.url, &broken.url, "cut").await;
        assert!(!bad.ok);
        for rule in ["DB-MIG-100", "DB-MIG-101"] {
            assert!(
                bad.diagnostics.iter().any(|d| d.rule_id == rule),
                "{rule} in {:?}",
                bad.diagnostics
            );
        }
        assert!(bad.tables.iter().filter(|t| !t.ok).count() >= 3);
    }
}

/// The refusals: unapproved, a plan that changed after the approval, an incomplete
/// transformation, a source that drifted, a target that is not empty.
#[tokio::test]
async fn refusals() {
    let servers = mysql::servers();
    if servers.is_empty() {
        return;
    }
    for (server, url) in servers {
        let Some(target) = pg::TestDb::create_for_cross("refusals").await else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let (db, project) = shop_with_extras(server, &url, tmp.path()).await;

        // Incomplete transformation: no plan.
        let open_tmp = tempfile::tempdir().unwrap();
        let (open_project, status) =
            transformed(Dialect::Mysql, &db.url, open_tmp.path(), None).await;
        assert_eq!(status, Status::Incomplete);
        let err = migrate_plan(MigratePlanRequest {
            project_dir: &open_project,
            config_dir: &config(open_tmp.path()),
            from: &db.url,
            to: &target.url,
            name: Some("open"),
            batch_size: None,
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("incomplete"), "{server:?}: {err}");
        assert!(!open_project.join("migrations/open.json").exists());

        // Approved for one hash; the plan is made again with other settings: refused.
        plan(&project, tmp.path(), &db.url, &target.url, "p", 5).await;
        approve(&project, tmp.path(), "p");
        let again = plan(&project, tmp.path(), &db.url, &target.url, "p", 7).await;
        assert_eq!(again.batch_size, 7);
        let err = run(&project, tmp.path(), &db.url, &target.url, "p", false, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not approved"), "{err}");
        // A file edited by hand (the hash inside no longer fits) neither runs nor gets approved.
        approve(&project, tmp.path(), "p");
        let path = project.join("migrations/p.json");
        let edited = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\"batch_size\": 7", "\"batch_size\": 9");
        std::fs::write(&path, edited).unwrap();
        let err = run(&project, tmp.path(), &db.url, &target.url, "p", false, None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("changed after it was generated"),
            "{err}"
        );
        let err = migrate_approve(&project, &config(tmp.path()), "p", &mut |_| true).unwrap_err();
        assert!(err.to_string().contains("changed after"), "{err}");

        // A target that has a table of the plan.
        plan(&project, tmp.path(), &db.url, &target.url, "q", 5).await;
        approve(&project, tmp.path(), "q");
        target
            .run_script(&format!(
                "CREATE SCHEMA \"{0}\"; CREATE TABLE \"{0}\".\"note\" (x int)",
                db.name
            ))
            .await;
        let err = run(&project, tmp.path(), &db.url, &target.url, "q", false, None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not empty") && err.to_string().contains("note"),
            "{err}"
        );
        assert_eq!(
            scalar(
                &target.url,
                &format!(
                    "SELECT count(*)::text FROM information_schema.tables WHERE table_schema = '{}'",
                    db.name
                )
            )
            .await,
            "1",
            "nothing was created"
        );
        target
            .run_script(&format!("DROP SCHEMA \"{}\" CASCADE", db.name))
            .await;

        // The source changed after the transformation: no plan, and a plan made earlier does not run.
        db.run_script("ALTER TABLE ticket ADD COLUMN extra INT NULL")
            .await;
        let err = migrate_plan(MigratePlanRequest {
            project_dir: &project,
            config_dir: &config(tmp.path()),
            from: &db.url,
            to: &target.url,
            name: Some("drift"),
            batch_size: None,
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("differs"), "{server:?}: {err}");
        let err = run(&project, tmp.path(), &db.url, &target.url, "q", false, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("differs"), "{server:?}: {err}");
        assert!(!project.join("migrations/drift.json").exists());
    }
}

/// SQLite into PostgreSQL: a table with a key, one without, a foreign key.
#[tokio::test]
async fn sqlite_migrates_to_postgres() {
    let Some(target) = pg::TestDb::create_for_cross("sqlite_migrates_to_postgres").await else {
        return;
    };
    let db = sqlite::TestDb::create("small");
    db.run_script(
        "CREATE TABLE customer (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, balance DECIMAL(12,2) NOT NULL DEFAULT 0, born DATE);
         CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customer (id), placed_at TEXT NOT NULL, note TEXT);
         CREATE TABLE tag (name TEXT NOT NULL, weight REAL);
         INSERT INTO customer (id, name, balance, born) VALUES (1, 'Ann ''A''', 12.5, '1990-02-03'), (2, 'Bob', 0, NULL), (3, 'Cy é', 99.99, '2000-01-01');
         INSERT INTO orders VALUES (1, 1, '2024-03-10 08:00:00', 'first'), (2, 1, '2024-03-11 09:30:00', NULL), (3, 3, '2024-04-01 00:00:00', 'tab' || char(9) || 'here');
         INSERT INTO tag VALUES ('a', 0.5), ('a', 0.5), ('b', NULL);",
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let (project, status) = transformed(Dialect::Sqlite, &db.url, tmp.path(), Some(COMPLETE)).await;
    assert_eq!(status, Status::Complete);
    let report = plan(&project, tmp.path(), &db.url, &target.url, "lite", 2).await;
    assert!(report.applicable, "{:?}", report.diagnostics);
    assert!(
        report.diagnostics.iter().any(|d| d.rule_id == "DB-MIG-004"),
        "the table without a key is reported"
    );
    let preview = migrate_preview(&project, &config(tmp.path()), "lite", Some(&db.url))
        .await
        .unwrap();
    assert_eq!(preview.total_rows, Some(9));
    approve(&project, tmp.path(), "lite");
    let done = run(
        &project,
        tmp.path(),
        &db.url,
        &target.url,
        "lite",
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(done.status, "complete");
    let v = verify(&project, tmp.path(), &db.url, &target.url, "lite").await;
    assert!(v.ok, "{:#?}", v.diagnostics);
    assert_eq!(v.tables.iter().map(|t| t.target_rows).sum::<u64>(), 9);
    assert!(v.sequences.iter().all(|s| s.ok));
    assert_eq!(
        scalar(
            &target.url,
            "SELECT nextval(pg_get_serial_sequence('\"main\".\"customer\"', 'id'))::text"
        )
        .await,
        "4"
    );
    assert_eq!(
        scalar(&target.url, "SELECT note FROM main.orders WHERE id = 3").await,
        "tab\there"
    );
}

/// The plan itself, without servers: order, what comes after the data, the hash.
#[test]
fn plan_orders_the_steps_and_seals_the_hash() {
    use databee_migrate::{PostKind, StepKind};
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mysql_model"),
        &source,
    );
    std::fs::create_dir_all(source.join("mappings")).unwrap();
    std::fs::write(source.join("mappings/mysql-to-postgres.toml"), COMPLETE).unwrap();
    let into = tmp.path().join("pg");
    let report = transform_project(&source, "postgres", &into, None).unwrap();
    assert_eq!(report.status, Status::Complete);
    let target = databee_core::project::open(&into).unwrap().project;
    let rules: databee_migrate::StoredRules = serde_json::from_str(
        &std::fs::read_to_string(into.join("transform/data-rules.json")).unwrap(),
    )
    .unwrap();
    let input = |batch| databee_migrate::BuildInput {
        name: "t",
        target: &target,
        rules: &rules,
        source_dialect: Dialect::Mysql,
        source_project: "shop",
        source_revision: "rev",
        target_revision: "rev2",
        batch_size: batch,
    };
    let plan = databee_migrate::build(input(100));
    assert!(plan.is_applicable(), "{:?}", plan.diagnostics);
    assert!(plan.intact());
    assert_ne!(plan.plan_hash, databee_migrate::build(input(101)).plan_hash);
    assert_eq!(plan.plan_hash, databee_migrate::build(input(100)).plan_hash);

    let kinds: Vec<StepKind> = plan.steps.iter().map(|s| s.kind).collect();
    assert_eq!(kinds[0], StepKind::Schema);
    assert_eq!(*kinds.last().unwrap(), StepKind::Verify);
    let first_post = kinds.iter().position(|k| *k == StepKind::Post).unwrap();
    assert!(kinds[1..first_post].iter().all(|k| *k == StepKind::Data));
    // No foreign key and no secondary index before the data.
    let schema = plan.steps[0].sql.join(";\n");
    assert!(
        !schema.contains("FOREIGN KEY")
            && !schema.contains("CREATE INDEX")
            && !schema.contains("CREATE UNIQUE INDEX"),
        "{schema}"
    );
    // Parents before children.
    let order: Vec<&str> = plan.data_steps().map(|(_, d)| d.name.as_str()).collect();
    let at = |t: &str| order.iter().position(|n| *n == t).unwrap();
    assert!(
        at("customer") < at("orders")
            && at("orders") < at("order_item")
            && at("product") < at("order_item")
    );
    // Foreign keys: added NOT VALID, validated afterwards.
    let posts: Vec<_> = plan
        .steps
        .iter()
        .filter_map(|s| s.post.map(|p| (p, s)))
        .collect();
    let last = |k: PostKind| posts.iter().rposition(|(p, _)| *p == k).unwrap();
    let first = |k: PostKind| posts.iter().position(|(p, _)| *p == k).unwrap();
    assert!(last(PostKind::ForeignKey) < first(PostKind::Validate));
    assert!(
        posts
            .iter()
            .filter(|(p, _)| *p == PostKind::ForeignKey)
            .all(|(_, s)| s.sql[0].ends_with("NOT VALID"))
    );
    assert!(
        posts
            .iter()
            .any(|(p, s)| *p == PostKind::Sequence && s.sql[0].contains("setval"))
    );
    // Keys that can be continued after are read by key.
    let customer = plan
        .data_steps()
        .find(|(_, d)| d.name == "customer")
        .unwrap()
        .1;
    assert_eq!(customer.mode, databee_migrate::TableMode::Keyset);
    assert_eq!(customer.key.len(), 1);
    assert!(customer.key[0].numeric);
    // Computed columns are not written.
    let product = plan
        .data_steps()
        .find(|(_, d)| d.name == "product")
        .unwrap()
        .1;
    assert!(
        product.skipped_columns.contains(&"gross".to_owned()),
        "{:?}",
        product.skipped_columns
    );
    assert!(!product.columns.iter().any(|c| c.target == "gross"));
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}
