//! Streaming table reads in one read transaction.

use std::time::Duration;

use databee_adapter::{AdapterError, DataReader, RowSink, SequenceState, TableRead};
use futures_util::StreamExt;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{AssertSqlSafe, Row, Sqlite, Transaction};
use std::str::FromStr;

use crate::select::select_sql;

pub struct SqliteDataReader {
    tx: Transaction<'static, Sqlite>,
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

impl SqliteDataReader {
    /// Opens the database of `url` read-only and starts a read transaction: every table read
    /// through this reader sees the same state, even if another connection writes meanwhile
    /// (in WAL mode; in rollback-journal mode a writer waits).
    pub async fn connect(url: &str) -> Result<Self, AdapterError> {
        let options = SqliteConnectOptions::from_str(url)
            .map_err(|e| AdapterError::Connection(e.to_string()))?
            .read_only(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(15))
            .connect_with(options)
            .await
            .map_err(|e| AdapterError::Connection(e.to_string()))?;
        let mut tx = pool.begin().await.map_err(query_err)?;
        // The snapshot starts with the first read; take it now.
        sqlx::query("SELECT count(*) FROM sqlite_schema")
            .fetch_one(&mut *tx)
            .await
            .map_err(query_err)?;
        Ok(SqliteDataReader { tx })
    }

    pub async fn finish(self) -> Result<(), AdapterError> {
        self.tx.rollback().await.map_err(query_err)
    }
}

impl DataReader for SqliteDataReader {
    async fn read_table(
        &mut self,
        table: &TableRead,
        sink: RowSink<'_>,
    ) -> Result<u64, AdapterError> {
        let sql = select_sql(table)?;
        let mut rows = sqlx::query(AssertSqlSafe(sql)).fetch(&mut *self.tx);
        let mut count = 0u64;
        while let Some(row) = rows.next().await {
            let row = row.map_err(query_err)?;
            let mut values: Vec<Option<&str>> = Vec::with_capacity(table.columns.len());
            for i in 0..table.columns.len() {
                values.push(row.try_get::<Option<&str>, _>(i).map_err(query_err)?);
            }
            sink(&values)?;
            count += 1;
        }
        Ok(count)
    }

    async fn count_rows(&mut self, schema: &str, table: &str) -> Result<u64, AdapterError> {
        let quote = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
        let sql = format!("SELECT COUNT(*) FROM {}.{}", quote(schema), quote(table));
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut *self.tx)
            .await
            .map_err(query_err)?;
        Ok(n as u64)
    }

    /// SQLite has no sequences; `AUTOINCREMENT` counters live in `sqlite_sequence` and are not read.
    async fn read_sequences(
        &mut self,
        _tables: &[(String, String)],
    ) -> Result<Vec<SequenceState>, AdapterError> {
        Ok(Vec::new())
    }
}
