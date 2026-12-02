#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_diff::{Change, ObjectKind, Op, diff};
use databee_model::*;
use fixture::{field, find};

fn entity_mut<'a>(p: &'a mut Project, name: &str) -> &'a mut Entity {
    p.entities.iter_mut().find(|e| e.name == name).unwrap()
}

fn kinds(changes: &[Change]) -> Vec<(ObjectKind, &Op)> {
    changes.iter().map(|c| (c.kind, &c.op)).collect()
}

#[test]
fn identical_projects_have_no_changes() {
    let (p, _) = fixture::project();
    let set = diff(&p, &p.clone());
    assert!(set.is_empty(), "{set:?}");
    assert!(!set.matches.is_empty());
}

#[test]
fn added_and_removed_objects() {
    let (old, mut ids) = fixture::project();
    let mut new = old.clone();
    let public = new.namespaces[0].id;

    let note = field(&mut ids, "note", LogicalType::Text { max_len: None });
    let note_id = note.id;
    entity_mut(&mut new, "order").fields.push(note);
    let customer = entity_mut(&mut new, "customer");
    let removed_index = customer.unique_keys.remove(0).id;
    let audit_id = field(&mut ids, "id", LogicalType::Uuid);
    let table = fixture::entity(&mut ids, public, "audit", vec![audit_id]);
    let table_id = table.id;
    new.entities.push(table);

    let set = diff(&old, &new);
    let got: Vec<_> = set
        .iter()
        .map(|c| (c.kind, c.object, c.op.clone()))
        .collect();
    assert_eq!(
        got,
        [
            (ObjectKind::Entity, table_id, Op::Add),
            (ObjectKind::Field, note_id, Op::Add),
            (ObjectKind::UniqueKey, removed_index, Op::Remove),
        ]
    );
}

#[test]
fn rename_is_detected_by_id() {
    let (old, _) = fixture::project();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    order.fields[2].name = "state".into();
    order.name = "purchase".into();
    new.namespaces[0].name = "app".into();

    let set = diff(&old, &new);
    let renames: Vec<_> = set
        .iter()
        .filter_map(|c| match &c.op {
            Op::Rename { from, to } => Some((c.kind, from.as_str(), to.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        renames,
        [
            (ObjectKind::Namespace, "public", "app"),
            (ObjectKind::Entity, "order", "purchase"),
            (ObjectKind::Field, "status", "state"),
        ]
    );
    // Nothing else: no add, remove or possible rename.
    assert_eq!(
        set.iter()
            .filter(|c| !matches!(c.op, Op::Rename { .. }))
            .count(),
        0,
        "{set:?}"
    );
}

#[test]
fn modified_properties_are_reported_per_path() {
    let (old, _) = fixture::project();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    order.fields[3].ty = LogicalType::Decimal {
        precision: 14,
        scale: 2,
    };
    order.fields[1].nullable = true;
    order.fields[4].default = None;
    order.checks[0].expr = Expr::new("total > 0");

    let set = diff(&old, &new);
    let got: Vec<_> = set
        .iter()
        .map(|c| match &c.op {
            Op::Modify { path, old, new } => (c.kind, path.as_str(), old.clone(), new.clone()),
            op => panic!("{op:?}"),
        })
        .collect();
    let s = |v: &str| Some(v.to_owned());
    assert_eq!(
        got,
        vec![
            (ObjectKind::Field, "nullable", s("false"), s("true")),
            (
                ObjectKind::Field,
                "type",
                s("decimal(12,2)"),
                s("decimal(14,2)")
            ),
            (ObjectKind::Field, "default", s("now()"), None),
            (ObjectKind::Check, "expr", s("total >= 0"), s("total > 0")),
        ]
    );
}

/// `order` replaced by a table with a new ID and new field IDs: the first `keep`
/// columns of the old one plus `extra` columns that do not exist there.
fn recreate_order(
    p: &mut Project,
    ids: &mut SeqIdGen,
    name: &str,
    keep: usize,
    extra: usize,
) -> (Id, Id) {
    let old = find(p, "order").clone();
    let mut fields: Vec<Field> = old
        .fields
        .iter()
        .take(keep)
        .map(|f| field(ids, &f.name, f.ty.clone()))
        .collect();
    for i in 0..extra {
        fields.push(field(ids, &format!("other_{i}"), LogicalType::Uuid));
    }
    let fresh = fixture::entity(ids, old.namespace, name, fields);
    let fresh_id = fresh.id;
    p.entities.retain(|e| e.id != old.id);
    p.entities.push(fresh);
    (old.id, fresh_id)
}

fn possible(set: &databee_diff::ChangeSet) -> Vec<(Id, Id, f64)> {
    set.iter()
        .filter_map(|c| match &c.op {
            Op::PossibleRename {
                removed,
                added,
                score,
            } => Some((*removed, *added, *score)),
            _ => None,
        })
        .collect()
}

#[test]
fn similar_tables_are_a_possible_rename_from_a_score_of_0_7() {
    let (old, mut ids) = fixture::project();

    // All 5 columns kept: score 1.0. Add and remove stay in the set.
    let mut same = old.clone();
    let (removed, added) = recreate_order(&mut same, &mut ids, "purchase", 5, 0);
    let set = diff(&old, &same);
    assert_eq!(possible(&set), [(removed, added, 1.0)]);
    assert!(
        set.iter()
            .any(|c| c.op == Op::Remove && c.object == removed)
    );
    assert!(set.iter().any(|c| c.op == Op::Add && c.object == added));

    // 5 shared of 7: 0.71.
    let mut above = old.clone();
    recreate_order(&mut above, &mut ids, "purchase", 5, 2);
    let got = possible(&diff(&old, &above));
    assert_eq!(got.len(), 1);
    assert!((got[0].2 - 5.0 / 7.0).abs() < 1e-9);

    // 4 shared of 6: 0.67, no candidate.
    let mut below = old.clone();
    recreate_order(&mut below, &mut ids, "purchase", 4, 1);
    assert!(possible(&diff(&old, &below)).is_empty());

    // Exactly 0.7: 7 shared of 10.
    let mut wide_old = old.clone();
    let order = entity_mut(&mut wide_old, "order");
    for i in 0..2 {
        order
            .fields
            .push(field(&mut ids, &format!("w{i}"), LogicalType::Bool));
    }
    let mut edge = wide_old.clone();
    let wide = find(&wide_old, "order").clone();
    let mut fresh_fields: Vec<Field> = Vec::new();
    for f in &wide.fields {
        fresh_fields.push(field(&mut ids, &f.name, f.ty.clone()));
    }
    for i in 0..3 {
        fresh_fields.push(field(&mut ids, &format!("o{i}"), LogicalType::Uuid));
    }
    let fresh = fixture::entity(&mut ids, wide.namespace, "purchase", fresh_fields);
    edge.entities.retain(|e| e.id != wide.id);
    edge.entities.push(fresh);
    let got = possible(&diff(&wide_old, &edge));
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].2, 0.7);
}

#[test]
fn one_removed_and_one_added_column_of_the_same_type_is_a_possible_rename() {
    let (old, mut ids) = fixture::project();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    let removed = order.fields.remove(2).id; // status: enum
    let added = field(&mut ids, "state", LogicalType::Uuid);
    // Different type: no candidate.
    order.fields.push(added.clone());
    assert!(
        !diff(&old, &new)
            .iter()
            .any(|c| matches!(c.op, Op::PossibleRename { .. }))
    );
    // Same type: candidate.
    let order = entity_mut(&mut new, "order");
    order.fields.pop();
    let same_type = old
        .entities
        .iter()
        .find(|e| e.name == "order")
        .unwrap()
        .fields[2]
        .ty
        .clone();
    let added = field(&mut ids, "state", same_type);
    let added_id = added.id;
    order.fields.push(added);
    let set = diff(&old, &new);
    let got: Vec<_> = set
        .iter()
        .filter(|c| matches!(c.op, Op::PossibleRename { .. }))
        .map(|c| (c.kind, c.op.clone()))
        .collect();
    assert_eq!(
        got,
        [(
            ObjectKind::Field,
            Op::PossibleRename {
                removed,
                added: added_id,
                score: 1.0
            }
        )]
    );
}

#[test]
fn generated_names_match_structurally_across_different_ids() {
    let (old, mut ids) = fixture::project();
    // A "pulled" copy: same entities and fields, constraints with new IDs and the real names.
    let mut pulled = old.clone();
    for e in &mut pulled.entities {
        if let Some(pk) = &mut e.primary_key {
            pk.id = ids.next_id();
            pk.name = Some(format!("{}_pk_real", e.name));
        }
        for fk in &mut e.foreign_keys {
            fk.id = ids.next_id();
            fk.name = "real_fk_name".into();
            fk.name_generated = false;
        }
        for c in &mut e.checks {
            c.id = ids.next_id();
        }
        for i in &mut e.indexes {
            i.id = ids.next_id();
        }
        for k in &mut e.unique_keys {
            k.id = ids.next_id();
        }
    }
    let set = diff(&old, &pulled);
    assert!(set.is_empty(), "{set:?}");

    // A structurally different generated FK cannot be paired: it is replaced.
    let order = entity_mut(&mut pulled, "order");
    order.foreign_keys[0].on_delete = RefAction::Cascade;
    let set = diff(&old, &pulled);
    assert_eq!(
        kinds(&set.changes),
        [
            (ObjectKind::ForeignKey, &Op::Add),
            (ObjectKind::ForeignKey, &Op::Remove)
        ]
    );
}

#[test]
fn explicit_names_with_different_ids_pair_by_name() {
    let (old, mut ids) = fixture::project();
    let mut new = old.clone();
    entity_mut(&mut new, "order").indexes[0].id = ids.next_id();
    assert!(diff(&old, &new).is_empty());
    entity_mut(&mut new, "order").indexes[0].name = "renamed_idx".into();
    let set = diff(&old, &new);
    // Different name, not generated, different ID: a replaced index.
    assert_eq!(set.len(), 2, "{set:?}");
    assert!(set.iter().any(|c| c.op == Op::Remove));
    assert!(set.iter().any(|c| c.op == Op::Add));
}

#[test]
fn enum_value_changes_are_modifications() {
    let (old, _) = fixture::project();
    let mut new = old.clone();
    if let TypeKind::Enum { values } = &mut new.types[0].kind {
        values.push("refunded".into());
    }
    let set = diff(&old, &new);
    assert_eq!(set.len(), 1);
    assert!(matches!(
        &set.changes[0].op,
        Op::Modify { path, .. } if path == "values"
    ));
}
