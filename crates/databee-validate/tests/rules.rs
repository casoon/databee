//! One positive and one negative test per rule, on the shared order fixture.
#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_model::*;
use databee_validate::*;
use fixture::*;

fn rule<'a>(diags: &'a [Diagnostic], id: &str) -> Vec<&'a Diagnostic> {
    diags.iter().filter(|d| d.rule_id == id).collect()
}

fn entity_mut<'a>(p: &'a mut Project, name: &str) -> &'a mut Entity {
    p.entities.iter_mut().find(|e| e.name == name).unwrap()
}

#[test]
fn fixture_is_clean() {
    assert_eq!(validate(&project().0), vec![]);
}

#[test]
fn unknown_reference_names_file_and_path() {
    let (mut p, mut ids) = project();
    let ghost = ids.next_id();
    entity_mut(&mut p, "order").foreign_keys[0].target_entity = ghost;
    let diags = validate(&p);
    let d = &rule(&diags, UNKNOWN_REFERENCE)[0];
    assert_eq!(d.file.as_deref(), Some("schema/public/order.json"));
    assert_eq!(
        d.json_path.as_deref(),
        Some("$.foreign_keys[0].target_entity")
    );
    assert!(d.target.is_some());
}

#[test]
fn key_fields_must_belong_to_their_entity() {
    // negative: covered by `fixture_is_clean`
    let (mut p, _) = project();
    let customer_name = find(&p, "customer").fields[2].id;
    let order = entity_mut(&mut p, "order");
    order.primary_key.as_mut().unwrap().fields = vec![customer_name];
    order.unique_keys.push(Key {
        id: Id::from_ulid(ulid_like(900)),
        name: Some("u".into()),
        name_generated: false,
        fields: vec![customer_name],
        extensions: Extensions::default(),
    });
    order.indexes[0].parts = vec![IndexPart::Field(customer_name)];
    let diags = validate(&p);
    let found = rule(&diags, KEY_FIELD_OWNER);
    assert_eq!(found.len(), 3, "{diags:?}");
    let paths: Vec<_> = found.iter().map(|d| d.json_path.clone().unwrap()).collect();
    assert!(paths.contains(&"$.primary_key.fields[0]".to_owned()));
    assert!(paths.contains(&"$.unique_keys[0].fields[0]".to_owned()));
    assert!(paths.contains(&"$.indexes[0].parts[0].field".to_owned()));
    assert!(
        found
            .iter()
            .all(|d| d.file.as_deref() == Some("schema/public/order.json"))
    );
}

fn ulid_like(n: u128) -> ulid::Ulid {
    ulid::Ulid::from_parts(0, n)
}

#[test]
fn nullable_primary_key_field_has_a_patch_fix() {
    let (mut p, _) = project();
    entity_mut(&mut p, "customer").fields[0].nullable = true;
    let diags = validate(&p);
    let found = rule(&diags, PRIMARY_KEY_NULLABLE);
    assert_eq!(found.len(), 1, "{diags:?}");
    let d = found[0];
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.file.as_deref(), Some("schema/public/customer.json"));
    assert_eq!(d.json_path.as_deref(), Some("$.fields[0].nullable"));
    assert_eq!(
        d.fix,
        Some(Fix::Patch {
            file: "schema/public/customer.json".into(),
            ops: vec![PatchOp::Replace {
                path: "/fields/0/nullable".into(),
                value: serde_json::Value::Bool(false)
            }]
        })
    );
    // a nullable non-key field is fine
    let (mut p, _) = project();
    entity_mut(&mut p, "customer").fields[2].nullable = true;
    assert!(rule(&validate(&p), PRIMARY_KEY_NULLABLE).is_empty());
}

#[test]
fn foreign_key_arity_must_match() {
    let (mut p, _) = project();
    let extra = find(&p, "order").fields[0].id;
    entity_mut(&mut p, "order").foreign_keys[0]
        .fields
        .push(extra);
    let diags = validate(&p);
    let found = rule(&diags, FOREIGN_KEY_ARITY);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(found[0].json_path.as_deref(), Some("$.foreign_keys[0]"));
}

#[test]
fn foreign_key_types_must_be_compatible() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").fields[1].ty = LogicalType::Uuid;
    let diags = validate(&p);
    let found = rule(&diags, FOREIGN_KEY_TYPE);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(
        found[0].json_path.as_deref(),
        Some("$.foreign_keys[0].fields[0]")
    );
}

#[test]
fn text_length_may_differ_between_foreign_key_sides() {
    let (mut p, _) = project();
    entity_mut(&mut p, "customer").fields[0].ty = LogicalType::Text { max_len: Some(10) };
    entity_mut(&mut p, "order").fields[1].ty = LogicalType::Text { max_len: None };
    assert!(rule(&validate(&p), FOREIGN_KEY_TYPE).is_empty());
}

#[test]
fn foreign_key_target_must_be_a_key() {
    let (mut p, _) = project();
    let name = find(&p, "customer").fields[2].id;
    entity_mut(&mut p, "order").foreign_keys[0].target_fields = vec![name];
    entity_mut(&mut p, "order").fields[1].ty = LogicalType::Text { max_len: Some(5) };
    let diags = validate(&p);
    assert_eq!(rule(&diags, FOREIGN_KEY_TARGET).len(), 1, "{diags:?}");

    // unique key and unique index are accepted
    let (mut p, mut ids) = project();
    let email = find(&p, "customer").fields[1].id;
    let order = entity_mut(&mut p, "order");
    order.foreign_keys[0].target_fields = vec![email];
    order.fields[1].ty = LogicalType::Native;
    assert!(rule(&validate(&p), FOREIGN_KEY_TARGET).is_empty());

    let (mut p, _) = project();
    let name = find(&p, "customer").fields[2].id;
    let index_id = ids.next_id();
    entity_mut(&mut p, "customer").indexes.push(Index {
        id: index_id,
        name: "customer_name_key".into(),
        name_generated: false,
        unique: true,
        parts: vec![IndexPart::Field(name)],
        predicate: None,
        extensions: Extensions::default(),
    });
    let order = entity_mut(&mut p, "order");
    order.foreign_keys[0].target_fields = vec![name];
    order.fields[1].ty = LogicalType::Text { max_len: None };
    assert!(rule(&validate(&p), FOREIGN_KEY_TARGET).is_empty());
}

#[test]
fn names_must_not_be_empty() {
    let (mut p, _) = project();
    p.namespaces[0].name = " ".into();
    entity_mut(&mut p, "order").name = String::new();
    entity_mut(&mut p, "customer").fields[2].name = String::new();
    entity_mut(&mut p, "customer").unique_keys[0].name = Some(String::new());
    let diags = validate(&p);
    let found = rule(&diags, EMPTY_NAME);
    assert_eq!(found.len(), 4, "{diags:?}");
    assert!(
        found
            .iter()
            .any(|d| d.json_path.as_deref() == Some("$.fields[2].name"))
    );
    let (p, _) = project();
    assert!(rule(&validate(&p), EMPTY_NAME).is_empty());
}

#[test]
fn enum_values_must_be_non_empty_and_unique() {
    let (mut p, _) = project();
    let TypeKind::Enum { values } = &mut p.types[0].kind else {
        panic!("fixture type is an enum");
    };
    values.push(String::new());
    values.push("paid".into());
    let diags = validate(&p);
    let found = rule(&diags, ENUM_VALUE);
    assert_eq!(found.len(), 2, "{diags:?}");
    assert_eq!(found[0].file.as_deref(), Some("schema/types.json"));
    assert_eq!(found[0].json_path.as_deref(), Some("$.types[0].values[4]"));
    assert_eq!(found[1].json_path.as_deref(), Some("$.types[0].values[5]"));
}

fn add_fk(p: &mut Project, ids: &mut SeqIdGen, from: &str, to: &str, required: bool) {
    let target = find(p, to);
    let (target_id, target_pk) = (target.id, target.fields[0].id);
    let mut col = field(
        ids,
        &format!("{to}_ref"),
        LogicalType::Int { bits: IntBits::B64 },
    );
    col.nullable = !required;
    let col_id = col.id;
    let e = entity_mut(p, from);
    e.fields.push(col);
    e.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: format!("{from}_{to}_ref_fkey"),
        name_generated: false,
        fields: vec![col_id],
        target_entity: target_id,
        target_fields: vec![target_pk],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
}

#[test]
fn cycle_of_required_foreign_keys_is_a_warning() {
    let (mut p, mut ids) = project();
    add_fk(&mut p, &mut ids, "customer", "order", true);
    let diags = validate(&p);
    let found = rule(&diags, FOREIGN_KEY_CYCLE);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(found[0].severity, Severity::Warning);
    assert!(found[0].target.is_some());
    assert!(found[0].message.contains("`customer`") && found[0].message.contains("`order`"));
    assert!(found[0].file.is_some() && found[0].json_path.is_some());
}

#[test]
fn nullable_or_deferrable_edges_break_the_cycle() {
    let (mut p, mut ids) = project();
    add_fk(&mut p, &mut ids, "customer", "order", false);
    assert!(rule(&validate(&p), FOREIGN_KEY_CYCLE).is_empty());

    let (mut p, mut ids) = project();
    add_fk(&mut p, &mut ids, "customer", "order", true);
    entity_mut(&mut p, "customer").foreign_keys[0].extensions =
        extension(1, serde_json::json!({ "deferrable": true }));
    assert!(rule(&validate(&p), FOREIGN_KEY_CYCLE).is_empty());
}

#[test]
fn self_reference_that_is_required_is_a_cycle() {
    let (mut p, mut ids) = project();
    add_fk(&mut p, &mut ids, "customer", "customer", true);
    assert_eq!(rule(&validate(&p), FOREIGN_KEY_CYCLE).len(), 1);
    let (mut p, mut ids) = project();
    add_fk(&mut p, &mut ids, "customer", "customer", false);
    assert!(rule(&validate(&p), FOREIGN_KEY_CYCLE).is_empty());
}

#[test]
fn rule_catalog_lists_every_emitted_rule_once() {
    let ids: Vec<_> = RULES.iter().map(|r| r.0).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len());
    for expected in [
        DUPLICATE_ID,
        KEY_FIELD_OWNER,
        FOREIGN_KEY_CYCLE,
        "DB-FMT-003",
    ] {
        assert!(ids.contains(&expected));
    }
}

#[test]
fn integer_width_difference_is_only_a_warning() {
    use databee_model::{IntBits, Severity};
    let (mut p, _) = project();
    entity_mut(&mut p, "customer").fields[0].ty = LogicalType::Int { bits: IntBits::B64 };
    entity_mut(&mut p, "order").fields[1].ty = LogicalType::Int { bits: IntBits::B32 };
    let diags = validate(&p);
    let found = rule(&diags, FOREIGN_KEY_TYPE);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(found[0].severity, Severity::Warning);
}
