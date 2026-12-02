//! Adapter traits and capability contracts. No driver, no async runtime.

use std::collections::BTreeMap;
use std::future::Future;

use databee_model::{Diagnostic, ForeignKey, Id, Project};
use serde::{Deserialize, Serialize};

mod ddl;
mod foreign;

pub use databee_model::Dialect;
pub use ddl::{DdlArtifact, Statement};
pub use foreign::{FOREIGN_EXPRESSION_RULE, FOREIGN_EXTENSION_RULE, foreign_findings};

/// Kinds of database objects an adapter can describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Namespace,
    Table,
    Column,
    PrimaryKey,
    UniqueKey,
    ForeignKey,
    Check,
    Default,
    EnumType,
    Index,
    PartialIndex,
    ExpressionIndex,
    Comment,
    Identity,
    GeneratedColumn,
    View,
    MaterializedView,
    Function,
    Trigger,
    Policy,
    Sequence,
    Partition,
    Extension,
    Domain,
    CompositeType,
    RangeType,
    FulltextIndex,
    SpatialIndex,
    PrefixIndex,
    UnsignedInt,
    SetType,
    /// Fields inside an object-typed field, each with its own type (documents).
    NestedField,
    /// A field that holds values of several types (documents).
    UnionField,
    /// An array-valued field, also of objects (documents).
    ArrayField,
    /// A field that may be absent from a record, distinct from `null` (documents).
    OptionalField,
}

impl Capability {
    pub const ALL: [Capability; 35] = [
        Capability::Namespace,
        Capability::Table,
        Capability::Column,
        Capability::PrimaryKey,
        Capability::UniqueKey,
        Capability::ForeignKey,
        Capability::Check,
        Capability::Default,
        Capability::EnumType,
        Capability::Index,
        Capability::PartialIndex,
        Capability::ExpressionIndex,
        Capability::Comment,
        Capability::Identity,
        Capability::GeneratedColumn,
        Capability::View,
        Capability::MaterializedView,
        Capability::Function,
        Capability::Trigger,
        Capability::Policy,
        Capability::Sequence,
        Capability::Partition,
        Capability::Extension,
        Capability::Domain,
        Capability::CompositeType,
        Capability::RangeType,
        Capability::FulltextIndex,
        Capability::SpatialIndex,
        Capability::PrefixIndex,
        Capability::UnsignedInt,
        Capability::SetType,
        Capability::NestedField,
        Capability::UnionField,
        Capability::ArrayField,
        Capability::OptionalField,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Full,
    Partial { note: String },
    None,
}

pub type CapabilitySet = BTreeMap<Capability, Support>;

/// Catalog identity of one model object in the source database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogRef {
    /// OID of the object; for a column, the OID of its table. `0` means the database has no
    /// stable catalog identity (MySQL, SQLite): such objects are matched by name only.
    pub oid: u32,
    pub qualified_name: String,
    /// Column number (`attnum`), for columns only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attnum: Option<i16>,
}

/// Model ID to catalog reference, kept outside the schema files.
pub type CatalogRefs = BTreeMap<Id, CatalogRef>;

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("connection failed: {0}")]
    Connection(String),
    #[error("catalog query failed: {0}")]
    Query(String),
}

pub trait DatabaseAdapter {
    fn dialect(&self) -> Dialect;
    fn capabilities(&self) -> CapabilitySet;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntrospectOptions {
    /// Restrict to these namespaces; `None` reads all user namespaces.
    pub namespaces: Option<Vec<String>>,
}

/// A foreign key whose target table was not read (e.g. outside the selected
/// namespaces). `foreign_key.target_entity` and `target_fields` are placeholders;
/// the target is identified by name.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalForeignKey {
    /// The entity owning the foreign key.
    pub owner: Id,
    pub foreign_key: ForeignKey,
    pub target_namespace: String,
    pub target_entity: String,
    pub target_fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Introspection {
    pub project: Project,
    pub diagnostics: Vec<Diagnostic>,
    pub catalog_refs: CatalogRefs,
    pub external_foreign_keys: Vec<ExternalForeignKey>,
}

pub trait SchemaIntrospector {
    fn introspect(
        &self,
        opts: &IntrospectOptions,
    ) -> impl Future<Output = Result<Introspection, AdapterError>> + Send;
}

/// One table to read: the columns in output order and how to sort the rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRead {
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
    pub order: RowOrder,
    /// Which part of the ordered rows to read; the default reads all of them.
    pub page: Page,
}

/// A key value in the text form the reader delivers it, to continue a read after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Bound {
    /// An integer or decimal; written into the query as a number (digits, sign, `.`, `e`).
    Number(String),
    /// Anything else; written as a quoted string.
    Text(String),
}

/// A condition rows must meet to be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    /// A SQL predicate in the text form of the source dialect, sent to the server as written
    /// (in parentheses, inside the read-only transaction).
    Sql(String),
    /// The columns equal one of the rows of values: `(a, b) IN ((1, 'x'), (2, 'y'))`.
    In {
        columns: Vec<String>,
        rows: Vec<Vec<Bound>>,
    },
}

/// A slice of an ordered table read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// Only rows that meet all of these.
    pub filters: Vec<Filter>,
    /// Only rows after this primary key (keyset pagination); needs `RowOrder::Columns` with
    /// as many columns as values.
    pub after: Option<Vec<Bound>>,
    /// At most this many rows.
    pub limit: Option<u64>,
    /// Skip this many rows first (for tables without a key; stable only inside one snapshot).
    pub offset: u64,
}

fn bound_sql(bound: &Bound, literal: &dyn Fn(&str) -> String) -> Result<String, AdapterError> {
    Ok(match bound {
        Bound::Number(n) => {
            let digits = !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'));
            if !digits {
                return Err(AdapterError::Query(format!("`{n}` is not a number")));
            }
            n.clone()
        }
        Bound::Text(t) => literal(t),
    })
}

impl Page {
    /// ` WHERE …` for the filters and `after` (empty without them); `quote` quotes
    /// identifiers and `literal` a string value for the dialect.
    pub fn where_sql(
        &self,
        order: &RowOrder,
        quote: &dyn Fn(&str) -> String,
        literal: &dyn Fn(&str) -> String,
    ) -> Result<String, AdapterError> {
        let mut conditions: Vec<String> = Vec::new();
        for filter in &self.filters {
            conditions.push(match filter {
                Filter::Sql(predicate) => format!("({predicate})"),
                Filter::In { columns, rows } => {
                    if rows.is_empty() {
                        "1 = 0".to_owned()
                    } else {
                        let names: Vec<String> = columns.iter().map(|c| quote(c)).collect();
                        let mut tuples = Vec::with_capacity(rows.len());
                        for row in rows {
                            if row.len() != columns.len() {
                                return Err(AdapterError::Query(format!(
                                    "the key has {} columns, {} values were given",
                                    columns.len(),
                                    row.len()
                                )));
                            }
                            let values = row
                                .iter()
                                .map(|b| bound_sql(b, literal))
                                .collect::<Result<Vec<_>, _>>()?;
                            tuples.push(if values.len() == 1 {
                                values[0].clone()
                            } else {
                                format!("({})", values.join(", "))
                            });
                        }
                        let left = if names.len() == 1 {
                            names[0].clone()
                        } else {
                            format!("({})", names.join(", "))
                        };
                        format!("{left} IN ({})", tuples.join(", "))
                    }
                }
            });
        }
        if let Some(after) = &self.after {
            let RowOrder::Columns(columns) = order else {
                return Err(AdapterError::Query(
                    "a read after a key needs the key columns as the order".to_owned(),
                ));
            };
            if columns.len() != after.len() {
                return Err(AdapterError::Query(format!(
                    "the key has {} columns, {} values were given",
                    columns.len(),
                    after.len()
                )));
            }
            let values = after
                .iter()
                .map(|b| bound_sql(b, literal))
                .collect::<Result<Vec<_>, _>>()?;
            let names: Vec<String> = columns.iter().map(|c| quote(c)).collect();
            conditions.push(if names.len() == 1 {
                format!("{} > {}", names[0], values[0])
            } else {
                format!("({}) > ({})", names.join(", "), values.join(", "))
            });
        }
        Ok(if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        })
    }

    /// ` LIMIT n OFFSET m` (empty without a limit).
    pub fn limit_sql(&self) -> String {
        match (self.limit, self.offset) {
            (None, _) => String::new(),
            (Some(n), 0) => format!(" LIMIT {n}"),
            (Some(n), o) => format!(" LIMIT {n} OFFSET {o}"),
        }
    }
}

/// The order rows are delivered in; it makes two reads of unchanged data identical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowOrder {
    /// By these columns (the primary key).
    Columns(Vec<String>),
    /// By all columns, compared as text. For tables without a primary key.
    AllColumns,
}

/// Receives the rows of a read, one at a time. Values are the database's text form, `None` for NULL.
pub type RowSink<'a> = &'a mut (dyn FnMut(&[Option<&str>]) -> Result<(), AdapterError> + Send);

/// The state of a sequence owned by a table column (serial or identity).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SequenceState {
    pub schema: String,
    pub name: String,
    pub table_schema: String,
    pub table: String,
    pub last_value: i64,
    pub is_called: bool,
}

/// Reads table data. All tables read through one reader see the same consistent state
/// of the database; rows are streamed, so memory does not grow with the table.
pub trait DataReader {
    /// Delivers every row of `table` to `sink`; returns the row count.
    fn read_table(
        &mut self,
        table: &TableRead,
        sink: RowSink<'_>,
    ) -> impl Future<Output = Result<u64, AdapterError>> + Send;

    /// The number of rows of `table` in this snapshot.
    fn count_rows(
        &mut self,
        schema: &str,
        table: &str,
    ) -> impl Future<Output = Result<u64, AdapterError>> + Send;

    /// The state of the sequences owned by columns of `tables` (`(schema, table)`), sorted.
    fn read_sequences(
        &mut self,
        tables: &[(String, String)],
    ) -> impl Future<Output = Result<Vec<SequenceState>, AdapterError>> + Send;
}

/// Rows of one table to write: the columns in the order of the values of every row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableWrite {
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
}

/// Writes table data. Values are the database's text form, `None` for NULL.
pub trait DataWriter {
    /// Writes `rows` (one value per column of `table`) as one batch: all rows or none.
    /// Returns the number of rows written. A batch is durable when this returns, so a
    /// caller can checkpoint after each one.
    fn write_batch(
        &mut self,
        table: &TableWrite,
        rows: &[Vec<Option<String>>],
    ) -> impl Future<Output = Result<u64, AdapterError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(c: &str) -> String {
        format!("\"{c}\"")
    }

    fn lit(v: &str) -> String {
        format!("'{}'", v.replace('\'', "''"))
    }

    fn pk(cols: &[&str]) -> RowOrder {
        RowOrder::Columns(cols.iter().map(|c| (*c).to_owned()).collect())
    }

    #[test]
    fn filters_and_the_key_after_which_to_read_combine_with_and() {
        let page = Page {
            filters: vec![
                Filter::Sql("country = 'DE' OR vip".into()),
                Filter::In {
                    columns: vec!["a".into(), "b".into()],
                    rows: vec![
                        vec![Bound::Number("1".into()), Bound::Text("x'y".into())],
                        vec![Bound::Number("2".into()), Bound::Text("z".into())],
                    ],
                },
            ],
            after: Some(vec![Bound::Number("7".into()), Bound::Text("m".into())]),
            ..Page::default()
        };
        assert_eq!(
            page.where_sql(&pk(&["a", "b"]), &q, &lit).unwrap(),
            " WHERE (country = 'DE' OR vip) AND (\"a\", \"b\") IN ((1, 'x''y'), (2, 'z')) AND (\"a\", \"b\") > (7, 'm')"
        );
        let single = Page {
            filters: vec![Filter::In {
                columns: vec!["id".into()],
                rows: vec![
                    vec![Bound::Number("3".into())],
                    vec![Bound::Number("4".into())],
                ],
            }],
            ..Page::default()
        };
        assert_eq!(
            single.where_sql(&pk(&["id"]), &q, &lit).unwrap(),
            " WHERE \"id\" IN (3, 4)"
        );
        assert_eq!(
            Page::default().where_sql(&pk(&["id"]), &q, &lit).unwrap(),
            ""
        );
    }

    #[test]
    fn numbers_and_widths_are_checked() {
        let bad = Page {
            filters: vec![Filter::In {
                columns: vec!["id".into()],
                rows: vec![vec![Bound::Number("1; DROP".into())]],
            }],
            ..Page::default()
        };
        assert!(bad.where_sql(&pk(&["id"]), &q, &lit).is_err());
        let wide = Page {
            filters: vec![Filter::In {
                columns: vec!["a".into(), "b".into()],
                rows: vec![vec![Bound::Number("1".into())]],
            }],
            ..Page::default()
        };
        assert!(wide.where_sql(&pk(&["a", "b"]), &q, &lit).is_err());
    }
}
