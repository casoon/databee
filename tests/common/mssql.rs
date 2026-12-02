//! Shared helper for the SQL Server integration tests (included via `#[path]`).
//! Creates a throw-away database `databee_it_<random>` and drops it on `Drop`.
//! The server comes from `DATABEE_TEST_MSSQL_URL` (`mssql://sa:…@127.0.0.1:port?trust_server_certificate=true`,
//! without a database); a test is skipped (with a notice) if it is not set.
#![allow(dead_code)]

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

use mssql_rs::Client;

pub const FIXTURE: &str = include_str!("../fixtures/shop_mssql.sql");
pub const DATA: &str = include_str!("../fixtures/shop_mssql_data.sql");

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub struct TestDb {
    server_url: String,
    pub name: String,
    pub url: String,
}

/// Puts the database name into a `mssql://` URL, before the query.
pub fn with_database(server_url: &str, db: &str) -> String {
    let (base, query) = match server_url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (server_url, None),
    };
    let after_scheme = base.find("://").map_or(0, |i| i + 3);
    let end = base[after_scheme..]
        .find('/')
        .map_or(base.len(), |i| after_scheme + i);
    let mut out = format!("{}/{db}", &base[..end]);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

/// The configured server, or `None` (with a notice) if the test cannot run.
pub fn server() -> Option<String> {
    let url = std::env::var("DATABEE_TEST_MSSQL_URL").ok();
    if url.is_none() {
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED: DATABEE_TEST_MSSQL_URL is not set; SQL Server integration test did not run"
        );
    }
    url
}

pub async fn client(url: &str) -> Client {
    let target = databee_mssql::parse_url(url, None).expect("valid test url");
    let mut cfg = mssql_rs::Config::new();
    cfg.host(target.host.clone())
        .port(target.port)
        .authentication(mssql_rs::AuthMethod::sql_server(
            target.user.clone(),
            target.password.clone(),
        ));
    if let Some(db) = &target.database {
        cfg.database(db.clone());
    }
    cfg.trust_cert();
    Client::connect(&cfg)
        .await
        .expect("connect to the test server")
}

/// Runs a script: batches separated by lines that say `GO`.
pub async fn run_batches(url: &str, script: &str) {
    let mut client = client(url).await;
    let mut batch = String::new();
    let mut batches = Vec::new();
    for line in script.lines() {
        if line.trim().eq_ignore_ascii_case("go") {
            batches.push(std::mem::take(&mut batch));
        } else {
            batch.push_str(line);
            batch.push('\n');
        }
    }
    batches.push(batch);
    for b in batches.into_iter().filter(|b| !b.trim().is_empty()) {
        client
            .simple_query(b.clone())
            .await
            .unwrap_or_else(|e| panic!("batch runs: {e}\n{b}"));
    }
}

impl TestDb {
    pub async fn create(test: &str, server_url: &str) -> TestDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "databee_it_{:x}_{:x}_{n}",
            std::process::id(),
            nanos & 0xffff_ffff
        );
        let mut conn = client(server_url).await;
        conn.simple_query(format!("CREATE DATABASE [{name}]"))
            .await
            .unwrap_or_else(|e| panic!("{test}: create test database: {e}"));
        TestDb {
            server_url: server_url.to_owned(),
            url: with_database(server_url, &name),
            name,
        }
    }

    /// Runs a script of `GO`-separated batches in the test database.
    pub async fn run_script(&self, sql: &str) {
        run_batches(&self.url, sql).await;
    }

    /// Runs one statement in the test database and returns the first result set.
    pub async fn query(&self, sql: &str) -> Vec<mssql_rs::Row> {
        let mut conn = client(&self.url).await;
        conn.simple_query(sql.to_owned())
            .await
            .unwrap_or_else(|e| panic!("query runs: {e}\n{sql}"))
            .into_first_result()
    }

    pub async fn load_fixture(&self) {
        self.run_script(FIXTURE).await;
    }

    pub async fn load_data(&self) {
        self.run_script(DATA).await;
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let server_url = self.server_url.clone();
        let name = self.name.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async {
                let mut conn = client(&server_url).await;
                // A reader that a failed test left open must not block the clean-up.
                let _ = conn
                    .simple_query(format!(
                        "ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
                         DROP DATABASE IF EXISTS [{name}]"
                    ))
                    .await;
            });
        })
        .join();
    }
}
