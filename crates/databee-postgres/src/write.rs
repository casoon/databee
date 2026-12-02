//! Batched table writes with `COPY … FROM STDIN` (text format).

use std::time::Duration;

use databee_adapter::{AdapterError, DataWriter, TableWrite};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, postgres::PgPoolCopyExt};

use crate::ddl::quote;

fn query_err(e: sqlx::Error) -> AdapterError {
    AdapterError::Query(e.to_string())
}

pub struct PgDataWriter {
    pool: PgPool,
}

impl PgDataWriter {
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
        Ok(PgDataWriter { pool })
    }

    pub fn new(pool: PgPool) -> Self {
        PgDataWriter { pool }
    }
}

impl DataWriter for PgDataWriter {
    async fn write_batch(
        &mut self,
        table: &TableWrite,
        rows: &[Vec<Option<String>>],
    ) -> Result<u64, AdapterError> {
        if rows.is_empty() {
            return Ok(0);
        }
        let columns: Vec<String> = table.columns.iter().map(|c| quote(c)).collect();
        let statement = format!(
            "COPY {}.{} ({}) FROM STDIN",
            quote(&table.schema),
            quote(&table.table),
            columns.join(", ")
        );
        let data = copy_text(table.columns.len(), rows)?;
        let mut copy = self.pool.copy_in_raw(&statement).await.map_err(query_err)?;
        if let Err(e) = copy.send(data.as_slice()).await {
            let _ = copy.abort("write failed").await;
            return Err(query_err(e));
        }
        copy.finish().await.map_err(query_err)
    }
}

/// The rows in `COPY` text format: tab separated, `\N` for NULL, backslash escapes.
pub(crate) fn copy_text(
    columns: usize,
    rows: &[Vec<Option<String>>],
) -> Result<Vec<u8>, AdapterError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4];
    for row in rows {
        if row.len() != columns {
            return Err(AdapterError::Query(format!(
                "a row has {} values, the table write names {columns} columns",
                row.len()
            )));
        }
        for (i, value) in row.iter().enumerate() {
            if i > 0 {
                out.push(b'\t');
            }
            let Some(text) = value else {
                out.extend_from_slice(b"\\N");
                continue;
            };
            for ch in text.chars() {
                match ch {
                    '\\' => out.extend_from_slice(b"\\\\"),
                    '\t' => out.extend_from_slice(b"\\t"),
                    '\n' => out.extend_from_slice(b"\\n"),
                    '\r' => out.extend_from_slice(b"\\r"),
                    '\u{8}' => out.extend_from_slice(b"\\b"),
                    '\u{c}' => out.extend_from_slice(b"\\f"),
                    '\u{b}' => out.extend_from_slice(b"\\v"),
                    c => out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()),
                }
            }
        }
        out.push(b'\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nulls_and_escapes() {
        let rows = vec![vec![
            Some("a\tb\nc\\".to_owned()),
            None,
            Some(String::new()),
        ]];
        let text = copy_text(3, &rows).unwrap();
        assert_eq!(String::from_utf8(text).unwrap(), "a\\tb\\nc\\\\\t\\N\t\n");
    }

    #[test]
    fn a_short_row_is_an_error() {
        assert!(copy_text(2, &[vec![None]]).is_err());
    }
}
