#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_model::*;
use databee_viz::{ErdOptions, Layout, Position, erd_dot, erd_mermaid};
use fixture::*;

/// The fixture plus a 1:1 child with a space in its name and an optional 1:n child.
fn extended() -> Project {
    let (mut p, mut ids) = project();
    let public = p.namespaces[0].id;
    let customer = find(&p, "customer").clone();
    let order = find(&p, "order").clone();
    let int64 = LogicalType::Int { bits: IntBits::B64 };

    let profile_fields = vec![
        field(&mut ids, "customer_id", int64.clone()),
        field(&mut ids, "bio text", LogicalType::Text { max_len: None }),
    ];
    let mut profile = entity(&mut ids, public, "customer profile", profile_fields);
    profile.unique_keys.push(Key {
        id: ids.next_id(),
        name: Some("profile_customer_key".into()),
        name_generated: false,
        fields: vec![profile.fields[0].id],
        extensions: Extensions::default(),
    });
    profile.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "profile_customer_fkey".into(),
        name_generated: false,
        fields: vec![profile.fields[0].id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::Cascade,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });

    let mut note_order = field(&mut ids, "order_id", int64);
    note_order.nullable = true;
    let mut note = entity(&mut ids, public, "order_note", vec![note_order]);
    note.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "note_order_fkey".into(),
        name_generated: false,
        fields: vec![note.fields[0].id],
        target_entity: order.id,
        target_fields: vec![order.fields[0].id],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    p.entities.push(profile);
    p.entities.push(note);
    p.canonicalize();
    p
}

#[test]
fn mermaid_snapshot_of_the_fixture() {
    let (p, _) = project();
    insta::assert_snapshot!(erd_mermaid(&p, &ErdOptions::default()));
}

#[test]
fn mermaid_snapshot_with_one_to_one_optional_and_odd_names() {
    insta::assert_snapshot!(erd_mermaid(&extended(), &ErdOptions::default()));
}

#[test]
fn cardinalities_and_keys() {
    let text = erd_mermaid(&extended(), &ErdOptions::default());
    // 1:n, mandatory parent.
    assert!(
        text.contains("customer ||--o{ order : \"order_customer_id_fkey\""),
        "{text}"
    );
    // 1:1: the FK field is a unique key.
    assert!(
        text.contains("customer ||--o| customer_profile : \"profile_customer_fkey\""),
        "{text}"
    );
    // Nullable FK: optional parent.
    assert!(
        text.contains("order |o--o{ order_note : \"note_order_fkey\""),
        "{text}"
    );
    assert!(
        text.contains("customer_profile[\"customer profile\"] {"),
        "{text}"
    );
    assert!(text.contains("bigint id PK \"Surrogate key\""), "{text}");
    assert!(text.contains("citext email UK"), "{text}");
    assert!(text.contains("bigint customer_id FK, UK"), "{text}");
    assert!(text.contains("bigint customer_id FK\n"), "{text}");
}

#[test]
fn filters_by_namespace_and_entity() {
    let p = extended();
    let none = ErdOptions {
        namespaces: Some(vec!["other".into()]),
        ..ErdOptions::default()
    };
    assert_eq!(erd_mermaid(&p, &none), "erDiagram\n");
    let only = ErdOptions {
        entities: Some(vec![find(&p, "customer").id, find(&p, "order").id]),
        ..ErdOptions::default()
    };
    let text = erd_mermaid(&p, &only);
    assert!(text.contains("customer ||--o{ order"));
    assert!(!text.contains("customer_profile"));
}

#[test]
fn hidden_types_use_a_placeholder() {
    let (p, _) = project();
    let text = erd_mermaid(
        &p,
        &ErdOptions {
            show_types: false,
            ..ErdOptions::default()
        },
    );
    assert!(text.contains("col id PK"), "{text}");
    assert!(!text.contains("bigint"));
}

#[test]
fn dot_snapshot_without_and_with_layout() {
    let p = extended();
    insta::assert_snapshot!("dot_plain", erd_dot(&p, &ErdOptions::default()));

    let mut layout = Layout::default();
    layout
        .entities
        .insert(find(&p, "customer").id, Position { x: 10.0, y: 20.5 });
    let opts = ErdOptions {
        layout: Some(layout),
        ..ErdOptions::default()
    };
    let text = erd_dot(&p, &opts);
    assert!(text.contains("layout=neato"));
    assert!(text.contains("pos=\"10,20.5!\""), "{text}");
    assert_eq!(text.matches("pos=").count(), 1);
}

#[test]
fn output_is_deterministic() {
    let p = extended();
    let o = ErdOptions::default();
    assert_eq!(erd_mermaid(&p, &o), erd_mermaid(&p, &o));
    assert_eq!(erd_dot(&p, &o), erd_dot(&p, &o));
}
