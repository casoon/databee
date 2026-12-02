//! Streaming table reads in one transaction that does not see later changes.
//!
//! SQL Server has no read-only transaction and no `REPEATABLE READ` snapshot. The reader uses
//! `SNAPSHOT` isolation (row versioning: a stable view, nobody is blocked) if the database
//! allows it (`ALLOW_SNAPSHOT_ISOLATION ON`), and `REPEATABLE READ` otherwise: rows that were
//! read stay unchanged, but writers wait for the reader and rows inserted meanwhile can
//! appear in a later table. The reader never changes a database setting.

use std::collections::BTreeMap;

use databee_adapter::{AdapterError, DataReader, RowSink, SequenceState, TableRead};
use futures_util::StreamExt;
use mssql_rs::{Client, ColumnValues};

use crate::ddl::{literal, quote};
use crate::introspect::{connect_client, query_err, rows};
use crate::select::{is_float, select_sql};
use crate::url::parse_url;

pub struct MssqlDataReader {
    // Boxed: the client is large and the reader is held in an enum with the other readers.
    client: Box<Client>,
    /// `SNAPSHOT` or `REPEATABLE READ`: what the transaction runs at.
    isolation: &'static str,
}

impl MssqlDataReader {
    /// Connects with `url` (`password`, if given, replaces any password in it) and opens
    /// the transaction. Error messages never contain `password`.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let target = parse_url(url, password)?;
        let mut client = connect_client(&target).await?;
        let state = rows(
            &mut client,
            "SELECT CAST(snapshot_isolation_state AS bigint) FROM sys.databases \
             WHERE database_id = DB_ID()"
                .to_owned(),
        )
        .await?;
        let snapshot = state
            .first()
            .and_then(|r| r.try_get::<i64, _>(0).ok().flatten())
            == Some(1);
        let isolation = if snapshot {
            "SNAPSHOT"
        } else {
            "REPEATABLE READ"
        };
        client
            .simple_query(format!(
                "SET TRANSACTION ISOLATION LEVEL {isolation}; SET LOCK_TIMEOUT 30000; BEGIN TRANSACTION"
            ))
            .await
            .map_err(query_err)?;
        Ok(MssqlDataReader {
            client: Box::new(client),
            isolation,
        })
    }

    /// The isolation level the reads run at: `SNAPSHOT` or `REPEATABLE READ`.
    pub fn isolation(&self) -> &'static str {
        self.isolation
    }

    /// Ends the transaction; nothing was written, so this only releases the snapshot or locks.
    pub async fn finish(mut self) -> Result<(), AdapterError> {
        self.client
            .simple_query("ROLLBACK TRANSACTION")
            .await
            .map_err(query_err)?;
        Ok(())
    }
}

impl DataReader for MssqlDataReader {
    async fn read_table(
        &mut self,
        table: &TableRead,
        sink: RowSink<'_>,
    ) -> Result<u64, AdapterError> {
        let object = literal(&format!("{}.{}", quote(&table.schema), quote(&table.table)));
        let found = rows(
            &mut self.client,
            format!(
                "SELECT c.name, \
                    CASE WHEN ty.is_user_defined = 1 AND ty.is_assembly_type = 0 THEN bt.name \
                         ELSE ty.name END \
                 FROM sys.columns c \
                 JOIN sys.types ty ON ty.user_type_id = c.user_type_id \
                 LEFT JOIN sys.types bt ON bt.user_type_id = c.system_type_id \
                 WHERE c.object_id = OBJECT_ID({object})"
            ),
        )
        .await?;
        let mut types: BTreeMap<String, String> = BTreeMap::new();
        for row in &found {
            let name = row
                .try_get::<String, _>(0)
                .map_err(query_err)?
                .unwrap_or_default();
            let ty = row
                .try_get::<String, _>(1)
                .map_err(query_err)?
                .unwrap_or_default();
            types.insert(name, ty);
        }
        let type_of = |c: &str| types.get(c).cloned().unwrap_or_default();
        let sql = select_sql(table, &type_of)?;
        let floats: Vec<bool> = table
            .columns
            .iter()
            .map(|c| is_float(&type_of(c)))
            .collect();
        let mut stream = self.client.simple_query_streamed(sql);
        let mut count = 0u64;
        while let Some(row) = stream.next().await {
            let row = row.map_err(query_err)?;
            let mut values: Vec<Option<String>> = Vec::with_capacity(floats.len());
            for (i, float) in floats.iter().enumerate() {
                values.push(if *float {
                    match row.raw_value(i) {
                        Some(ColumnValues::Float(f)) => Some(format!("{f:?}")),
                        Some(ColumnValues::Real(f)) => Some(format!("{f:?}")),
                        _ => None,
                    }
                } else {
                    row.try_get::<Option<String>, _>(i)
                        .map_err(query_err)?
                        .flatten()
                });
            }
            let refs: Vec<Option<&str>> = values.iter().map(Option::as_deref).collect();
            sink(&refs)?;
            count += 1;
        }
        Ok(count)
    }

    async fn count_rows(&mut self, schema: &str, table: &str) -> Result<u64, AdapterError> {
        let r = rows(
            &mut self.client,
            format!(
                "SELECT COUNT_BIG(*) FROM {}.{}",
                quote(schema),
                quote(table)
            ),
        )
        .await?;
        let n = r
            .first()
            .and_then(|r| r.try_get::<i64, _>(0).ok().flatten())
            .unwrap_or(0);
        Ok(n as u64)
    }

    /// Identity counters are not read: an importing server continues after the largest
    /// imported value, as with MySQL.
    async fn read_sequences(
        &mut self,
        _tables: &[(String, String)],
    ) -> Result<Vec<SequenceState>, AdapterError> {
        Ok(Vec::new())
    }
}
