//! The capability matrix of the adapter, as data. A row claims a capability only if the live
//! tests (`tests/introspect.rs`, `tests/roundtrip.rs`) capture and recreate it on a real
//! SQL Server (2022).

use databee_adapter::{Capability, CapabilitySet, DatabaseAdapter, Dialect, Support};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Full,
    Partial,
    None,
}

#[derive(Clone, Copy, Debug)]
pub struct MatrixEntry {
    pub capability: Capability,
    pub level: Level,
    /// Qualifies `Partial`, or says what a `None` is instead.
    pub note: &'static str,
}

const fn entry(capability: Capability, level: Level, note: &'static str) -> MatrixEntry {
    MatrixEntry {
        capability,
        level,
        note,
    }
}

use Capability::*;
use Level::{Full, None as No, Partial};

/// Every capability once. Version: SQL Server 2022.
pub const MATRIX: &[MatrixEntry] = &[
    entry(Namespace, Full, "a schema of the connected database"),
    entry(Table, Full, ""),
    entry(Column, Full, "collation per column is kept"),
    entry(
        PrimaryKey,
        Full,
        "clustered or nonclustered; a descending part is not captured",
    ),
    entry(
        UniqueKey,
        Full,
        "clustered or nonclustered; a unique constraint with a descending part is an index",
    ),
    entry(
        ForeignKey,
        Full,
        "all four actions; not trusted or disabled state is not captured",
    ),
    entry(Check, Full, "disabled state is not captured"),
    entry(Default, Full, "named default constraints keep their name"),
    entry(EnumType, No, "does not exist"),
    entry(
        Index,
        Full,
        "unique, clustered, descending parts, INCLUDE columns; columnstore, XML and spatial indexes are reported as gaps",
    ),
    entry(PartialIndex, Full, "filtered indexes"),
    entry(
        ExpressionIndex,
        No,
        "does not exist; an index on a computed column is a plain index",
    ),
    entry(
        Comment,
        Full,
        "MS_Description of schemas, tables and columns",
    ),
    entry(Identity, Full, "seed and increment"),
    entry(GeneratedColumn, Full, "computed columns, persisted or not"),
    entry(View, No, "reported as a gap"),
    entry(
        MaterializedView,
        No,
        "indexed views are reported as views, a gap",
    ),
    entry(Function, No, "reported as a gap"),
    entry(Trigger, No, "reported as a gap"),
    entry(Policy, No, "security policies are reported as a gap"),
    entry(Sequence, No, "reported as a gap"),
    entry(Partition, No, "partitioned tables are reported as a gap"),
    entry(Extension, No, "does not exist"),
    entry(Domain, No, "alias types are reported as a gap"),
    entry(CompositeType, No, "does not exist"),
    entry(RangeType, No, "does not exist"),
    entry(
        FulltextIndex,
        No,
        "full-text indexes and catalogs are reported as gaps",
    ),
    entry(SpatialIndex, No, "reported as a gap"),
    entry(PrefixIndex, No, "does not exist"),
    entry(
        UnsignedInt,
        No,
        "does not exist; tinyint is unsigned and kept as native tinyint",
    ),
    entry(SetType, No, "does not exist"),
    entry(
        NestedField,
        No,
        "an xml column holds nested values without declared fields",
    ),
    entry(
        UnionField,
        No,
        "a column has one type; sql_variant is kept as a native type",
    ),
    entry(ArrayField, No, "does not exist"),
    entry(
        OptionalField,
        No,
        "every column is present in every row; a nullable column holds NULL",
    ),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct MssqlAdapter;

impl DatabaseAdapter for MssqlAdapter {
    fn dialect(&self) -> Dialect {
        Dialect::Mssql
    }

    fn capabilities(&self) -> CapabilitySet {
        MATRIX
            .iter()
            .map(|e| {
                let support = match e.level {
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
        let caps = MssqlAdapter.capabilities();
        assert_eq!(caps.len(), Capability::ALL.len());
        for c in Capability::ALL {
            assert!(caps.contains_key(&c), "{c:?}");
        }
        assert_eq!(MATRIX.len(), Capability::ALL.len());
        assert_eq!(MssqlAdapter.dialect(), Dialect::Mssql);
    }
}
