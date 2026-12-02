//! The capability matrix of the adapter, as data. A row claims a capability only if a live
//! test (`tests/introspect.rs`) captures it on a real MongoDB server (7.0 and 8.0).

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
    /// Qualifies `Partial`, or says what a `None` means.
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

/// Every capability once. Versions: MongoDB 7.0 and 8.0.
pub const MATRIX: &[MatrixEntry] = &[
    entry(Namespace, Full, "a database is a namespace"),
    entry(
        Table,
        Full,
        "a collection is an entity of kind collection, with its options (capped, time series, collation)",
    ),
    entry(
        Column,
        Partial,
        "fields come from the validator (declared) and a sample of documents (inferred), nested, as unions and arrays; a field that no sampled document has is unknown",
    ),
    entry(PrimaryKey, Full, "every collection has the primary key _id"),
    entry(
        UniqueKey,
        Partial,
        "a unique index is an index with unique, not a unique key",
    ),
    entry(
        ForeignKey,
        Partial,
        "a reference is inferred from ObjectId values that match the _id of another collection; it is marked inferred and never enforced",
    ),
    entry(
        Check,
        No,
        "a $jsonSchema validator is kept in the collection extension and read for field types and required fields, there are no check constraints",
    ),
    entry(Default, No, "documents have no defaults"),
    entry(EnumType, No, "does not exist"),
    entry(
        Index,
        Full,
        "single, compound, unique, sparse, TTL, text, hashed and partial indexes with their options",
    ),
    entry(
        PartialIndex,
        Full,
        "partialFilterExpression as the predicate, in JSON",
    ),
    entry(ExpressionIndex, No, "does not exist"),
    entry(
        Comment,
        Partial,
        "the description of a field in the $jsonSchema validator is its comment; collections have none",
    ),
    entry(Identity, No, "does not exist"),
    entry(GeneratedColumn, No, "does not exist"),
    entry(View, No, "reported as a gap"),
    entry(MaterializedView, No, "does not exist"),
    entry(Function, No, "stored JavaScript is not captured"),
    entry(Trigger, No, "does not exist"),
    entry(Policy, No, "does not exist"),
    entry(Sequence, No, "does not exist"),
    entry(
        Partition,
        No,
        "sharded collections are reported as a gap when the shard catalog is reachable (not verified against a cluster)",
    ),
    entry(Extension, No, "does not exist"),
    entry(Domain, No, "does not exist"),
    entry(CompositeType, No, "does not exist"),
    entry(RangeType, No, "does not exist"),
    entry(
        FulltextIndex,
        Full,
        "text indexes with their weights and language options",
    ),
    entry(SpatialIndex, No, "not captured as such"),
    entry(PrefixIndex, No, "does not exist"),
    entry(UnsignedInt, No, "does not exist"),
    entry(SetType, No, "does not exist"),
    entry(
        NestedField,
        Full,
        "embedded objects with fields of their own, to any depth the sample and validator show",
    ),
    entry(
        UnionField,
        Full,
        "a field with several types, as a bsonType list in the validator and with frequencies from the sample",
    ),
    entry(
        ArrayField,
        Full,
        "arrays of simple values and arrays of objects, with the element type",
    ),
    entry(
        OptionalField,
        Full,
        "a field that may be absent, kept apart from a null value",
    ),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct MongodbAdapter;

impl DatabaseAdapter for MongodbAdapter {
    fn dialect(&self) -> Dialect {
        Dialect::Mongodb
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
        let caps = MongodbAdapter.capabilities();
        assert_eq!(caps.len(), Capability::ALL.len());
        for c in Capability::ALL {
            assert!(caps.contains_key(&c), "{c:?}");
        }
        assert_eq!(MATRIX.len(), Capability::ALL.len());
        assert_eq!(MongodbAdapter.dialect(), Dialect::Mongodb);
    }
}
