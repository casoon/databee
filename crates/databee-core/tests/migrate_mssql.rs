//! Migration with data: SQL Server into PostgreSQL. The `shop` fixture with its data (every
//! type, identity counters, a rowversion, a table without a key), small batches, an
//! interrupted run that resumes, verification and a drifted source.
//!
//! Needs `DATABEE_TEST_MSSQL_URL` and a PostgreSQL server (`DATABEE_TEST_CROSS_PG_URL`, else
//! `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/mssql.rs"]
mod mssql;
#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::path::{Path, PathBuf};

use databee_core::{
    MigratePlanRequest, MigrateRunRequest, MigrateVerifyRequest, PullRequest, init_with_dialect,
    migrate_approve, migrate_plan, migrate_preview, migrate_run, migrate_verify, pull,
    transform_project,
};
use databee_model::Dialect;
use databee_transform::Status;
use sqlx::{AssertSqlSafe, Connection, Row};

const COMPLETE: &str = include_str!("../../../tests/fixtures/mappings/shop_mssql_to_postgres.toml");

/// More tables for the interruption tests: a text key with mixed case, a table without a key
/// that holds two equal rows and one that needs many batches.
const EXTRA: &str = "
CREATE TABLE shop.note (body varchar(40) NOT NULL, n int NOT NULL);
GO
INSERT INTO shop.note VALUES ('a',1),('a',1),('b',2),('c',3),('d',4),('e',5),('f',6);
GO
CREATE TABLE shop.code (code varchar(20) NOT NULL, label varchar(40) NULL, CONSTRAINT pk_code PRIMARY KEY (code));
GO
INSERT INTO shop.code VALUES ('alpha','1'),('Bravo','2'),('charlie','3'),('Delta','4'),('echo','5'),('Foxtrot','6'),('golf',NULL);
GO
CREATE TABLE shop.ticket (id int IDENTITY(1,1) NOT NULL, title nvarchar(40) NOT NULL, CONSTRAINT pk_ticket PRIMARY KEY (id));
GO
";

fn mapping() -> String {
    // The extra text keys are unique over the case-insensitive database collation.
    COMPLETE.to_owned()
}

async fn transformed(url: &str, tmp: &Path) -> (PathBuf, Status) {
    let source = tmp.join("source");
    init_with_dialect(&source, Some("shop"), Dialect::Mssql).unwrap();
    pull(PullRequest {
        project_dir: &source,
        config_dir: &tmp.join("config"),
        connection: None,
        url: Some(url),
        schemas: &[],
    })
    .await
    .unwrap();
    let file = tmp.join("mapping.toml");
    std::fs::write(&file, mapping()).unwrap();
    let into = tmp.join("pg");
    let report = transform_project(&source, "postgres", &into, Some(&file)).unwrap();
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

async fn shop(server: &str, extras: bool) -> mssql::TestDb {
    let db = mssql::TestDb::create("migrate", server).await;
    db.load_fixture().await;
    db.load_data().await;
    if extras {
        db.run_script(EXTRA).await;
        let tickets: Vec<String> = (1..=25).map(|n| format!("(N'ticket {n}')")).collect();
        db.run_script(&format!(
            "INSERT INTO shop.ticket (title) VALUES {}\nGO\n",
            tickets.join(", ")
        ))
        .await;
    }
    db
}

/// The whole way for the `shop` fixture, with small batches: preview with row counts, the
/// result with checksums, the values of the type rules and the state of the sequences.
#[tokio::test]
async fn sqlserver_shop_migrates_and_verifies() {
    let Some(server) = mssql::server() else {
        return;
    };
    let Some(target) = pg::TestDb::create_for_cross("sqlserver_shop_migrates_and_verifies").await
    else {
        return;
    };
    let db = shop(&server, false).await;
    let tmp = tempfile::tempdir().unwrap();
    let (project, status) = transformed(&db.url, tmp.path()).await;
    assert_eq!(status, Status::Complete);

    let report = plan(&project, tmp.path(), &db.url, &target.url, "shop", 2).await;
    assert!(report.applicable, "{:?}", report.diagnostics);
    let preview = migrate_preview(&project, &config(tmp.path()), "shop", Some(&db.url))
        .await
        .unwrap();
    assert!(preview.open_decisions.is_empty());
    let rows = |table: &str| {
        preview
            .steps
            .iter()
            .find(|s| s.table.as_deref() == Some(table))
            .and_then(|s| s.rows)
    };
    assert_eq!(rows("shop.customer"), Some(3));
    assert_eq!(rows("shop.order_item"), Some(3));
    assert_eq!(rows("shop.log_line"), Some(3));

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
    assert_eq!(done.status, "complete", "{done:?}");
    assert!(done.batches_written >= 8, "small batches: {done:?}");

    let v = verify(&project, tmp.path(), &db.url, &target.url, "shop").await;
    assert!(v.ok, "{:#?}", v.diagnostics);
    assert!(v.foreign_keys_expected >= 6 && v.foreign_keys_valid == v.foreign_keys_expected);
    for table in ["customer", "order", "all_types", "sync_state", "setting"] {
        let t = v
            .tables
            .iter()
            .find(|t| t.table == format!("shop.{table}"))
            .unwrap();
        assert_eq!(t.source_rows, t.target_rows, "{table}");
        assert_eq!(t.source_checksum, t.target_checksum, "{table}");
    }
    assert!(v.sequences.iter().all(|s| s.ok) && !v.sequences.is_empty());

    // The values the type rules and decisions produce.
    let q = |sql: &'static str| scalar(&target.url, sql);
    assert_eq!(
        q("SELECT (SELECT last_value FROM pg_sequences WHERE schemaname = 'shop' AND sequencename LIKE 'customer%')::text").await,
        "1010",
        "the counter continues after the highest value (increment 5)"
    );
    assert_eq!(
        q("SELECT c_bit::text || ',' || c_tinyint::text || ',' || c_money::text || ',' || c_smallmoney::text FROM shop.all_types WHERE id = 1").await,
        "true,255,922337203685477.5807,-214748.3648"
    );
    assert_eq!(
        q("SELECT to_char(c_datetimeoffset AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') FROM shop.all_types WHERE id = 1").await,
        "2024-12-31 18:29:59.120000",
        "an offset of +05:30 is normalized to the instant"
    );
    assert_eq!(
        q("SELECT c_uniqueidentifier::text || ',' || encode(c_binary, 'hex') || ',' || c_hierarchyid || ',' || c_geometry || ',' || c_variant FROM shop.all_types WHERE id = 1").await,
        "6f9619ff-8b86-d011-b42d-00c04fc964ff,00112233,/1/2/,POINT (5 6),42"
    );
    assert_eq!(
        q("SELECT c_time::text || ',' || c_datetime::text || ',' || c_datetime2::text || ',' || c_smalldatetime::text FROM shop.all_types WHERE id = 1").await,
        "23:59:59.123,2024-12-31 23:59:59.997,2024-12-31 23:59:59.12345,2024-12-31 23:59:00"
    );
    assert_eq!(
        q("SELECT octet_length(token)::text FROM shop.sync_state WHERE id = 1").await,
        "8"
    );
    assert_eq!(
        q("SELECT c_char || '|' || c_nchar FROM shop.all_types WHERE id = 1").await,
        "abc|nchar"
    );
    assert_eq!(
        q("SELECT count(*)::text FROM information_schema.schemata WHERE schema_name = 'databee_migration'").await,
        "0"
    );
    // The migrated database accepts what the source accepted: a duplicate in another case.
    assert!(
        sqlx::query("INSERT INTO shop.product (sku, title, price) VALUES ('sku-001', 'dup', 1)")
            .execute(&mut sqlx::PgConnection::connect(&target.url).await.unwrap())
            .await
            .is_err(),
        "the citext key still refuses a duplicate in another case"
    );
}

/// An abort after some batches, resumed again and again, ends with the data of an
/// uninterrupted run.
#[tokio::test]
async fn interrupted_run_resumes_to_the_same_data() {
    let Some(server) = mssql::server() else {
        return;
    };
    let (Some(clean), Some(broken)) = (
        pg::TestDb::create_for_cross("sqlserver interrupted (clean)").await,
        pg::TestDb::create_for_cross("sqlserver interrupted (broken)").await,
    ) else {
        return;
    };
    let db = shop(&server, true).await;
    let tmp = tempfile::tempdir().unwrap();
    let (project, status) = transformed(&db.url, tmp.path()).await;
    assert_eq!(status, Status::Complete);
    plan(&project, tmp.path(), &db.url, &clean.url, "full", 3).await;
    let report = plan(&project, tmp.path(), &db.url, &broken.url, "cut", 3).await;
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-MIG-004" && d.message.contains("shop.note")),
        "the table without a key is read by position: {:?}",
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
    assert_eq!(all.status, "complete");
    let expected = verify(&project, tmp.path(), &db.url, &clean.url, "full").await;
    assert!(expected.ok, "{:#?}", expected.diagnostics);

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
    assert_eq!(first.status, "stopped");
    assert_eq!(first.batches_written, 4);
    assert_ne!(
        scalar(
            &broken.url,
            "SELECT count(*)::text FROM databee_migration.progress"
        )
        .await,
        "0"
    );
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

    let mut rounds = 0;
    loop {
        rounds += 1;
        assert!(rounds < 40, "does not finish");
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
    assert!(rounds >= 2, "resumed more than once");
    let got = verify(&project, tmp.path(), &db.url, &broken.url, "cut").await;
    assert!(got.ok, "{:#?}", got.diagnostics);
    assert_eq!(checksums(&got), checksums(&expected));
    for (table, rows) in [("note", "7"), ("ticket", "25"), ("code", "7")] {
        assert_eq!(
            scalar(
                &broken.url,
                &format!("SELECT count(*)::text FROM shop.{table}")
            )
            .await,
            rows,
            "{table}"
        );
    }
    assert_eq!(
        scalar(
            &broken.url,
            "SELECT nextval(pg_get_serial_sequence('shop.ticket', 'id'))::text"
        )
        .await,
        "26"
    );
}

/// A source that changed since the transformation is refused when planning, and a changed
/// value in the target is found by the verification.
#[tokio::test]
async fn a_drifted_source_is_refused_and_a_changed_target_is_found() {
    let Some(server) = mssql::server() else {
        return;
    };
    let Some(target) = pg::TestDb::create_for_cross("sqlserver drift").await else {
        return;
    };
    let db = shop(&server, false).await;
    let tmp = tempfile::tempdir().unwrap();
    let (project, _) = transformed(&db.url, tmp.path()).await;
    db.run_script("ALTER TABLE shop.fact ADD extra int NULL\nGO\n")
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
    assert!(err.to_string().contains("differs"), "{err}");
    assert!(!project.join("migrations/drift.json").exists());
    db.run_script("ALTER TABLE shop.fact DROP COLUMN extra\nGO\n")
        .await;

    plan(&project, tmp.path(), &db.url, &target.url, "ok", 100).await;
    approve(&project, tmp.path(), "ok");
    run(
        &project,
        tmp.path(),
        &db.url,
        &target.url,
        "ok",
        false,
        None,
    )
    .await
    .unwrap();
    sqlx::raw_sql(AssertSqlSafe(
        "UPDATE shop.customer SET balance = 1 WHERE id = 1000".to_owned(),
    ))
    .execute(&mut sqlx::PgConnection::connect(&target.url).await.unwrap())
    .await
    .unwrap();
    let bad = verify(&project, tmp.path(), &db.url, &target.url, "ok").await;
    assert!(!bad.ok);
    assert!(bad.diagnostics.iter().any(|d| d.rule_id == "DB-MIG-101"));
}

/// Fractions beyond microseconds are cut by the rule, a rowversion becomes a number, and the
/// verification compares what the rules produced.
#[tokio::test]
async fn high_precision_times_and_a_rowversion_as_a_number() {
    let Some(server) = mssql::server() else {
        return;
    };
    let Some(target) = pg::TestDb::create_for_cross("sqlserver precision").await else {
        return;
    };
    let db = mssql::TestDb::create("migrate", &server).await;
    db.run_script(
        "CREATE TABLE dbo.t (id int NOT NULL, a datetime2(7) NULL, b time(7) NULL, c datetimeoffset(7) NULL, v rowversion NOT NULL, CONSTRAINT pk_t PRIMARY KEY (id));
GO
INSERT INTO dbo.t (id, a, b, c) VALUES (1, '2024-12-31 23:59:59.1234567', '23:59:59.9999999', '2024-12-31 23:59:59.7654321 +02:00'), (2, NULL, NULL, NULL);
GO
",
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source");
    init_with_dialect(&source, Some("t"), Dialect::Mssql).unwrap();
    pull(PullRequest {
        project_dir: &source,
        config_dir: &tmp.path().join("config"),
        connection: None,
        url: Some(&db.url),
        schemas: &[],
    })
    .await
    .unwrap();
    let file = tmp.path().join("mapping.toml");
    std::fs::write(&file, "[defaults]\nrowversion = \"bigint\"\n").unwrap();
    let project = tmp.path().join("pg");
    let report = transform_project(&source, "postgres", &project, Some(&file)).unwrap();
    assert_eq!(report.status, Status::Complete);
    assert!(report.conversions.iter().any(|c| c.code == "DB-TRF-037"));
    plan(&project, tmp.path(), &db.url, &target.url, "p", 10).await;
    approve(&project, tmp.path(), "p");
    run(&project, tmp.path(), &db.url, &target.url, "p", false, None)
        .await
        .unwrap();
    let v = verify(&project, tmp.path(), &db.url, &target.url, "p").await;
    assert!(v.ok, "{:#?}", v.diagnostics);
    assert_eq!(
        scalar(
            &target.url,
            "SELECT a::text || ',' || b::text || ',' || to_char(c AT TIME ZONE 'UTC', 'HH24:MI:SS.US') || ',' || (v > 0)::text FROM dbo.t WHERE id = 1"
        )
        .await,
        "2024-12-31 23:59:59.123456,23:59:59.999999,21:59:59.765432,true"
    );
}
