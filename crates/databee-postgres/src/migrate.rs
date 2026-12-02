//! The target side of a migration with data: schema and post steps, batches with `COPY`,
//! and the progress table that makes a batch and its checkpoint one transaction.
//!
//! Progress lives in `databee_migration.progress` of the target database, one row per item
//! (`schema`, `table:<schema.table>`, `post:<n>`). A batch is written with `COPY` and its
//! row is upserted in the same transaction, so after any failure the row says exactly which
//! rows are in the table.

use std::time::Duration;

use databee_adapter::{AdapterError, Bound, TableWrite};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool, Row};

use crate::ddl::{literal, quote};
use crate::write::copy_text;

/// Schema of the progress table in the target database.
pub const PROGRESS_SCHEMA: &str = "databee_migration";

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

/// The progress of one item of a migration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgressRow {
    pub item: String,
    /// Primary key of the last row written (tables with a key).
    pub last_key: Option<Vec<Bound>>,
    pub rows_done: u64,
    pub complete: bool,
}

pub struct PgMigrationWriter {
    pool: PgPool,
}

const UPSERT: &str = "INSERT INTO databee_migration.progress \
     (migration, plan_hash, item, last_key, rows_done, complete, updated_at) \
     VALUES ($1, $2, $3, $4, $5, $6, now()) \
     ON CONFLICT (migration, item) DO UPDATE SET plan_hash = EXCLUDED.plan_hash, \
     last_key = EXCLUDED.last_key, rows_done = EXCLUDED.rows_done, \
     complete = EXCLUDED.complete, updated_at = now()";

async fn upsert(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    migration: &str,
    hash: &str,
    row: &ProgressRow,
) -> Result<(), AdapterError> {
    let key = row
        .last_key
        .as_ref()
        .map(|k| serde_json::to_string(k).expect("keys serialize"));
    sqlx::query(UPSERT)
        .bind(migration)
        .bind(hash)
        .bind(&row.item)
        .bind(key)
        .bind(row.rows_done as i64)
        .bind(row.complete)
        .execute(&mut **tx)
        .await
        .map_err(query_err)?;
    Ok(())
}

async fn ensure_progress_table(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), AdapterError> {
    sqlx::raw_sql(
        "CREATE SCHEMA IF NOT EXISTS databee_migration; \
         CREATE TABLE IF NOT EXISTS databee_migration.progress (\
           migration text NOT NULL, plan_hash text NOT NULL, item text NOT NULL, \
           last_key text, rows_done bigint NOT NULL, complete boolean NOT NULL, \
           updated_at timestamptz NOT NULL, PRIMARY KEY (migration, item))",
    )
    .execute(&mut **tx)
    .await
    .map_err(query_err)?;
    Ok(())
}

impl PgMigrationWriter {
    /// Connects with `url`; `password` (if given) replaces any password in the URL.
    /// Error messages never contain `password`.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let scrub = |msg: String| match password {
            Some(p) if !p.is_empty() => msg.replace(p, "***"),
            _ => msg,
        };
        let mut options: PgConnectOptions = url
            .parse()
            .map_err(|e: sqlx::Error| AdapterError::Connection(scrub(e.to_string())))?;
        if let Some(p) = password {
            options = options.password(p);
        }
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(15))
            .connect_with(options)
            .await
            .map_err(|e| AdapterError::Connection(scrub(e.to_string())))?;
        Ok(PgMigrationWriter { pool })
    }

    /// The tables of `tables` (`(schema, table)`) that exist already.
    pub async fn existing_tables(
        &self,
        tables: &[(String, String)],
    ) -> Result<Vec<(String, String)>, AdapterError> {
        let mut found = Vec::new();
        for (schema, table) in tables {
            let name = format!("{}.{}", quote(schema), quote(table));
            let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
                .bind(&name)
                .fetch_one(&self.pool)
                .await
                .map_err(query_err)?;
            if exists {
                found.push((schema.clone(), table.clone()));
            }
        }
        Ok(found)
    }

    /// The progress rows of `migration`; `None` if the target has no progress table or no
    /// row of this migration. A row of another plan hash is an error.
    pub async fn progress(
        &self,
        migration: &str,
        hash: &str,
    ) -> Result<Option<Vec<ProgressRow>>, AdapterError> {
        let exists: bool =
            sqlx::query_scalar("SELECT to_regclass('databee_migration.progress') IS NOT NULL")
                .fetch_one(&self.pool)
                .await
                .map_err(query_err)?;
        if !exists {
            return Ok(None);
        }
        let rows = sqlx::query(
            "SELECT plan_hash, item, last_key, rows_done, complete \
             FROM databee_migration.progress WHERE migration = $1 ORDER BY item",
        )
        .bind(migration)
        .fetch_all(&self.pool)
        .await
        .map_err(query_err)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut out = Vec::new();
        for row in rows {
            let plan_hash: String = row.try_get(0).map_err(query_err)?;
            if plan_hash != hash {
                return Err(AdapterError::Query(format!(
                    "the progress of migration `{migration}` in the target belongs to another plan hash ({})",
                    &plan_hash[..plan_hash.len().min(8)]
                )));
            }
            let key: Option<String> = row.try_get(2).map_err(query_err)?;
            let rows_done: i64 = row.try_get(3).map_err(query_err)?;
            out.push(ProgressRow {
                item: row.try_get(1).map_err(query_err)?,
                last_key: key
                    .map(|k| serde_json::from_str(&k))
                    .transpose()
                    .map_err(|e| AdapterError::Query(format!("unreadable checkpoint key: {e}")))?,
                rows_done: rows_done as u64,
                complete: row.try_get(4).map_err(query_err)?,
            });
        }
        Ok(Some(out))
    }

    /// Creates the progress table, runs `sqls` and records `item` as complete, in one
    /// transaction.
    pub async fn run_schema(
        &self,
        migration: &str,
        hash: &str,
        item: &str,
        sqls: &[String],
    ) -> Result<(), AdapterError> {
        let mut tx = self.pool.begin().await.map_err(query_err)?;
        ensure_progress_table(&mut tx).await?;
        for sql in sqls {
            sqlx::raw_sql(AssertSqlSafe(sql.clone()))
                .execute(&mut *tx)
                .await
                .map_err(query_err)?;
        }
        let row = ProgressRow {
            item: item.to_owned(),
            last_key: None,
            rows_done: 0,
            complete: true,
        };
        upsert(&mut tx, migration, hash, &row).await?;
        tx.commit().await.map_err(query_err)
    }

    /// Runs `sqls` and records `item` as complete, in one transaction.
    pub async fn run_step(
        &self,
        migration: &str,
        hash: &str,
        item: &str,
        sqls: &[String],
    ) -> Result<(), AdapterError> {
        let mut tx = self.pool.begin().await.map_err(query_err)?;
        for sql in sqls {
            sqlx::raw_sql(AssertSqlSafe(sql.clone()))
                .execute(&mut *tx)
                .await
                .map_err(query_err)?;
        }
        let row = ProgressRow {
            item: item.to_owned(),
            last_key: None,
            rows_done: 0,
            complete: true,
        };
        upsert(&mut tx, migration, hash, &row).await?;
        tx.commit().await.map_err(query_err)
    }

    /// Empties `table` and resets its progress row, in one transaction.
    pub async fn reset_table(
        &self,
        migration: &str,
        hash: &str,
        table: &TableWrite,
        item: &str,
    ) -> Result<(), AdapterError> {
        let mut tx = self.pool.begin().await.map_err(query_err)?;
        sqlx::raw_sql(AssertSqlSafe(format!(
            "TRUNCATE {}.{}",
            quote(&table.schema),
            quote(&table.table)
        )))
        .execute(&mut *tx)
        .await
        .map_err(query_err)?;
        let row = ProgressRow {
            item: item.to_owned(),
            last_key: None,
            rows_done: 0,
            complete: false,
        };
        upsert(&mut tx, migration, hash, &row).await?;
        tx.commit().await.map_err(query_err)
    }

    /// Writes `rows` with `COPY` and records `progress` in the same transaction: the rows
    /// and the checkpoint are there together or not at all. `time_zone` is the session time
    /// zone for the batch (`SET LOCAL`), for `timestamptz` values without an offset.
    pub async fn write_batch(
        &self,
        migration: &str,
        hash: &str,
        table: &TableWrite,
        rows: &[Vec<Option<String>>],
        time_zone: Option<&str>,
        progress: &ProgressRow,
    ) -> Result<u64, AdapterError> {
        let mut tx = self.pool.begin().await.map_err(query_err)?;
        if let Some(zone) = time_zone {
            sqlx::raw_sql(AssertSqlSafe(format!(
                "SET LOCAL TimeZone = {}",
                literal(zone)
            )))
            .execute(&mut *tx)
            .await
            .map_err(query_err)?;
        }
        let mut written = 0;
        if !rows.is_empty() {
            let columns: Vec<String> = table.columns.iter().map(|c| quote(c)).collect();
            let statement = format!(
                "COPY {}.{} ({}) FROM STDIN",
                quote(&table.schema),
                quote(&table.table),
                columns.join(", ")
            );
            let data = copy_text(table.columns.len(), rows)?;
            let mut copy = tx.copy_in_raw(&statement).await.map_err(query_err)?;
            if let Err(e) = copy.send(data.as_slice()).await {
                let _ = copy.abort("write failed").await;
                return Err(query_err(e));
            }
            written = copy.finish().await.map_err(query_err)?;
        }
        upsert(&mut tx, migration, hash, progress).await?;
        tx.commit().await.map_err(query_err)?;
        Ok(written)
    }

    /// Removes the progress of `migration`, and the progress table with the last migration.
    pub async fn finish(&self, migration: &str) -> Result<(), AdapterError> {
        let mut tx = self.pool.begin().await.map_err(query_err)?;
        let exists: bool =
            sqlx::query_scalar("SELECT to_regclass('databee_migration.progress') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await
                .map_err(query_err)?;
        if exists {
            sqlx::query("DELETE FROM databee_migration.progress WHERE migration = $1")
                .bind(migration)
                .execute(&mut *tx)
                .await
                .map_err(query_err)?;
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM databee_migration.progress")
                .fetch_one(&mut *tx)
                .await
                .map_err(query_err)?;
            if left == 0 {
                sqlx::raw_sql("DROP SCHEMA databee_migration CASCADE")
                    .execute(&mut *tx)
                    .await
                    .map_err(query_err)?;
            }
        }
        tx.commit().await.map_err(query_err)
    }
}
