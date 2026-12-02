//! The capability matrix of the adapter, as data. A row claims a capability only if a live
//! test (`tests/introspect.rs`, `tests/roundtrip.rs`) captures and recreates it.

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
    /// Qualifies `Partial`, or explains a gap.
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

/// Every capability once. SQLite 3.37 or later (the version bundled with `sqlx`).
pub const MATRIX: &[MatrixEntry] = &[
    entry(Namespace, Partial, "one namespace, `main`"),
    entry(Table, Full, "WITHOUT ROWID and STRICT are kept"),
    entry(Column, Full, "declared type, affinity, collation"),
    entry(PrimaryKey, Full, "AUTOINCREMENT is kept on the column"),
    entry(UniqueKey, Full, ""),
    entry(ForeignKey, Full, "names only if the SQL names them"),
    entry(Check, Full, "parsed from the table SQL"),
    entry(Default, Full, ""),
    entry(EnumType, No, "does not exist"),
    entry(Index, Full, "collation and direction per part"),
    entry(PartialIndex, Full, ""),
    entry(ExpressionIndex, Full, ""),
    entry(Comment, No, "does not exist"),
    entry(Identity, Partial, "only INTEGER PRIMARY KEY AUTOINCREMENT"),
    entry(GeneratedColumn, Full, "virtual and stored"),
    entry(View, No, "reported as a gap"),
    entry(MaterializedView, No, "does not exist"),
    entry(Function, No, "does not exist"),
    entry(Trigger, No, "reported as a gap"),
    entry(Policy, No, "does not exist"),
    entry(Sequence, No, "does not exist"),
    entry(Partition, No, "does not exist"),
    entry(Extension, No, "virtual tables are reported as a gap"),
    entry(Domain, No, "does not exist"),
    entry(CompositeType, No, "does not exist"),
    entry(RangeType, No, "does not exist"),
    entry(FulltextIndex, No, "FTS virtual tables are a gap"),
    entry(SpatialIndex, No, "R-tree virtual tables are a gap"),
    entry(PrefixIndex, No, "does not exist"),
    entry(UnsignedInt, No, "does not exist"),
    entry(SetType, No, "does not exist"),
    entry(
        NestedField,
        No,
        "a JSON value in a text column holds nested values without declared fields",
    ),
    entry(
        UnionField,
        No,
        "a column without STRICT admits values of any type, but declares none; STRICT tables admit one",
    ),
    entry(ArrayField, No, "arrays exist only inside a JSON value"),
    entry(
        OptionalField,
        No,
        "every column is present in every row; a nullable column holds NULL",
    ),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct SqliteAdapter;

impl DatabaseAdapter for SqliteAdapter {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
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
        let caps = SqliteAdapter.capabilities();
        assert_eq!(caps.len(), Capability::ALL.len());
        assert_eq!(MATRIX.len(), Capability::ALL.len());
        assert_eq!(SqliteAdapter.dialect(), Dialect::Sqlite);
    }
}
