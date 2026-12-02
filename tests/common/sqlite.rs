//! Shared helper for the SQLite integration tests (included via `#[path]`).
//! A database file in a temporary directory; SQLite needs no server, so these tests always run.
#![allow(dead_code)]

use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{AssertSqlSafe, Connection};

pub const FIXTURE: &str = include_str!("../fixtures/shop_sqlite.sql");
pub const DATA: &str = include_str!("../fixtures/shop_sqlite_data.sql");

pub struct TestDb {
    _dir: tempfile::TempDir,
    pub path: std::path::PathBuf,
    pub url: String,
}

impl TestDb {
    pub fn create(name: &str) -> TestDb {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join(format!("{name}.db"));
        TestDb {
            url: format!("sqlite:{}", path.display()),
            path,
            _dir: dir,
        }
    }

    pub async fn run_script(&self, sql: &str) {
        let options = SqliteConnectOptions::from_str(&self.url)
            .expect("valid url")
            .create_if_missing(true);
        let mut conn = SqliteConnection::connect_with(&options)
            .await
            .expect("open database");
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&mut conn)
            .await
            .unwrap_or_else(|e| panic!("script runs: {e}\n{sql}"));
    }

    pub async fn load_fixture(&self) {
        self.run_script(FIXTURE).await;
    }

    pub async fn load_data(&self) {
        self.run_script(DATA).await;
    }
}
