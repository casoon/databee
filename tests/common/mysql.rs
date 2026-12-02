//! Shared helper for the MySQL and MariaDB integration tests (included via `#[path]`).
//! Creates a throw-away database `databee_it_<random>` and drops it on `Drop`.
//! Servers come from `DATABEE_TEST_MYSQL_URL` and `DATABEE_TEST_MARIADB_URL`; a test runs once
//! for every server that is configured and is skipped (with a notice) if there is none.
#![allow(dead_code)]

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use sqlx::{AssertSqlSafe, Connection, Executor};

pub const FIXTURE: &str = include_str!("../fixtures/shop_mysql.sql");
pub const FIXTURE_MYSQL8: &str = include_str!("../fixtures/shop_mysql8.sql");
pub const DATA: &str = include_str!("../fixtures/shop_mysql_data.sql");

static COUNTER: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Server {
    Mysql,
    Mariadb,
}

pub struct TestDb {
    server_url: String,
    pub server: Server,
    pub name: String,
    pub url: String,
}

/// Replaces the database name in a `mysql://` or `mariadb://` URL.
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

/// The configured servers.
pub fn servers() -> Vec<(Server, String)> {
    let mut out = Vec::new();
    if let Ok(url) = std::env::var("DATABEE_TEST_MYSQL_URL") {
        out.push((Server::Mysql, url));
    }
    if let Ok(url) = std::env::var("DATABEE_TEST_MARIADB_URL") {
        out.push((Server::Mariadb, url));
    }
    if out.is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED: neither DATABEE_TEST_MYSQL_URL nor DATABEE_TEST_MARIADB_URL is set; MySQL integration test did not run"
        );
    }
    out
}

impl TestDb {
    pub async fn create(test: &str, server: Server, server_url: &str) -> TestDb {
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
        let mut conn = MySqlConnection::connect(server_url)
            .await
            .unwrap_or_else(|e| panic!("{test}: connect to test server: {e}"));
        conn.execute(AssertSqlSafe(format!("CREATE DATABASE `{name}`")))
            .await
            .expect("create test database");
        TestDb {
            server_url: server_url.to_owned(),
            server,
            url: with_database(server_url, &name),
            name,
        }
    }

    pub async fn connect(&self) -> MySqlConnection {
        MySqlConnection::connect(&self.url)
            .await
            .expect("connect to test database")
    }

    pub fn options(&self) -> MySqlConnectOptions {
        self.url.parse().expect("valid url")
    }

    /// Runs a multi-statement script in one session.
    pub async fn run_script(&self, sql: &str) {
        let mut conn = self.connect().await;
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&mut conn)
            .await
            .unwrap_or_else(|e| panic!("script runs: {e}\n{sql}"));
    }

    /// Runs a script on the server, outside of any database.
    pub async fn run_server_script(&self, sql: &str) {
        let mut conn = MySqlConnection::connect(&self.server_url)
            .await
            .expect("connect to test server");
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&mut conn)
            .await
            .unwrap_or_else(|e| panic!("script runs: {e}\n{sql}"));
    }

    /// The `shop` fixture; MySQL-only additions on MySQL.
    pub async fn load_fixture(&self) {
        self.run_script(FIXTURE).await;
        if self.server == Server::Mysql {
            self.run_script(FIXTURE_MYSQL8).await;
        }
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
                if let Ok(mut conn) = MySqlConnection::connect(&server_url).await {
                    // A reader that a failed test left open must not block the clean-up.
                    let _ = conn.execute("SET SESSION lock_wait_timeout = 5").await;
                    let _ = conn
                        .execute(AssertSqlSafe(format!("DROP DATABASE IF EXISTS `{name}`")))
                        .await;
                }
            });
        })
        .join();
    }
}
