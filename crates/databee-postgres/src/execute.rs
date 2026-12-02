//! Runs the steps of an ALTER plan against a database.

use std::time::Duration;

use databee_adapter::AdapterError;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};

use crate::introspect::PgIntrospector;

pub struct PgExecutor {
    pool: PgPool,
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

impl PgExecutor {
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
        Ok(PgExecutor { pool })
    }

    /// An introspector on the same connection settings.
    pub fn introspector(&self) -> PgIntrospector {
        PgIntrospector::new(self.pool.clone())
    }

    /// Runs the statements in order: all in one transaction if `transactional`,
    /// else one by one outside of any.
    pub async fn run(&self, sqls: &[&str], transactional: bool) -> Result<(), AdapterError> {
        if transactional {
            let mut tx = self.pool.begin().await.map_err(query_err)?;
            for sql in sqls {
                sqlx::raw_sql(AssertSqlSafe((*sql).to_owned()))
                    .execute(&mut *tx)
                    .await
                    .map_err(query_err)?;
            }
            tx.commit().await.map_err(query_err)
        } else {
            for sql in sqls {
                sqlx::raw_sql(AssertSqlSafe((*sql).to_owned()))
                    .execute(&self.pool)
                    .await
                    .map_err(query_err)?;
            }
            Ok(())
        }
    }

    /// `Some(valid)` if the index exists; an interrupted `CREATE INDEX CONCURRENTLY` leaves it invalid.
    pub async fn index_valid(
        &self,
        schema: &str,
        name: &str,
    ) -> Result<Option<bool>, AdapterError> {
        sqlx::query_scalar(
            "SELECT i.indisvalid FROM pg_index i \
             JOIN pg_class c ON c.oid = i.indexrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relname = $2",
        )
        .bind(schema)
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(query_err)
    }
}
