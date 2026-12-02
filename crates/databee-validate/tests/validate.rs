use databee_model::*;
use databee_validate::*;

fn field(ids: &mut SeqIdGen, name: &str, ty: LogicalType) -> Field {
    Field {
        optional: false,
        sensitive: false,
        id: ids.next_id(),
        name: name.to_owned(),
        ty,
        nullable: false,
        default: None,
        comment: None,
        children: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    }
}

fn entity(ids: &mut SeqIdGen, namespace: Id, name: &str, fields: Vec<Field>) -> Entity {
    Entity {
        id: ids.next_id(),
        namespace,
        name: name.to_owned(),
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
}

/// Valid project: one namespace, entities `a` and `b` with a foreign key b -> a.
fn valid() -> (Project, SeqIdGen) {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("p");
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let int = LogicalType::Int { bits: IntBits::B32 };
    let a_id = field(&mut ids, "id", int.clone());
    let mut a = entity(&mut ids, ns, "a", vec![a_id]);
    a.primary_key = Some(Key {
        id: ids.next_id(),
        name: None,
        name_generated: false,
        fields: vec![a.fields[0].id],
        extensions: Extensions::default(),
    });
    let b_id = field(&mut ids, "id", int.clone());
    let b_a = field(&mut ids, "a_id", int);
    let mut b = entity(&mut ids, ns, "b", vec![b_id, b_a]);
    b.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "b_a_fkey".into(),
        name_generated: false,
        fields: vec![b.fields[1].id],
        target_entity: a.id,
        target_fields: vec![a.fields[0].id],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    p.entities.push(a);
    p.entities.push(b);
    (p, ids)
}

fn rules(p: &Project) -> Vec<String> {
    validate(p).into_iter().map(|d| d.rule_id).collect()
}

#[test]
fn valid_project_has_no_diagnostics() {
    assert!(validate(&valid().0).is_empty());
}

#[test]
fn duplicate_ids_are_reported() {
    let (mut p, _) = valid();
    p.entities[1].fields[1].id = p.entities[0].fields[0].id;
    p.entities[1].foreign_keys[0].fields[0] = p.entities[0].fields[0].id;
    let diags = validate(&p);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].rule_id, DUPLICATE_ID);
    assert_eq!(diags[0].target, Some(p.entities[0].fields[0].id));
}

#[test]
fn unknown_references_are_reported() {
    let (mut p, mut ids) = valid();
    let ghost = ids.next_id();
    p.entities[0].namespace = ghost;
    p.entities[1].foreign_keys[0].target_entity = ghost;
    p.entities[1].foreign_keys[0].fields[0] = ghost;
    p.entities[1].fields[0].ty = LogicalType::Array {
        item: Box::new(LogicalType::Enum { type_id: ghost }),
    };
    p.entities[1].indexes.push(Index {
        id: ids.next_id(),
        name: "i".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(ghost)],
        predicate: None,
        extensions: Extensions::default(),
    });
    // namespace, fk entity, fk field, enum type, index field
    assert_eq!(rules(&p), vec![UNKNOWN_REFERENCE; 5]);
}

#[test]
fn unknown_target_field_is_reported() {
    let (mut p, mut ids) = valid();
    p.entities[1].foreign_keys[0].target_fields[0] = ids.next_id();
    assert_eq!(rules(&p), [UNKNOWN_REFERENCE]);
}

#[test]
fn target_field_must_belong_to_target_entity() {
    let (mut p, _) = valid();
    p.entities[1].foreign_keys[0].target_fields[0] = p.entities[1].fields[0].id;
    assert_eq!(rules(&p), [KEY_FIELD_OWNER]);
}

#[test]
fn duplicate_names_are_reported_per_scope() {
    let (mut p, mut ids) = valid();
    let ns = p.namespaces[0].id;
    // entity name clash in the same namespace
    p.entities.push(entity(&mut ids, ns, "a", vec![]));
    // field name clash within one entity
    let dup = field(&mut ids, "id", LogicalType::Bool);
    p.entities[1].fields.push(dup);
    // the same field name in different entities and namespaces is fine
    let other = ids.next_id();
    p.namespaces.push(Namespace {
        id: other,
        name: "other".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let f = field(&mut ids, "id", LogicalType::Bool);
    p.entities.push(entity(&mut ids, other, "a", vec![f]));
    let diags = validate(&p);
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(diags.iter().all(|d| d.rule_id == DUPLICATE_NAME));
}

#[test]
fn duplicate_namespace_and_constraint_names_are_reported() {
    let (mut p, mut ids) = valid();
    p.namespaces.push(Namespace {
        id: ids.next_id(),
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    p.entities[1].checks.push(Check {
        id: ids.next_id(),
        name: "b_a_fkey".into(),
        name_generated: false,
        expr: Expr::new("true"),
        extensions: Extensions::default(),
    });
    assert_eq!(rules(&p), [DUPLICATE_NAME, DUPLICATE_NAME]);
}
