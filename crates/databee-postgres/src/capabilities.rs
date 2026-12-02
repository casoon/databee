use databee_adapter::{Capability, CapabilitySet, DatabaseAdapter, Dialect, Support};

#[derive(Clone, Copy, Debug, Default)]
pub struct PostgresAdapter;

impl DatabaseAdapter for PostgresAdapter {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn capabilities(&self) -> CapabilitySet {
        use Capability::*;
        let supported = [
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
        ];
        Capability::ALL
            .into_iter()
            .map(|c| {
                let support = if supported.contains(&c) {
                    Support::Full
                } else if c == Capability::ArrayField {
                    Support::Partial {
                        note: "native arrays of simple values; an array of objects needs jsonb or a child table"
                            .to_owned(),
                    }
                } else {
                    Support::None
                };
                (c, support)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_covers_every_capability() {
        let caps = PostgresAdapter.capabilities();
        assert_eq!(caps.len(), Capability::ALL.len());
        assert_eq!(PostgresAdapter.dialect(), Dialect::Postgres);
    }

    #[test]
    fn captured_objects_are_full_and_gaps_are_none() {
        let caps = PostgresAdapter.capabilities();
        for c in [
            Capability::Table,
            Capability::Identity,
            Capability::PartialIndex,
            Capability::ExpressionIndex,
            Capability::EnumType,
        ] {
            assert_eq!(caps[&c], Support::Full, "{c:?}");
        }
        for c in [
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
        ] {
            assert_eq!(caps[&c], Support::None, "{c:?}");
        }
    }
}
