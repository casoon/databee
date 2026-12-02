//! Streaming table reads in one consistent-snapshot, read-only transaction.

use std::collections::BTreeMap;

use databee_adapter::{AdapterError, DataReader, RowSink, SequenceState, TableRead};
use futures_util::StreamExt;
use sqlx::{AssertSqlSafe, MySql, Row, Transaction};

use crate::introspect::connect_pool;
use crate::select::select_sql;

pub struct MysqlDataReader {
    tx: Transaction<'static, MySql>,
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

impl MysqlDataReader {
    /// Connects with `url` (`password`, if given, replaces any password in it) and opens
    /// the snapshot. Error messages never contain `password`. The session runs in UTC, so
    /// `TIMESTAMP` values are UTC. MyISAM tables are not part of the snapshot.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let pool = connect_pool(url, password, 1).await?;
        sqlx::query("SET SESSION time_zone = '+00:00'")
            .execute(&pool)
            .await
            .map_err(query_err)?;
        let tx = pool
            .begin_with("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
            .await
            .map_err(query_err)?;
        Ok(MysqlDataReader { tx })
    }

    /// Ends the transaction; nothing was written, so this only releases the snapshot.
    pub async fn finish(self) -> Result<(), AdapterError> {
        self.tx.rollback().await.map_err(query_err)
    }
}

impl DataReader for MysqlDataReader {
    async fn read_table(
        &mut self,
        table: &TableRead,
        sink: RowSink<'_>,
    ) -> Result<u64, AdapterError> {
        let rows = sqlx::query(
            "SELECT COLUMN_NAME, DATA_TYPE FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
        )
        .bind(&table.schema)
        .bind(&table.table)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(query_err)?;
        let mut types: BTreeMap<String, String> = BTreeMap::new();
        for row in &rows {
            let name: String = row.try_get(0).map_err(query_err)?;
            let ty: String = row.try_get(1).map_err(query_err)?;
            types.insert(name, ty);
        }
        let sql = select_sql(table, &|c| types.get(c).cloned().unwrap_or_default())?;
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
        let sql = format!(
            "SELECT COUNT(*) FROM {}.{}",
            crate::ddl::quote(schema),
            crate::ddl::quote(table)
        );
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut *self.tx)
            .await
            .map_err(query_err)?;
        Ok(n as u64)
    }

    /// MySQL and MariaDB keep no sequence objects for columns; `AUTO_INCREMENT` counters are
    /// not read, the importing server continues after the largest imported value.
    async fn read_sequences(
        &mut self,
        _tables: &[(String, String)],
    ) -> Result<Vec<SequenceState>, AdapterError> {
        Ok(Vec::new())
    }
}
