//! Shared helper for the PostgreSQL integration tests (included via `#[path]`).
//! Creates a throw-away database `databee_it_<random>` and drops it on `Drop`.
#![allow(dead_code)]

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{AssertSqlSafe, Connection, Executor};

pub const FIXTURE: &str = include_str!("../fixtures/order_management.sql");
pub const FIXTURE_EXT: &str = include_str!("../fixtures/order_management_ext.sql");

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub struct TestDb {
    server_url: String,
    pub name: String,
    pub url: String,
}

/// Replaces the database name in a `postgres://` URL.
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

fn skip_notice(test: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "SKIPPED {test}: DATABEE_TEST_PG_URL is not set; PostgreSQL integration test did not run"
    );
}

impl TestDb {
    /// `None` (with a visible notice) if `DATABEE_TEST_PG_URL` is not set.
    pub async fn create(test: &str) -> Option<TestDb> {
        let Ok(server_url) = std::env::var("DATABEE_TEST_PG_URL") else {
            skip_notice(test);
            return None;
        };
        Some(TestDb::create_at(server_url).await)
    }

    /// The PostgreSQL server of cross-database tests: `DATABEE_TEST_CROSS_PG_URL`, else
    /// `DATABEE_TEST_PG_URL`. `None` (with a notice) if neither is set.
    pub async fn create_for_cross(test: &str) -> Option<TestDb> {
        let url = ["DATABEE_TEST_CROSS_PG_URL", "DATABEE_TEST_PG_URL"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|u| !u.is_empty()));
        match url {
            Some(url) => Some(TestDb::create_at(url).await),
            None => {
                let _ = writeln!(
                    std::io::stderr(),
                    "SKIPPED {test}: neither DATABEE_TEST_CROSS_PG_URL nor DATABEE_TEST_PG_URL is set; cross-database test did not run"
                );
                None
            }
        }
    }

    /// A new throw-away database on the server `server_url`.
    pub async fn create_at(server_url: String) -> TestDb {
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
        let mut conn = PgConnection::connect(&server_url)
            .await
            .expect("connect to test server");
        conn.execute(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .await
            .expect("create test database");
        let url = with_database(&server_url, &name);
        TestDb {
            server_url,
            name,
            url,
        }
    }

    pub async fn connect(&self) -> PgConnection {
        PgConnection::connect(&self.url)
            .await
            .expect("connect to test database")
    }

    pub fn options(&self) -> PgConnectOptions {
        self.url.parse().expect("valid url")
    }

    /// Runs a multi-statement script.
    pub async fn run_script(&self, sql: &str) {
        let mut conn = self.connect().await;
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&mut conn)
            .await
            .expect("script runs");
    }

    pub async fn load_fixture(&self) {
        self.run_script(FIXTURE).await;
    }

    /// The fixture plus the roundtrip additions.
    pub async fn load_extended_fixture(&self) {
        self.run_script(FIXTURE).await;
        self.run_script(FIXTURE_EXT).await;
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
                if let Ok(mut conn) = PgConnection::connect(&server_url).await {
                    let _ = conn
                        .execute(AssertSqlSafe(format!(
                            "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
                        )))
                        .await;
                }
            });
        })
        .join();
    }
}
