//! ALTER plans from model changes; needs no database.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_diff::diff;
use databee_model::*;
use databee_postgres::{AlterOptions, AlterPlan, LockLevel, Step, plan_alter};
use fixture::{entity, field, find};

fn plan(old: &Project, new: &Project) -> AlterPlan {
    plan_alter(old, new, &diff(old, new), &AlterOptions::default())
}

fn sqls(p: &AlterPlan) -> Vec<&str> {
    p.steps.iter().map(|s| s.sql.as_str()).collect()
}

fn step<'a>(p: &'a AlterPlan, needle: &str) -> &'a Step {
    p.steps
        .iter()
        .find(|s| s.sql.contains(needle))
        .unwrap_or_else(|| panic!("no step with `{needle}` in {:#?}", sqls(p)))
}

fn position(p: &AlterPlan, needle: &str) -> usize {
    p.steps
        .iter()
        .position(|s| s.sql.contains(needle))
        .unwrap_or_else(|| panic!("no step with `{needle}` in {:#?}", sqls(p)))
}

fn entity_mut<'a>(p: &'a mut Project, name: &str) -> &'a mut Entity {
    p.entities.iter_mut().find(|e| e.name == name).unwrap()
}

fn rules(p: &AlterPlan) -> Vec<&str> {
    p.diagnostics.iter().map(|d| d.rule_id.as_str()).collect()
}

fn model() -> (Project, SeqIdGen) {
    fixture::project()
}

#[test]
fn identical_models_need_no_steps() {
    let (old, _) = model();
    let p = plan(&old, &old.clone());
    assert!(p.steps.is_empty(), "{:?}", sqls(&p));
    assert!(p.diagnostics.is_empty());
    assert_eq!(p.from_hash, p.to_hash);
    assert_eq!(p.to_script().lines().count(), 3);
}

#[test]
fn rename_becomes_rename_not_drop_and_create() {
    let (old, _) = model();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    order.fields[2].name = "state".into();
    order.name = "purchase".into();
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TABLE \"public\".\"order\" RENAME TO \"purchase\"",
            "ALTER TABLE \"public\".\"purchase\" RENAME COLUMN \"status\" TO \"state\"",
        ]
    );
    assert!(p.steps.iter().all(|s| !s.destructive && !s.rewrite));
    assert_eq!(p.steps[0].lock, LockLevel::AccessExclusive);
}

#[test]
fn schema_type_constraint_and_index_renames() {
    let (old, _) = model();
    let mut new = old.clone();
    new.namespaces[0].name = "app".into();
    new.types[0].name = "state".into();
    let order = entity_mut(&mut new, "order");
    order.checks[0].name = "order_total_ok".into();
    order.indexes[0].name = "order_cust_idx".into();
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER SCHEMA \"public\" RENAME TO \"app\"",
            "ALTER TYPE \"app\".\"order_status\" RENAME TO \"state\"",
            "ALTER TABLE \"app\".\"order\" RENAME CONSTRAINT \"order_total_check\" TO \"order_total_ok\"",
            "ALTER INDEX \"app\".\"order_customer_id_idx\" RENAME TO \"order_cust_idx\"",
        ]
    );
}

#[test]
fn new_index_is_concurrent_and_outside_a_transaction() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    order.indexes.push(Index {
        id: ids.next_id(),
        name: "order_created_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(order.fields[4].id)],
        predicate: None,
        extensions: Extensions::default(),
    });
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "CREATE INDEX CONCURRENTLY \"order_created_idx\" ON \"public\".\"order\" (\"created_at\")"
        ]
    );
    assert!(!p.steps[0].transactional);
    assert_eq!(p.steps[0].lock, LockLevel::ShareUpdateExclusive);
    assert!(!p.steps[0].destructive);
}

#[test]
fn removed_index_is_dropped_concurrently_and_destructive() {
    let (old, _) = model();
    let mut new = old.clone();
    entity_mut(&mut new, "order").indexes.clear();
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        ["DROP INDEX CONCURRENTLY \"public\".\"order_customer_id_idx\""]
    );
    assert!(p.steps[0].destructive && !p.steps[0].transactional);
}

#[test]
fn new_foreign_key_is_not_valid_and_validated_in_its_own_step() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let customer = entity_mut(&mut new, "customer");
    let mut parent = field(
        &mut ids,
        "parent_id",
        LogicalType::Int { bits: IntBits::B64 },
    );
    parent.nullable = true;
    customer.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "customer_parent_fkey".into(),
        name_generated: false,
        fields: vec![parent.id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::SetNull,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    customer.fields.push(parent);
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TABLE \"public\".\"customer\" ADD COLUMN \"parent_id\" bigint",
            "ALTER TABLE \"public\".\"customer\" ADD CONSTRAINT \"customer_parent_fkey\" FOREIGN KEY (\"parent_id\") REFERENCES \"public\".\"customer\" (\"id\") ON DELETE SET NULL NOT VALID",
            "ALTER TABLE \"public\".\"customer\" VALIDATE CONSTRAINT \"customer_parent_fkey\"",
        ]
    );
    assert!(p.steps[1].transactional);
    assert!(!p.steps[2].transactional);
    assert_eq!(p.steps[2].lock, LockLevel::ShareUpdateExclusive);
    assert_eq!(p.steps[1].lock, LockLevel::ShareRowExclusive);
}

#[test]
fn new_check_is_not_valid_then_validated() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    entity_mut(&mut new, "order").checks.push(Check {
        id: ids.next_id(),
        name: "order_total_max".into(),
        name_generated: false,
        expr: Expr::new("total < 1000000"),
        extensions: Extensions::default(),
    });
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TABLE \"public\".\"order\" ADD CONSTRAINT \"order_total_max\" CHECK (total < 1000000) NOT VALID",
            "ALTER TABLE \"public\".\"order\" VALIDATE CONSTRAINT \"order_total_max\"",
        ]
    );
}

#[test]
fn not_null_on_an_existing_column_goes_through_a_validated_check() {
    let (old, _) = model();
    let mut old = old;
    entity_mut(&mut old, "order").fields[4].nullable = true;
    let new = model().0;
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TABLE \"public\".\"order\" ADD CONSTRAINT \"databee_nn_created_at\" CHECK (\"created_at\" IS NOT NULL) NOT VALID",
            "ALTER TABLE \"public\".\"order\" VALIDATE CONSTRAINT \"databee_nn_created_at\"",
            "ALTER TABLE \"public\".\"order\" ALTER COLUMN \"created_at\" SET NOT NULL",
            "ALTER TABLE \"public\".\"order\" DROP CONSTRAINT \"databee_nn_created_at\"",
        ]
    );
    let groups = p.groups();
    assert_eq!(
        groups.iter().map(|g| g.transactional).collect::<Vec<_>>(),
        [true, false, true]
    );
    // And back: dropping NOT NULL is a plain statement.
    let back = plan(&new, &old);
    assert_eq!(
        sqls(&back),
        ["ALTER TABLE \"public\".\"order\" ALTER COLUMN \"created_at\" DROP NOT NULL"]
    );
}

#[test]
fn not_null_column_without_default_needs_a_backfill() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let col = field(&mut ids, "region", LogicalType::Text { max_len: None });
    let col_id = col.id;
    entity_mut(&mut new, "customer").fields.push(col);
    let p = plan(&old, &new);
    assert_eq!(rules(&p), ["DB-ALT-001"]);
    assert_eq!(p.diagnostics[0].target, Some(col_id));
    assert!(!p.is_applicable());
    let s = step(&p, "ADD COLUMN \"region\" text NOT NULL");
    assert!(s.backfill_required);

    // With a default, or nullable, there is nothing to backfill.
    let mut ok = new.clone();
    entity_mut(&mut ok, "customer").fields[4].default = Some(Expr::new("'eu'::text"));
    assert!(plan(&old, &ok).is_applicable());
    entity_mut(&mut ok, "customer").fields[4].default = None;
    entity_mut(&mut ok, "customer").fields[4].nullable = true;
    let p = plan(&old, &ok);
    assert!(p.is_applicable() && !p.steps[0].backfill_required);
}

#[test]
fn type_changes_are_rewrites_unless_known_to_be_free() {
    let (old, _) = model();
    let change = |ty: LogicalType, field: usize, table: &str| {
        let mut new = old.clone();
        entity_mut(&mut new, table).fields[field].ty = ty;
        plan(&old, &new)
    };
    // varchar(200) -> varchar(300) and -> text: no rewrite.
    let p = change(LogicalType::Text { max_len: Some(300) }, 2, "customer");
    assert_eq!(
        sqls(&p),
        ["ALTER TABLE \"public\".\"customer\" ALTER COLUMN \"name\" TYPE character varying(300)"]
    );
    assert!(!p.steps[0].rewrite && !p.steps[0].destructive);
    let p = change(LogicalType::Text { max_len: None }, 2, "customer");
    assert!(!p.steps[0].rewrite && !p.steps[0].destructive);
    // varchar(200) -> varchar(100): narrowing.
    let p = change(LogicalType::Text { max_len: Some(100) }, 2, "customer");
    assert!(p.steps[0].rewrite && p.steps[0].destructive);
    // numeric(12,2) -> numeric(14,2): free; -> numeric(8,2): narrowing.
    let wider = LogicalType::Decimal {
        precision: 14,
        scale: 2,
    };
    let p = change(wider, 3, "order");
    assert!(!p.steps[0].rewrite);
    let narrower = LogicalType::Decimal {
        precision: 8,
        scale: 2,
    };
    let p = change(narrower, 3, "order");
    assert!(p.steps[0].rewrite && p.steps[0].destructive);
    // bigint -> integer narrows, bigint -> text is a rewrite only.
    let p = change(LogicalType::Int { bits: IntBits::B32 }, 0, "order");
    assert!(p.steps[0].rewrite && p.steps[0].destructive);
    let p = change(LogicalType::Text { max_len: None }, 0, "order");
    assert!(p.steps[0].rewrite && !p.steps[0].destructive);
}

#[test]
fn changing_a_foreign_key_column_recreates_the_key() {
    let (old, _) = model();
    let mut new = old.clone();
    entity_mut(&mut new, "order").fields[1].ty = LogicalType::Int { bits: IntBits::B32 };
    let p = plan(&old, &new);
    let drop = position(&p, "DROP CONSTRAINT \"order_customer_id_fkey\"");
    let alter = position(&p, "ALTER COLUMN \"customer_id\" TYPE integer");
    let add = position(&p, "ADD CONSTRAINT \"order_customer_id_fkey\"");
    assert!(drop < alter && alter < add, "{:#?}", sqls(&p));
    assert!(!p.steps[drop].destructive);
    assert!(p.steps[add].sql.ends_with("NOT VALID"));
}

#[test]
fn drops_come_first_and_are_destructive() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    // Drop the customer table, the order status column with its enum, and created_at.
    new.entities.retain(|e| e.name != "customer");
    new.types.clear();
    let order = entity_mut(&mut new, "order");
    order.foreign_keys.clear();
    order.fields.remove(4);
    order.fields.remove(2);
    let fresh = field(&mut ids, "id", LogicalType::Uuid);
    let table = entity(&mut ids, new.namespaces[0].id, "audit", vec![fresh]);
    new.entities.push(table);
    let p = plan(&old, &new);
    let fk = position(&p, "DROP CONSTRAINT \"order_customer_id_fkey\"");
    let column = position(&p, "DROP COLUMN \"created_at\"");
    let table = position(&p, "DROP TABLE \"public\".\"customer\"");
    let create = position(&p, "CREATE TABLE \"public\".\"audit\"");
    let ty = position(&p, "DROP TYPE \"public\".\"order_status\"");
    assert!(
        fk < column && column < table && table < create && create < ty,
        "{:#?}",
        sqls(&p)
    );
    for s in [fk, column, table, ty] {
        assert!(p.steps[s].destructive, "{}", p.steps[s].sql);
        assert_eq!(
            p.steps[s].lock == LockLevel::AccessExclusive,
            s != ty,
            "{}",
            p.steps[s].sql
        );
    }
}

#[test]
fn enum_values_are_added_in_place_and_never_removed() {
    let (old, _) = model();
    let mut new = old.clone();
    if let TypeKind::Enum { values } = &mut new.types[0].kind {
        values.insert(0, "draft".into());
        values.insert(3, "refunded".into());
        values.push("archived".into());
    }
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TYPE \"public\".\"order_status\" ADD VALUE IF NOT EXISTS 'draft' BEFORE 'pending'",
            "ALTER TYPE \"public\".\"order_status\" ADD VALUE IF NOT EXISTS 'refunded' AFTER 'paid'",
            "ALTER TYPE \"public\".\"order_status\" ADD VALUE IF NOT EXISTS 'archived' AFTER 'cancelled'",
        ]
    );
    assert!(p.steps.iter().all(|s| !s.transactional));

    let mut removed = old.clone();
    if let TypeKind::Enum { values } = &mut removed.types[0].kind {
        values.pop();
    }
    assert_eq!(rules(&plan(&old, &removed)), ["DB-ALT-002"]);
    let mut reordered = old.clone();
    if let TypeKind::Enum { values } = &mut reordered.types[0].kind {
        values.swap(0, 1);
    }
    let p = plan(&old, &reordered);
    assert_eq!(rules(&p), ["DB-ALT-002"]);
    assert!(!p.is_applicable());
}

#[test]
fn new_table_with_foreign_key_to_an_existing_one() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let public = new.namespaces[0].id;
    let customer = find(&new, "customer").clone();
    let note = field(&mut ids, "note", LogicalType::Text { max_len: None });
    let owner = field(&mut ids, "owner", LogicalType::Int { bits: IntBits::B64 });
    let mut table = entity(&mut ids, public, "note", vec![note, owner]);
    table.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "note_owner_fkey".into(),
        name_generated: false,
        fields: vec![table.fields[1].id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::Cascade,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    table.indexes.push(Index {
        id: ids.next_id(),
        name: "note_owner_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(table.fields[1].id)],
        predicate: None,
        extensions: Extensions::default(),
    });
    new.entities.push(table);
    let p = plan(&old, &new);
    assert_eq!(p.steps.len(), 3, "{:#?}", sqls(&p));
    // A new table needs neither NOT VALID nor concurrent index builds.
    assert!(p.steps.iter().all(|s| s.transactional));
    assert!(p.steps[1].sql.ends_with("ON DELETE CASCADE"));
    assert!(
        p.steps[2]
            .sql
            .starts_with("CREATE INDEX \"note_owner_idx\"")
    );
}

/// `order` dropped and created again under another name: same columns and constraints, new table ID.
fn recreated_order() -> (Project, Project, Id, Id) {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let order = find(&old, "order").clone();
    let mut fresh = order.clone();
    fresh.id = ids.next_id();
    fresh.name = "purchase".into();
    let fresh_id = fresh.id;
    new.entities.retain(|e| e.id != order.id);
    new.entities.push(fresh);
    (old, new, order.id, fresh_id)
}

#[test]
fn a_possible_rename_blocks_the_plan_until_confirmed() {
    let (old, new, removed, _) = recreated_order();
    let p = plan(&old, &new);
    assert_eq!(rules(&p), ["DB-ALT-003"]);
    assert_eq!(p.diagnostics[0].target, Some(removed));
    assert!(
        p.diagnostics[0]
            .message
            .contains("--rename public.order=public.purchase")
    );
    assert!(!p.is_applicable());
    assert!(p.steps.iter().any(|s| s.sql.starts_with("DROP TABLE")));

    let opts = AlterOptions {
        renames: vec![("public.order".into(), "public.purchase".into())],
    };
    let p = plan_alter(&old, &new, &diff(&old, &new), &opts);
    assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
    assert_eq!(
        sqls(&p),
        ["ALTER TABLE \"public\".\"order\" RENAME TO \"purchase\""]
    );
}

#[test]
fn a_confirmed_rename_can_come_with_other_changes_and_column_renames() {
    let (old, mut new, _, fresh) = recreated_order();
    let purchase = new.entities.iter_mut().find(|e| e.id == fresh).unwrap();
    // status -> state: a column with a new ID, same type.
    let mut ids = SeqIdGen::new();
    for _ in 0..100 {
        ids.next_id();
    }
    purchase.fields[2].id = ids.next_id();
    purchase.fields[2].name = "state".into();
    purchase.fields[3].nullable = true;
    let opts = AlterOptions {
        renames: vec![
            ("public.order".into(), "public.purchase".into()),
            ("public.order.status".into(), "public.purchase.state".into()),
        ],
    };
    let p = plan_alter(&old, &new, &diff(&old, &new), &opts);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TABLE \"public\".\"order\" RENAME TO \"purchase\"",
            "ALTER TABLE \"public\".\"purchase\" RENAME COLUMN \"status\" TO \"state\"",
            "ALTER TABLE \"public\".\"purchase\" ALTER COLUMN \"total\" DROP NOT NULL",
        ]
    );
}

#[test]
fn a_rename_that_matches_nothing_is_an_error() {
    let (old, _) = model();
    let opts = AlterOptions {
        renames: vec![("public.order".into(), "public.nothing".into())],
    };
    let p = plan_alter(&old, &old.clone(), &diff(&old, &old), &opts);
    assert_eq!(rules(&p), ["DB-ALT-006"]);
}

#[test]
fn comments_and_defaults_change_in_place() {
    let (old, _) = model();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    order.comment = Some("Customer orders".into());
    order.fields[4].default = None;
    order.fields[0].comment = Some("it's the key".into());
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "ALTER TABLE \"public\".\"order\" ALTER COLUMN \"created_at\" DROP DEFAULT",
            "COMMENT ON TABLE \"public\".\"order\" IS 'Customer orders'",
            "COMMENT ON COLUMN \"public\".\"order\".\"id\" IS 'it''s the key'",
        ]
    );
}

#[test]
fn unsupported_changes_are_errors() {
    let (old, _) = model();
    let mut new = old.clone();
    entity_mut(&mut new, "customer").fields[0].extensions = Extensions::default();
    let p = plan(&old, &new);
    // The fixture has no identity extension, so this is no change; use a real one.
    assert!(p.steps.is_empty());
    let mut new = old.clone();
    entity_mut(&mut new, "customer").fields[0].extensions =
        fixture::extension(1, serde_json::json!({"identity": "always"}));
    let p = plan(&old, &new);
    assert_eq!(rules(&p), ["DB-ALT-005"]);
}

#[test]
fn script_groups_transactional_steps_and_lists_risks() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let order = entity_mut(&mut new, "order");
    order.fields[3].ty = LogicalType::Decimal {
        precision: 8,
        scale: 2,
    };
    order.fields.remove(4);
    order.indexes.push(Index {
        id: ids.next_id(),
        name: "order_total_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(order.fields[3].id)],
        predicate: None,
        extensions: Extensions::default(),
    });
    let region = field(&mut ids, "region", LogicalType::Text { max_len: None });
    entity_mut(&mut new, "customer").fields.push(region);
    let p = plan(&old, &new);
    insta::assert_snapshot!(
        p.to_script()
            .replace(&p.from_hash, "<from>")
            .replace(&p.to_hash, "<to>")
    );
}

#[test]
fn plan_round_trips_through_json_and_hashes_are_stable() {
    let (old, _) = model();
    let mut new = old.clone();
    entity_mut(&mut new, "order").name = "purchase".into();
    let p = plan(&old, &new);
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<AlterPlan>(&json).unwrap(), p);
    assert_eq!(p.from_hash, databee_postgres::model_hash(&old));
    assert_ne!(p.from_hash, p.to_hash);
    assert_eq!(p.from_hash.len(), 64);
    // IDs are part of the schema files, so a model with other IDs has another hash.
    let other = model().0;
    assert_eq!(databee_postgres::model_hash(&other), p.from_hash);
}

#[test]
fn a_new_column_in_the_middle_gets_an_info_about_appending() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let mut note = field(&mut ids, "note", LogicalType::Text { max_len: None });
    note.nullable = true;
    let note_id = note.id;
    entity_mut(&mut new, "customer").fields.insert(1, note);
    let p = plan(&old, &new);
    assert_eq!(rules(&p), ["DB-ALT-008"]);
    assert_eq!(p.diagnostics[0].severity, Severity::Info);
    assert_eq!(p.diagnostics[0].target, Some(note_id));
    assert!(p.is_applicable());

    // At the end: nothing to say.
    let mut last = old.clone();
    let mut tail = field(&mut ids, "note", LogicalType::Text { max_len: None });
    tail.nullable = true;
    entity_mut(&mut last, "customer").fields.push(tail);
    assert!(plan(&old, &last).diagnostics.is_empty());
}

fn serial(ids: &mut SeqIdGen, table: &str, name: &str) -> Field {
    let seq = format!("{table}_{name}_seq");
    let mut f = field(ids, name, LogicalType::Int { bits: IntBits::B32 });
    f.default = Some(Expr::new(format!("nextval('{seq}'::regclass)")));
    f.extensions = fixture::extension(
        1,
        serde_json::json!({"sequence": {"schema": "public", "name": seq, "as": "integer", "start": 100}}),
    );
    f
}

#[test]
fn a_new_table_creates_its_owned_sequence_first() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let public = new.namespaces[0].id;
    let id = serial(&mut ids, "ticket", "id");
    new.entities
        .push(entity(&mut ids, public, "ticket", vec![id]));
    let p = plan(&old, &new);
    assert_eq!(
        sqls(&p),
        [
            "CREATE SEQUENCE \"public\".\"ticket_id_seq\" AS integer START WITH 100",
            "CREATE TABLE \"public\".\"ticket\" (\n    \"id\" integer DEFAULT nextval('ticket_id_seq'::regclass) NOT NULL\n)",
            "ALTER SEQUENCE \"public\".\"ticket_id_seq\" OWNED BY \"public\".\"ticket\".\"id\"",
        ]
    );
    assert!(p.steps.iter().all(|s| s.transactional && !s.destructive));
}

#[test]
fn a_new_column_creates_its_owned_sequence_first() {
    let (old, mut ids) = model();
    let mut new = old.clone();
    let seq = serial(&mut ids, "customer", "ticket");
    entity_mut(&mut new, "customer").fields.push(seq);
    let p = plan(&old, &new);
    let all = sqls(&p);
    assert_eq!(all.len(), 3, "{all:#?}");
    assert!(all[0].starts_with("CREATE SEQUENCE \"public\".\"customer_ticket_seq\""));
    assert!(all[1].starts_with("ALTER TABLE \"public\".\"customer\" ADD COLUMN \"ticket\""));
    assert!(all[2].ends_with("OWNED BY \"public\".\"customer\".\"ticket\""));
    assert!(p.steps[1].rewrite, "nextval default rewrites the table");
}

#[test]
fn dropping_a_column_or_table_leaves_the_owned_sequence_to_postgresql() {
    let (mut old, mut ids) = model();
    let seq = serial(&mut ids, "customer", "ticket");
    entity_mut(&mut old, "customer").fields.push(seq);
    let public = old.namespaces[0].id;
    let id = serial(&mut ids, "ticket", "id");
    old.entities
        .push(entity(&mut ids, public, "ticket", vec![id]));

    let mut new = old.clone();
    entity_mut(&mut new, "customer").fields.pop();
    new.entities.retain(|e| e.name != "ticket");
    let p = plan(&old, &new);
    let all = sqls(&p);
    assert!(
        all.iter().all(|s| !s.contains("SEQUENCE")),
        "OWNED BY drops the sequences with the column and the table: {all:#?}"
    );
    assert!(all.iter().any(|s| s.contains("DROP COLUMN \"ticket\"")));
    assert!(all.iter().any(|s| s.starts_with("DROP TABLE")));
    assert!(p.steps.iter().all(|s| s.destructive));
}
