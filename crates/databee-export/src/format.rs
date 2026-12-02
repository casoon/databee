//! Row formatting for csv, ndjson, sql-insert and sql-copy.

use std::io::Write;

use databee_model::{DataFormat, LogicalType};

use crate::INSERT_BATCH;
use crate::pgtext::{
    Node, bytea_to_base64, is_plain_number, json_compact, parse_array, to_rfc3339,
};

/// How a value is formatted, derived from the logical type of its column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Float,
    /// `numeric`: exact, so a string in JSON.
    Decimal,
    /// Text and everything that is written as it is read (uuid, date, time, interval, enum,
    /// native types).
    Text,
    Bytes,
    Json,
    Timestamp {
        tz: bool,
    },
    Array(Box<Kind>),
}

pub fn kind_of(ty: &LogicalType) -> Kind {
    match ty {
        LogicalType::Bool => Kind::Bool,
        LogicalType::Int { .. } => Kind::Int,
        LogicalType::Float { .. } => Kind::Float,
        LogicalType::Decimal { .. } => Kind::Decimal,
        LogicalType::Bytes => Kind::Bytes,
        LogicalType::Json => Kind::Json,
        LogicalType::Timestamp { tz } => Kind::Timestamp { tz: *tz },
        LogicalType::Array { item } => Kind::Array(Box::new(kind_of(item))),
        _ => Kind::Text,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub kind: Kind,
}

/// The SQL of the SQL formats: quoting, string literals and the literals of binary values.
/// The rows must come from a reader of the same dialect (see the readers' text forms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SqlDialect {
    #[default]
    Postgres,
    Mysql,
    Sqlite,
    Mssql,
}

/// Formats the rows of one table in one format. The caller feeds it the rows in order and
/// passes the bytes on; the writer holds only the state of the current `INSERT` batch.
pub struct TableWriter {
    format: DataFormat,
    dialect: SqlDialect,
    schema: String,
    table: String,
    columns: Vec<Column>,
    overriding: bool,
    in_batch: usize,
    sequences: Vec<SequenceValue>,
}

/// A sequence owned by a column of the table and its state at the time of the read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceValue {
    pub schema: String,
    pub name: String,
    pub last_value: i64,
    pub is_called: bool,
    /// Set for a sequence that a generated table owns through this column: `setval` finds it
    /// with `pg_get_serial_sequence`, so no sequence name has to be guessed (`schema` and
    /// `name` then only label it).
    pub owned_by_column: Option<String>,
}

fn quote(name: &str, dialect: SqlDialect) -> String {
    match dialect {
        SqlDialect::Mysql => format!("`{}`", name.replace('`', "``")),
        SqlDialect::Mssql => format!("[{}]", name.replace(']', "]]")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

impl TableWriter {
    /// `overriding_system_value`: the table has `GENERATED ALWAYS` identity columns that the
    /// `sql-insert` statements write explicitly.
    pub fn new(
        format: DataFormat,
        schema: &str,
        table: &str,
        columns: Vec<Column>,
        overriding_system_value: bool,
    ) -> Self {
        TableWriter {
            format,
            dialect: SqlDialect::Postgres,
            schema: schema.to_owned(),
            table: table.to_owned(),
            columns,
            overriding: overriding_system_value,
            in_batch: 0,
            sequences: Vec::new(),
        }
    }

    /// Writes the SQL formats for `dialect`; the default is PostgreSQL.
    pub fn with_dialect(mut self, dialect: SqlDialect) -> Self {
        self.dialect = dialect;
        self
    }

    fn table_ref(&self) -> String {
        format!(
            "{}.{}",
            quote(&self.schema, self.dialect),
            quote(&self.table, self.dialect)
        )
    }

    /// Sequences whose `setval` closes the SQL formats, so that a re-import continues
    /// after the imported maximum.
    pub fn set_sequences(&mut self, sequences: Vec<SequenceValue>) {
        self.sequences = sequences;
    }

    fn setvals(&self, out: &mut Vec<u8>) {
        for q in &self.sequences {
            if let Some(column) = &q.owned_by_column {
                let table = self.table_ref().replace('\'', "''");
                let column = column.replace('\'', "''");
                let _ = writeln!(
                    out,
                    "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence('{table}', '{column}'), {}, {});",
                    q.last_value, q.is_called
                );
                continue;
            }
            let name = format!(
                "{}.{}",
                quote(&q.schema, self.dialect),
                quote(&q.name, self.dialect)
            )
            .replace('\'', "''");
            let _ = writeln!(
                out,
                "SELECT pg_catalog.setval('{name}', {}, {});",
                q.last_value, q.is_called
            );
        }
    }

    fn column_list(&self) -> String {
        let names: Vec<String> = self
            .columns
            .iter()
            .map(|c| quote(&c.name, self.dialect))
            .collect();
        names.join(", ")
    }

    /// What comes before the first row: the CSV header or the `COPY` statement.
    pub fn begin(&mut self, out: &mut Vec<u8>) {
        match self.format {
            DataFormat::Csv => {
                for (i, c) in self.columns.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    csv_field(Some(&c.name), out);
                }
                out.extend_from_slice(b"\r\n");
            }
            DataFormat::SqlCopy => {
                let _ = writeln!(
                    out,
                    "COPY {} ({}) FROM stdin;",
                    self.table_ref(),
                    self.column_list()
                );
            }
            DataFormat::SqlInsert if self.overriding && self.dialect == SqlDialect::Mssql => {
                let _ = writeln!(out, "SET IDENTITY_INSERT {} ON;", self.table_ref());
            }
            DataFormat::Ndjson | DataFormat::SqlInsert => {}
        }
    }

    /// One row; `values` has one entry per column, `None` for NULL.
    pub fn row(&mut self, values: &[Option<&str>], out: &mut Vec<u8>) {
        debug_assert_eq!(values.len(), self.columns.len());
        match self.format {
            DataFormat::Csv => {
                for (i, (c, v)) in self.columns.iter().zip(values).enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    match (v, &c.kind) {
                        (Some("t" | "1"), Kind::Bool) => csv_field(Some("true"), out),
                        (Some("f" | "0"), Kind::Bool) => csv_field(Some("false"), out),
                        _ => csv_field(*v, out),
                    }
                }
                out.extend_from_slice(b"\r\n");
            }
            DataFormat::Ndjson => {
                out.push(b'{');
                for (i, (c, v)) in self.columns.iter().zip(values).enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    json_string(&c.name, out);
                    out.push(b':');
                    match v {
                        None => out.extend_from_slice(b"null"),
                        Some(text) => json_value(&c.kind, text, out),
                    }
                }
                out.extend_from_slice(b"}\n");
            }
            DataFormat::SqlInsert => {
                if self.in_batch == 0 {
                    let _ = write!(
                        out,
                        "INSERT INTO {} ({}){} VALUES\n  (",
                        self.table_ref(),
                        self.column_list(),
                        if self.overriding && self.dialect == SqlDialect::Postgres {
                            " OVERRIDING SYSTEM VALUE"
                        } else {
                            ""
                        }
                    );
                } else {
                    out.extend_from_slice(b",\n  (");
                }
                for (i, (c, v)) in self.columns.iter().zip(values).enumerate() {
                    if i > 0 {
                        out.extend_from_slice(b", ");
                    }
                    match v {
                        None => out.extend_from_slice(b"NULL"),
                        Some(text) => sql_value(&c.kind, text, self.dialect, out),
                    }
                }
                out.push(b')');
                self.in_batch += 1;
                if self.in_batch == INSERT_BATCH {
                    out.extend_from_slice(b";\n");
                    self.in_batch = 0;
                }
            }
            DataFormat::SqlCopy => {
                for (i, v) in values.iter().enumerate() {
                    if i > 0 {
                        out.push(b'\t');
                    }
                    match v {
                        None => out.extend_from_slice(b"\\N"),
                        Some(text) => copy_text(text, out),
                    }
                }
                out.push(b'\n');
            }
        }
    }

    /// What comes after the last row: closes the open `INSERT` or the `COPY` data.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        match self.format {
            DataFormat::SqlInsert => {
                if self.in_batch > 0 {
                    out.extend_from_slice(b";\n");
                    self.in_batch = 0;
                }
                if self.overriding && self.dialect == SqlDialect::Mssql {
                    let _ = writeln!(out, "SET IDENTITY_INSERT {} OFF;", self.table_ref());
                }
                self.setvals(out);
            }
            DataFormat::SqlCopy => {
                out.extend_from_slice(b"\\.\n");
                self.setvals(out);
            }
            _ => {}
        }
    }
}

/// RFC 4180: NULL is an empty field, the empty string is `""`.
fn csv_field(value: Option<&str>, out: &mut Vec<u8>) {
    match value {
        None => {}
        Some("") => out.extend_from_slice(b"\"\""),
        Some(s) if s.contains([',', '"', '\r', '\n']) => {
            out.push(b'"');
            out.extend_from_slice(s.replace('"', "\"\"").as_bytes());
            out.push(b'"');
        }
        Some(s) => out.extend_from_slice(s.as_bytes()),
    }
}

fn json_string(s: &str, out: &mut Vec<u8>) {
    serde_json::to_writer(&mut *out, s).expect("writing to memory");
}

fn json_value(kind: &Kind, text: &str, out: &mut Vec<u8>) {
    match kind {
        Kind::Bool => match text {
            "t" | "true" | "1" => out.extend_from_slice(b"true"),
            "f" | "false" | "0" => out.extend_from_slice(b"false"),
            _ => json_string(text, out),
        },
        Kind::Int if is_plain_number(text) => out.extend_from_slice(text.as_bytes()),
        // NaN and the infinities have no JSON spelling.
        Kind::Float if is_plain_number(text) => out.extend_from_slice(text.as_bytes()),
        Kind::Bytes => match bytea_to_base64(text) {
            Some(b64) => json_string(&b64, out),
            None => json_string(text, out),
        },
        Kind::Json => out.extend_from_slice(json_compact(text).as_bytes()),
        Kind::Timestamp { tz } => match to_rfc3339(text, *tz) {
            Some(t) => json_string(&t, out),
            None => json_string(text, out),
        },
        Kind::Array(item) => match parse_array(text) {
            Some(node) => json_node(item, &node, out),
            None => json_string(text, out),
        },
        _ => json_string(text, out),
    }
}

fn json_node(item: &Kind, node: &Node, out: &mut Vec<u8>) {
    match node {
        Node::Null => out.extend_from_slice(b"null"),
        Node::Item(text) => json_value(item, text, out),
        Node::List(items) => {
            out.push(b'[');
            for (i, n) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                json_node(item, n, out);
            }
            out.push(b']');
        }
    }
}

/// A SQL literal. PostgreSQL: strings with a backslash use the `E'…'` form, so the result does
/// not depend on `standard_conforming_strings`. MySQL escapes the backslash in `'…'`; SQLite
/// has no escapes.
fn sql_string(text: &str, dialect: SqlDialect, out: &mut Vec<u8>) {
    match dialect {
        SqlDialect::Postgres if text.contains('\\') => {
            out.extend_from_slice(b"E'");
            out.extend_from_slice(text.replace('\\', "\\\\").replace('\'', "''").as_bytes());
        }
        SqlDialect::Mysql => {
            out.push(b'\'');
            out.extend_from_slice(text.replace('\\', "\\\\").replace('\'', "''").as_bytes());
        }
        // A Unicode literal: without the `N` the text would pass through the code page.
        SqlDialect::Mssql => {
            out.extend_from_slice(b"N'");
            out.extend_from_slice(text.replace('\'', "''").as_bytes());
        }
        _ => {
            out.push(b'\'');
            out.extend_from_slice(text.replace('\'', "''").as_bytes());
        }
    }
    out.push(b'\'');
}

fn sql_value(kind: &Kind, text: &str, dialect: SqlDialect, out: &mut Vec<u8>) {
    let postgres = dialect == SqlDialect::Postgres;
    match kind {
        Kind::Bool if postgres && matches!(text, "t" | "true" | "1") => {
            out.extend_from_slice(b"true");
        }
        Kind::Bool if postgres && matches!(text, "f" | "false" | "0") => {
            out.extend_from_slice(b"false");
        }
        Kind::Bool if !postgres && matches!(text, "t" | "true" | "1") => out.push(b'1'),
        Kind::Bool if !postgres && matches!(text, "f" | "false" | "0") => out.push(b'0'),
        Kind::Int | Kind::Float | Kind::Decimal if is_plain_number(text) => {
            out.extend_from_slice(text.as_bytes());
        }
        // SQL Server takes binary literals as `0x…`.
        Kind::Bytes if dialect == SqlDialect::Mssql && text.starts_with("\\x") => {
            out.extend_from_slice(format!("0x{}", &text[2..]).as_bytes());
        }
        // `\x` and hex digits is the text form of every reader; MySQL and SQLite want `X'…'`.
        Kind::Bytes if !postgres && text.starts_with("\\x") => {
            out.extend_from_slice(format!("X'{}'", &text[2..]).as_bytes());
        }
        // Offsets are always UTC (`+00`), which a MySQL or SQLite datetime literal does not take.
        Kind::Timestamp { tz: true } if !postgres && text.ends_with("+00") => {
            sql_string(&text[..text.len() - 3], dialect, out);
        }
        _ => sql_string(text, dialect, out),
    }
}

/// `COPY` text format: backslash, tab, newline and the other control characters are escaped.
fn copy_text(text: &str, out: &mut Vec<u8>) {
    let mut buf = [0u8; 4];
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
