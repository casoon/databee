//! Generates large projects for benchmarks.
#![allow(dead_code)]

use databee_model::*;

fn field(ids: &mut SeqIdGen, name: &str, ty: LogicalType, nullable: bool) -> Field {
    Field {
        optional: false,
        sensitive: false,
        id: ids.next_id(),
        name: name.to_owned(),
        ty,
        nullable,
        default: None,
        comment: None,
        children: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    }
}

/// `tables` tables with 8 fields, a primary key, a foreign key to the next
/// table (the last one points to the first) and an index on the foreign key.
pub fn generate(tables: usize) -> Project {
    let mut ids = SeqIdGen::new();
    let mut project = Project::new("bench");
    let ns = ids.next_id();
    project.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });

    let int64 = LogicalType::Int { bits: IntBits::B64 };
    let mut entities: Vec<Entity> = (0..tables)
        .map(|i| {
            let fields = vec![
                field(&mut ids, "id", int64.clone(), false),
                field(&mut ids, "parent_id", int64.clone(), true),
                field(&mut ids, "name", LogicalType::Text { max_len: None }, false),
                field(
                    &mut ids,
                    "email",
                    LogicalType::Text { max_len: Some(255) },
                    true,
                ),
                field(
                    &mut ids,
                    "created_at",
                    LogicalType::Timestamp { tz: true },
                    false,
                ),
                field(
                    &mut ids,
                    "amount",
                    LogicalType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    true,
                ),
                field(&mut ids, "active", LogicalType::Bool, false),
                field(&mut ids, "note", LogicalType::Text { max_len: None }, true),
            ];
            Entity {
                id: ids.next_id(),
                namespace: ns,
                name: format!("table_{i:05}"),
                kind: EntityKind::Table,
                comment: None,
                fields,
                primary_key: None,
                unique_keys: vec![],
                foreign_keys: vec![],
                checks: vec![],
                indexes: vec![],
                meta: Meta::default(),
                extensions: Extensions::default(),
            }
        })
        .collect();

    let targets: Vec<(Id, Id)> = entities.iter().map(|e| (e.id, e.fields[0].id)).collect();
    for (i, e) in entities.iter_mut().enumerate() {
        let (target_entity, target_pk) = targets[(i + 1) % tables];
        e.primary_key = Some(Key {
            id: ids.next_id(),
            name: Some(format!("{}_pkey", e.name)),
            name_generated: true,
            fields: vec![e.fields[0].id],
            extensions: Extensions::default(),
        });
        e.foreign_keys.push(ForeignKey {
            meta: Default::default(),
            id: ids.next_id(),
            name: format!("{}_parent_id_fkey", e.name),
            name_generated: true,
            fields: vec![e.fields[1].id],
            target_entity,
            target_fields: vec![target_pk],
            on_delete: RefAction::NoAction,
            on_update: RefAction::NoAction,
            extensions: Extensions::default(),
        });
        e.indexes.push(Index {
            id: ids.next_id(),
            name: format!("{}_parent_id_idx", e.name),
            name_generated: true,
            unique: false,
            parts: vec![IndexPart::Field(e.fields[1].id)],
            predicate: None,
            extensions: Extensions::default(),
        });
    }
    project.entities = entities;
    project.canonicalize();
    project
}
