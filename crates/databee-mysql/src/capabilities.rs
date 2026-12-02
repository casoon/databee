//! The capability matrix of the adapter, as data. A row claims a capability only if a live
//! test (`tests/introspect.rs`, `tests/roundtrip.rs`) captures and recreates it on a real
//! server of that flavor.

use databee_adapter::{Capability, CapabilitySet, DatabaseAdapter, Dialect, Support};

use crate::Flavor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Full,
    Partial,
    None,
}

#[derive(Clone, Copy, Debug)]
pub struct MatrixEntry {
    pub capability: Capability,
    pub mysql: Level,
    pub mariadb: Level,
    /// Qualifies `Partial`, or explains a difference between the flavors.
    pub note: &'static str,
}

const fn entry(
    capability: Capability,
    mysql: Level,
    mariadb: Level,
    note: &'static str,
) -> MatrixEntry {
    MatrixEntry {
        capability,
        mysql,
        mariadb,
        note,
    }
}

use Capability::*;
use Level::{Full, None as No, Partial};

/// Every capability once. Versions: MySQL 8.4 and 9.x, MariaDB 10.11 and 11.4.
pub const MATRIX: &[MatrixEntry] = &[
    entry(Namespace, Full, Full, "a database is a namespace"),
    entry(
        Table,
        Full,
        Full,
        "engine, character set and collation are kept",
    ),
    entry(Column, Full, Full, ""),
    entry(PrimaryKey, Full, Full, ""),
    entry(
        UniqueKey,
        Full,
        Full,
        "a unique index with prefix or descending parts is an index",
    ),
    entry(ForeignKey, Full, Full, ""),
    entry(Check, Full, Full, "MySQL from 8.0.16, MariaDB from 10.2"),
    entry(Default, Full, Full, "literal and expression defaults"),
    entry(
        EnumType,
        Partial,
        Partial,
        "ENUM and SET are column types (native, with their values), there are no named enum types",
    ),
    entry(Index, Full, Full, ""),
    entry(PartialIndex, No, No, ""),
    entry(
        ExpressionIndex,
        Full,
        No,
        "functional key parts need MySQL 8.0.13; MariaDB has none",
    ),
    entry(Comment, Full, Full, "tables and columns, not databases"),
    entry(Identity, Full, Full, "AUTO_INCREMENT"),
    entry(GeneratedColumn, Full, Full, "virtual and stored"),
    entry(View, No, No, "reported as a gap"),
    entry(MaterializedView, No, No, "does not exist"),
    entry(Function, No, No, "reported as a gap"),
    entry(Trigger, No, No, "reported as a gap"),
    entry(Policy, No, No, "does not exist"),
    entry(Sequence, No, No, "MariaDB sequences are reported as a gap"),
    entry(
        Partition,
        No,
        No,
        "partitioned tables are reported as a gap",
    ),
    entry(Extension, No, No, "does not exist"),
    entry(Domain, No, No, "does not exist"),
    entry(CompositeType, No, No, "does not exist"),
    entry(RangeType, No, No, "does not exist"),
    entry(
        FulltextIndex,
        Full,
        Full,
        "kept as an index with method FULLTEXT; parser options are not captured",
    ),
    entry(
        SpatialIndex,
        Full,
        Full,
        "kept as an index with method SPATIAL",
    ),
    entry(PrefixIndex, Full, Full, "prefix length per key part"),
    entry(
        UnsignedInt,
        Full,
        Full,
        "UNSIGNED and ZEROFILL in the column type",
    ),
    entry(SetType, Full, Full, "SET columns, native with their values"),
    entry(
        NestedField,
        No,
        No,
        "a JSON column holds nested values without declared fields",
    ),
    entry(
        UnionField,
        No,
        No,
        "a column has one type; a JSON column holds values of any type",
    ),
    entry(ArrayField, No, No, "arrays exist only inside a JSON value"),
    entry(
        OptionalField,
        No,
        No,
        "every column is present in every row; a nullable column holds NULL",
    ),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct MysqlAdapter {
    pub flavor: Flavor,
}

impl MysqlAdapter {
    pub fn new(flavor: Flavor) -> Self {
        MysqlAdapter { flavor }
    }
}

impl DatabaseAdapter for MysqlAdapter {
    fn dialect(&self) -> Dialect {
        Dialect::Mysql
    }

    fn capabilities(&self) -> CapabilitySet {
        MATRIX
            .iter()
            .map(|e| {
                let level = match self.flavor {
                    Flavor::Mysql => e.mysql,
                    Flavor::Mariadb => e.mariadb,
                };
                let support = match level {
                    Full => Support::Full,
                    Partial => Support::Partial {
                        note: e.note.to_owned(),
                    },
                    No => Support::None,
                };
                (e.capability, support)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_covers_every_capability_once() {
        for flavor in [Flavor::Mysql, Flavor::Mariadb] {
            let caps = MysqlAdapter::new(flavor).capabilities();
            assert_eq!(caps.len(), Capability::ALL.len());
            for c in Capability::ALL {
                assert!(caps.contains_key(&c), "{c:?}");
            }
        }
        assert_eq!(MATRIX.len(), Capability::ALL.len());
    }

    #[test]
    fn flavors_differ_in_expression_indexes() {
        let mysql = MysqlAdapter::new(Flavor::Mysql).capabilities();
        let mariadb = MysqlAdapter::new(Flavor::Mariadb).capabilities();
        assert_eq!(mysql[&ExpressionIndex], Support::Full);
        assert_eq!(mariadb[&ExpressionIndex], Support::None);
        assert_eq!(MysqlAdapter::default().dialect(), Dialect::Mysql);
    }
}
