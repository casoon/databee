#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_viz::to_dbml;
use fixture::*;

#[test]
fn fixture_snapshot() {
    let (p, _) = project();
    let (text, losses) = to_dbml(&p);
    assert!(losses.is_empty(), "{losses:?}");
    insta::assert_snapshot!(text);
}

#[test]
fn other_namespaces_get_a_schema_prefix_and_odd_names_are_quoted() {
    let (mut p, mut ids) = project();
    let sales = databee_model::IdGen::next_id(&mut ids);
    p.namespaces.push(databee_model::Namespace {
        id: sales,
        name: "sales".into(),
        comment: None,
        extensions: Default::default(),
    });
    let f = field(
        &mut ids,
        "my col",
        databee_model::LogicalType::Text { max_len: None },
    );
    p.entities
        .push(entity(&mut ids, sales, "my table", vec![f]));
    let (text, losses) = to_dbml(&p);
    assert!(losses.is_empty(), "{losses:?}");
    assert!(text.contains("Table sales.\"my table\" {"), "{text}");
    assert!(text.contains("  \"my col\" text [not null]"), "{text}");
}

#[test]
fn losses_are_reported_on_the_affected_objects() {
    use databee_model::*;
    let (mut p, mut ids) = project();
    let ext = |v: serde_json::Value| extension(1, v);
    let customer = find(&p, "customer").clone();

    let mut t = {
        let f1 = field(&mut ids, "n", LogicalType::Int { bits: IntBits::B32 });
        let f2 = field(&mut ids, "g", LogicalType::Int { bits: IntBits::B32 });
        entity(&mut ids, p.namespaces[0].id, "t", vec![f1, f2])
    };
    t.fields[0].extensions = ext(serde_json::json!({ "identity": "always" }));
    t.fields[1].extensions = ext(serde_json::json!({ "generated": "n + 1" }));
    let child = field(&mut ids, "child", LogicalType::Int { bits: IntBits::B32 });
    t.fields[1].children.push(child);
    t.indexes.push(Index {
        id: ids.next_id(),
        name: "t_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(t.fields[0].id)],
        predicate: Some(Expr::new("n > 0")),
        extensions: ext(
            serde_json::json!({ "method": "btree", "include": ["g"], "definition": "x" }),
        ),
    });
    t.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "t_fk".into(),
        name_generated: false,
        fields: vec![t.fields[0].id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: ext(serde_json::json!({ "deferrable": true, "initially_deferred": true })),
    });
    let mut coll = entity(&mut ids, p.namespaces[0].id, "coll", vec![]);
    coll.kind = EntityKind::Collection;
    let coll_id = coll.id;
    p.entities.push(t);
    p.entities.push(coll);
    let empty = ids.next_id();
    p.namespaces.push(Namespace {
        id: empty,
        name: "empty".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let domain = ids.next_id();
    p.types.push(TypeDef {
        id: domain,
        namespace: p.namespaces[0].id,
        name: "dom".into(),
        kind: TypeKind::Domain {
            base: LogicalType::Uuid,
            check: None,
        },
        extensions: Extensions::default(),
    });

    let (_, losses) = to_dbml(&p);
    assert!(
        losses
            .iter()
            .all(|d| d.rule_id == "DB-DBML-004" && d.severity == Severity::Warning)
    );
    let has = |target: Id, needle: &str| {
        losses
            .iter()
            .any(|d| d.target == Some(target) && d.message.contains(needle))
    };
    let t = find(&p, "t");
    assert!(has(t.fields[0].id, "identity"), "{losses:?}");
    assert!(has(t.fields[1].id, "generated"), "{losses:?}");
    assert!(has(t.fields[1].id, "nested fields"), "{losses:?}");
    assert!(has(t.indexes[0].id, "predicate"), "{losses:?}");
    assert!(has(t.indexes[0].id, "INCLUDE"), "{losses:?}");
    assert!(has(t.foreign_keys[0].id, "DEFERRABLE"), "{losses:?}");
    assert!(has(coll_id, "collection"), "{losses:?}");
    assert!(has(domain, "domain"), "{losses:?}");
    assert!(has(empty, "no objects"), "{losses:?}");
    assert_eq!(losses.len(), 9, "{losses:?}");
}
