//! Streaming table reads in one `REPEATABLE READ, READ ONLY` transaction.

use std::time::Duration;

use databee_adapter::{AdapterError, DataReader, RowOrder, RowSink, SequenceState, TableRead};
use futures_util::StreamExt;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Postgres, Row, Transaction};

use crate::ddl::quote;

/// Session settings that make the text form of every value reproducible.
const SESSION: &str = "SET LOCAL TimeZone = 'UTC'; \
     SET LOCAL DateStyle = 'ISO'; \
     SET LOCAL IntervalStyle = 'iso_8601'; \
     SET LOCAL extra_float_digits = 3; \
     SET LOCAL bytea_output = 'hex'";

pub struct PgDataReader {
    tx: Transaction<'static, Postgres>,
}

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

impl PgDataReader {
    /// Connects with `url` (`password`, if given, replaces any password in it) and opens
    /// the read transaction. Error messages never contain `password`.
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
        let mut tx = pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .await
            .map_err(query_err)?;
        sqlx::raw_sql(SESSION)
            .execute(&mut *tx)
            .await
            .map_err(query_err)?;
        Ok(PgDataReader { tx })
    }

    /// Ends the transaction; nothing was written, so this only releases the snapshot.
    pub async fn finish(self) -> Result<(), AdapterError> {
        self.tx.rollback().await.map_err(query_err)
    }
}

impl PgDataReader {
    /// `(schema, table, constraint, validated)` of the foreign keys of `schemas`, sorted.
    pub async fn foreign_key_states(
        &mut self,
        schemas: &[String],
    ) -> Result<Vec<(String, String, String, bool)>, AdapterError> {
        let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
            "SELECT n.nspname::text, c.relname::text, k.conname::text, k.convalidated \
             FROM pg_constraint k \
             JOIN pg_class c ON c.oid = k.conrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE k.contype = 'f' ORDER BY 1, 2, 3",
        )
        .fetch_all(&mut *self.tx)
        .await
        .map_err(query_err)?;
        Ok(rows
            .into_iter()
            .filter(|(s, _, _, _)| schemas.contains(s))
            .collect())
    }

    /// The state of the sequence behind `column` (serial or identity), if it has one.
    pub async fn column_sequence(
        &mut self,
        schema: &str,
        table: &str,
        column: &str,
    ) -> Result<Option<SequenceState>, AdapterError> {
        let qualified = format!("{}.{}", quote(schema), quote(table));
        let name: Option<String> = sqlx::query_scalar("SELECT pg_get_serial_sequence($1, $2)")
            .bind(&qualified)
            .bind(column)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(query_err)?;
        let Some(name) = name else { return Ok(None) };
        let sql = format!("SELECT last_value, is_called FROM {name}");
        let (last_value, is_called): (i64, bool) = sqlx::query_as(AssertSqlSafe(sql))
            .fetch_one(&mut *self.tx)
            .await
            .map_err(query_err)?;
        let (seq_schema, seq_name) =
            name.split_once('.')
                .map_or((schema.to_owned(), name.clone()), |(a, b)| {
                    (
                        a.trim_matches('"').to_owned(),
                        b.trim_matches('"').to_owned(),
                    )
                });
        Ok(Some(SequenceState {
            schema: seq_schema,
            name: seq_name,
            table_schema: schema.to_owned(),
            table: table.to_owned(),
            last_value,
            is_called,
        }))
    }
}

/// `SELECT "a"::text, … FROM "s"."t" ORDER BY …`
fn select_sql(t: &TableRead) -> Result<String, AdapterError> {
    // The aliases matter: `"id"::text` is itself called `id`, and `ORDER BY "id"` would sort
    // by that output column, as text, instead of by the column.
    let columns: Vec<String> = t
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}::text AS \"__databee_c{i}\"", quote(c)))
        .collect();
    let order: Vec<String> = match &t.order {
        RowOrder::Columns(cols) => cols.iter().map(|c| quote(c)).collect(),
        RowOrder::AllColumns => t
            .columns
            .iter()
            .map(|c| format!("{}::text COLLATE \"C\"", quote(c)))
            .collect(),
    };
    let order = if order.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    let filter = t
        .page
        .where_sql(&t.order, &|c| quote(c), &|v| crate::ddl::literal(v))?;
    Ok(format!(
        "SELECT {} FROM {}.{}{filter}{order}{}",
        columns.join(", "),
        quote(&t.schema),
        quote(&t.table),
        t.page.limit_sql()
    ))
}

impl DataReader for PgDataReader {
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
        let sql = format!("SELECT count(*) FROM {}.{}", quote(schema), quote(table));
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut *self.tx)
            .await
            .map_err(query_err)?;
        Ok(n as u64)
    }

    async fn read_sequences(
        &mut self,
        tables: &[(String, String)],
    ) -> Result<Vec<SequenceState>, AdapterError> {
        let owned: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT sn.nspname::text, s.relname::text, tn.nspname::text, t.relname::text \
             FROM pg_depend d \
             JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' \
             JOIN pg_namespace sn ON sn.oid = s.relnamespace \
             JOIN pg_class t ON t.oid = d.refobjid \
             JOIN pg_namespace tn ON tn.oid = t.relnamespace \
             WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass \
               AND d.deptype IN ('a', 'i') AND d.refobjsubid > 0 \
             ORDER BY 3, 4, 1, 2",
        )
        .fetch_all(&mut *self.tx)
        .await
        .map_err(query_err)?;
        let mut out = Vec::new();
        for (schema, name, table_schema, table) in owned {
            if !tables
                .iter()
                .any(|(s, t)| *s == table_schema && *t == table)
            {
                continue;
            }
            let sql = format!(
                "SELECT last_value, is_called FROM {}.{}",
                quote(&schema),
                quote(&name)
            );
            let (last_value, is_called): (i64, bool) = sqlx::query_as(AssertSqlSafe(sql))
                .fetch_one(&mut *self.tx)
                .await
                .map_err(query_err)?;
            out.push(SequenceState {
                schema,
                name,
                table_schema,
                table,
                last_value,
                is_called,
            });
        }
        out.sort();
        Ok(out)
    }
}
