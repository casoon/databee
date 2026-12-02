#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::collections::BTreeMap;

use databee_lint::*;
use databee_model::*;
use fixture::*;

fn rule<'a>(diags: &'a [Diagnostic], id: &str) -> Vec<&'a Diagnostic> {
    diags.iter().filter(|d| d.rule_id == id).collect()
}

fn entity_mut<'a>(p: &'a mut Project, name: &str) -> &'a mut Entity {
    p.entities.iter_mut().find(|e| e.name == name).unwrap()
}

fn run(p: &Project) -> Vec<Diagnostic> {
    lint(p, &LintConfig::default())
}

fn index(ids: &mut SeqIdGen, name: &str, fields: &[Id]) -> Index {
    Index {
        id: ids.next_id(),
        name: name.into(),
        name_generated: false,
        unique: false,
        parts: fields.iter().map(|f| IndexPart::Field(*f)).collect(),
        predicate: None,
        extensions: Extensions::default(),
    }
}

#[test]
fn fixture_only_has_the_text_limit_hint() {
    let diags = run(&project().0);
    assert_eq!(
        diags.iter().map(|d| d.rule_id.as_str()).collect::<Vec<_>>(),
        [TEXT_LIMIT]
    );
    assert_eq!(diags[0].severity, Severity::Info);
}

#[test]
fn pg001_table_without_primary_key() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").primary_key = None;
    let diags = run(&p);
    let found = rule(&diags, NO_PRIMARY_KEY);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].severity, Severity::Warning);
    assert_eq!(found[0].target, Some(find(&p, "order").id));
    assert_eq!(found[0].file.as_deref(), Some("schema/public/order.json"));
    // collections are not tables
    entity_mut(&mut p, "order").kind = EntityKind::Collection;
    assert!(rule(&run(&p), NO_PRIMARY_KEY).is_empty());
}

#[test]
fn pg002_foreign_key_without_index_gets_an_index_fix() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").indexes.clear();
    let diags = run(&p);
    let found = rule(&diags, UNINDEXED_FOREIGN_KEY);
    assert_eq!(found.len(), 1, "{diags:?}");
    let d = found[0];
    assert_eq!(d.severity, Severity::Warning);
    assert_eq!(d.json_path.as_deref(), Some("$.foreign_keys[0]"));
    let Some(Fix::Patch { file, ops }) = &d.fix else {
        panic!("no fix");
    };
    assert_eq!(file, "schema/public/order.json");
    // the entity has no `indexes` key in its file, so the fix creates it
    let [PatchOp::Add { path, value }] = ops.as_slice() else {
        panic!("{ops:?}");
    };
    assert_eq!(path, "/indexes");
    assert_eq!(value[0]["name"], "order_customer_id_idx");

    // applying it makes the finding disappear and adds a matching index
    let files = to_files(&p).unwrap();
    let fix = d.fix.as_ref().unwrap();
    let out = apply_fixes(&files, &[fix]);
    assert_eq!(out.applied, [0], "{:?}", out.rejected);
    let fixed = from_files(&out.files).unwrap();
    assert!(fixed.diagnostics.is_empty(), "{:?}", fixed.diagnostics);
    let order = find(&fixed.project, "order");
    assert_eq!(order.indexes.len(), 1);
    assert_eq!(
        order.indexes[0].parts,
        [IndexPart::Field(order.fields[1].id)]
    );
    assert!(rule(&run(&fixed.project), UNINDEXED_FOREIGN_KEY).is_empty());
}

#[test]
fn pg002_fix_appends_when_indexes_exist_and_new_ids_are_fresh() {
    let (mut p, mut ids) = project();
    let order = entity_mut(&mut p, "order");
    let status = order.fields[2].id;
    order.indexes = vec![index(&mut ids, "order_status_idx", &[status])];
    let diags = run(&p);
    let fix = rule(&diags, UNINDEXED_FOREIGN_KEY)[0].fix.clone().unwrap();
    let Fix::Patch { ops, .. } = &fix;
    let [PatchOp::Add { path, value }] = ops.as_slice() else {
        panic!();
    };
    assert_eq!(path, "/indexes/-");
    let new_id: Id = value["id"].as_str().unwrap().parse().unwrap();
    let used: Vec<Id> = p
        .entities
        .iter()
        .flat_map(|e| {
            e.fields
                .iter()
                .map(|f| f.id)
                .chain(e.indexes.iter().map(|i| i.id))
                .chain(e.foreign_keys.iter().map(|k| k.id))
                .chain(e.primary_key.iter().map(|k| k.id))
                .chain([e.id])
        })
        .collect();
    assert!(!used.contains(&new_id));
}

#[test]
fn pg002_recognizes_covering_indexes_and_keys() {
    let (mut p, mut ids) = project();
    let order_fields: Vec<Id> = find(&p, "order").fields.iter().map(|f| f.id).collect();
    let customer_ref = order_fields[1];

    // composite index with the key field first covers it
    let e = entity_mut(&mut p, "order");
    e.indexes = vec![index(&mut ids, "wide", &[customer_ref, order_fields[2]])];
    assert!(rule(&run(&p), UNINDEXED_FOREIGN_KEY).is_empty());

    // the key field in second position does not
    let e = entity_mut(&mut p, "order");
    e.indexes = vec![index(&mut ids, "wrong", &[order_fields[2], customer_ref])];
    assert_eq!(rule(&run(&p), UNINDEXED_FOREIGN_KEY).len(), 1);

    // a partial index does not
    let e = entity_mut(&mut p, "order");
    let mut partial = index(&mut ids, "partial", &[customer_ref]);
    partial.predicate = Some(Expr::new("status <> 'cancelled'"));
    e.indexes = vec![partial];
    assert_eq!(rule(&run(&p), UNINDEXED_FOREIGN_KEY).len(), 1);

    // the primary key covers a foreign key on its own fields
    let e = entity_mut(&mut p, "order");
    e.indexes.clear();
    e.primary_key.as_mut().unwrap().fields = vec![customer_ref];
    assert!(rule(&run(&p), UNINDEXED_FOREIGN_KEY).is_empty());
}

#[test]
fn pg002_composite_key_matches_in_any_order() {
    let (mut p, mut ids) = project();
    let order = entity_mut(&mut p, "order");
    let (a, b) = (order.fields[1].id, order.fields[2].id);
    order.foreign_keys[0].fields = vec![a, b];
    order.foreign_keys[0].target_fields = vec![a, b];
    order.indexes = vec![index(&mut ids, "ba", &[b, a])];
    assert!(rule(&run(&p), UNINDEXED_FOREIGN_KEY).is_empty());
}

#[test]
fn pg003_redundant_index() {
    let (mut p, mut ids) = project();
    let order = entity_mut(&mut p, "order");
    let (a, b) = (order.fields[1].id, order.fields[2].id);
    let short = index(&mut ids, "order_a_idx", &[a]);
    let short_id = short.id;
    order.indexes = vec![short, index(&mut ids, "order_ab_idx", &[a, b])];
    let diags = run(&p);
    let found = rule(&diags, PG003);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(found[0].target, Some(short_id));
    assert_eq!(found[0].severity, Severity::Warning);
    assert!(found[0].fix.is_none());
    assert!(found[0].message.contains("order_ab_idx"));
}

const PG003: &str = REDUNDANT_INDEX;

#[test]
fn pg003_negative_cases() {
    let (mut p, mut ids) = project();
    let order = entity_mut(&mut p, "order");
    let (a, b) = (order.fields[1].id, order.fields[2].id);

    // unique prefix is not redundant
    let mut unique = index(&mut ids, "u", &[a]);
    unique.unique = true;
    order.indexes = vec![unique, index(&mut ids, "ab", &[a, b])];
    assert!(rule(&run(&p), PG003).is_empty());

    // different predicates are not redundant
    let order = entity_mut(&mut p, "order");
    let mut partial = index(&mut ids, "p", &[a]);
    partial.predicate = Some(Expr::new("status = 'paid'"));
    order.indexes = vec![partial, index(&mut ids, "ab", &[a, b])];
    assert!(rule(&run(&p), PG003).is_empty());

    // not a prefix
    let order = entity_mut(&mut p, "order");
    order.indexes = vec![index(&mut ids, "b", &[b]), index(&mut ids, "ab", &[a, b])];
    assert!(rule(&run(&p), PG003).is_empty());
}

#[test]
fn pg003_identical_indexes_report_one() {
    let (mut p, mut ids) = project();
    let order = entity_mut(&mut p, "order");
    let a = order.fields[1].id;
    order.indexes = vec![index(&mut ids, "one", &[a]), index(&mut ids, "two", &[a])];
    let diags = run(&p);
    let found = rule(&diags, PG003);
    assert_eq!(found.len(), 1);
    assert!(found[0].message.contains("`two`"));
}

#[test]
fn pg005_text_limit() {
    let (mut p, _) = project();
    let diags = run(&p);
    let found = rule(&diags, TEXT_LIMIT);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].target, Some(find(&p, "customer").fields[2].id));
    assert_eq!(
        found[0].json_path.as_deref(),
        Some("$.fields[2].type.max_len")
    );
    entity_mut(&mut p, "customer").fields[2].ty = LogicalType::Text { max_len: None };
    assert!(rule(&run(&p), TEXT_LIMIT).is_empty());
}

#[test]
fn pg006_timestamp_without_time_zone() {
    let (mut p, _) = project();
    assert!(rule(&run(&p), TIMESTAMP_WITHOUT_ZONE).is_empty());
    entity_mut(&mut p, "order").fields[4].ty = LogicalType::Timestamp { tz: false };
    let diags = run(&p);
    let found = rule(&diags, TIMESTAMP_WITHOUT_ZONE);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].severity, Severity::Warning);
    assert_eq!(found[0].json_path.as_deref(), Some("$.fields[4].type.tz"));
}

#[test]
fn pg014_wide_table_without_comment() {
    let (mut p, mut ids) = project();
    let order = entity_mut(&mut p, "order");
    for i in 0..6 {
        order
            .fields
            .push(field(&mut ids, &format!("extra_{i}"), LogicalType::Bool));
    }
    assert_eq!(order.fields.len(), 11);
    let diags = run(&p);
    let found = rule(&diags, UNDOCUMENTED_TABLE);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].severity, Severity::Info);
    entity_mut(&mut p, "order").comment = Some("Customer orders".into());
    assert!(rule(&run(&p), UNDOCUMENTED_TABLE).is_empty());
    // exactly ten fields is fine
    let order = entity_mut(&mut p, "order");
    order.comment = None;
    order.fields.pop();
    assert_eq!(order.fields.len(), 10);
    assert!(rule(&run(&p), UNDOCUMENTED_TABLE).is_empty());
}

#[test]
fn severity_can_be_changed_or_switched_off() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").primary_key = None;
    let config = LintConfig {
        severity: BTreeMap::from([
            (NO_PRIMARY_KEY.to_owned(), RuleSeverity::Error),
            (TEXT_LIMIT.to_owned(), RuleSeverity::Off),
        ]),
        ..LintConfig::default()
    };
    let diags = lint(&p, &config);
    assert!(rule(&diags, TEXT_LIMIT).is_empty());
    assert_eq!(rule(&diags, NO_PRIMARY_KEY)[0].severity, Severity::Error);
}

fn suppression(rule: &str, target: Id, reason: Option<&str>) -> Suppression {
    Suppression {
        rule: rule.into(),
        target,
        reason: reason.map(Into::into),
    }
}

#[test]
fn suppression_with_reason_silences_the_rule_for_that_object() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").primary_key = None;
    entity_mut(&mut p, "customer").primary_key = None;
    let order = find(&p, "order").id;
    let config = LintConfig {
        suppress: vec![suppression(
            NO_PRIMARY_KEY,
            order,
            Some("legacy audit table"),
        )],
        ..LintConfig::default()
    };
    let diags = lint(&p, &config);
    let found = rule(&diags, NO_PRIMARY_KEY);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].target, Some(find(&p, "customer").id));
    assert!(rule(&diags, SUPPRESSION_WITHOUT_REASON).is_empty());
    assert!(rule(&diags, SUPPRESSION_UNKNOWN_TARGET).is_empty());
}

#[test]
fn suppression_without_reason_is_reported() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").primary_key = None;
    let order = find(&p, "order").id;
    for reason in [None, Some("  ")] {
        let config = LintConfig {
            suppress: vec![suppression(NO_PRIMARY_KEY, order, reason)],
            ..LintConfig::default()
        };
        let diags = lint(&p, &config);
        assert!(rule(&diags, NO_PRIMARY_KEY).is_empty());
        let found = rule(&diags, SUPPRESSION_WITHOUT_REASON);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].severity, Severity::Warning);
        assert_eq!(found[0].file.as_deref(), Some("project.toml"));
        assert_eq!(
            found[0].json_path.as_deref(),
            Some("$.lint.suppress[0].reason")
        );
    }
}

#[test]
fn suppression_of_a_missing_id_is_reported() {
    let (p, mut ids) = project();
    let ghost = ids.next_id();
    let config = LintConfig {
        suppress: vec![suppression(NO_PRIMARY_KEY, ghost, Some("gone"))],
        ..LintConfig::default()
    };
    let diags = lint(&p, &config);
    assert_eq!(rule(&diags, SUPPRESSION_UNKNOWN_TARGET).len(), 1);
}

#[test]
fn rule_catalog_is_unique() {
    let mut ids: Vec<_> = RULES.iter().map(|r| r.0).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), RULES.len());
    assert!(ids.contains(&"PG002") && ids.contains(&"DB-LINT-002"));
}

#[test]
fn pg016_nextval_of_an_unknown_sequence() {
    let (mut p, _) = project();
    let seq = |name: &str| {
        let mut e = Extensions::default();
        e.0.insert(
            "postgres".into(),
            Extension {
                version: 1,
                data: serde_json::json!({"sequence": {"schema": "public", "name": name, "as": "integer"}}),
            },
        );
        e
    };
    let customer = entity_mut(&mut p, "customer");
    customer.fields[0].default = Some(Expr::new("nextval('customer_id_seq'::regclass)"));
    let diags = run(&p);
    let found = rule(&diags, UNKNOWN_SEQUENCE);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].severity, Severity::Warning);
    assert_eq!(found[0].json_path.as_deref(), Some("$.fields[0].default"));

    // Owned-sequence metadata makes it known, also for another column that uses it.
    let customer = entity_mut(&mut p, "customer");
    customer.fields[0].extensions = seq("customer_id_seq");
    assert!(rule(&run(&p), UNKNOWN_SEQUENCE).is_empty());
    entity_mut(&mut p, "order").fields[0].default =
        Some(Expr::new("nextval('public.customer_id_seq'::regclass)"));
    assert!(rule(&run(&p), UNKNOWN_SEQUENCE).is_empty());
    entity_mut(&mut p, "order").fields[0].default = Some(Expr::new("nextval('other.x'::regclass)"));
    assert_eq!(rule(&run(&p), UNKNOWN_SEQUENCE).len(), 1);
}

#[test]
fn postgres_rules_are_scoped_by_dialect() {
    // The fixture has a text limit (PG005) and, once the index is gone, an unindexed foreign key.
    let (mut p, _) = project();
    entity_mut(&mut p, "order").indexes.clear();
    entity_mut(&mut p, "order").primary_key = None;
    let ids = |p: &Project| -> Vec<String> {
        let mut v: Vec<String> = run(p).iter().map(|d| d.rule_id.clone()).collect();
        v.sort();
        v.dedup();
        v
    };
    assert_eq!(ids(&p), [NO_PRIMARY_KEY, UNINDEXED_FOREIGN_KEY, TEXT_LIMIT]);

    p.dialect = Dialect::Sqlite;
    assert_eq!(ids(&p), [NO_PRIMARY_KEY, UNINDEXED_FOREIGN_KEY]);

    // InnoDB creates the index of a foreign key, and PostgreSQL-only rules stay quiet.
    p.dialect = Dialect::Mysql;
    assert_eq!(ids(&p), [NO_PRIMARY_KEY]);

    for rule in [TEXT_LIMIT, TIMESTAMP_WITHOUT_ZONE, UNKNOWN_SEQUENCE] {
        assert!(applies_to(rule, Dialect::Postgres));
        assert!(!applies_to(rule, Dialect::Mysql));
        assert!(!applies_to(rule, Dialect::Sqlite));
    }
    for rule in [NO_PRIMARY_KEY, REDUNDANT_INDEX, UNDOCUMENTED_TABLE] {
        assert!(Dialect::ALL.iter().all(|d| applies_to(rule, *d)));
    }
}

#[test]
fn pg017_identifier_over_63_bytes() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").name = "a".repeat(64);
    let diags = run(&p);
    let found = rule(&diags, IDENTIFIER_TOO_LONG);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(found[0].severity, Severity::Error);
    assert_eq!(found[0].json_path.as_deref(), Some("$.name"));
    assert_eq!(found[0].target, Some(find(&p, &"a".repeat(64)).id));
    assert!(
        found[0].message.contains("64 bytes"),
        "{}",
        found[0].message
    );
    assert!(
        found[0].message.contains("63 bytes"),
        "{}",
        found[0].message
    );

    entity_mut(&mut p, &"a".repeat(64)).name = "a".repeat(63);
    assert!(rule(&run(&p), IDENTIFIER_TOO_LONG).is_empty());
}

#[test]
fn pg017_counts_bytes_not_characters() {
    let (mut p, _) = project();
    let e = entity_mut(&mut p, "order");
    // 40 characters, 80 bytes
    e.fields[0].name = "ä".repeat(40);
    let diags = run(&p);
    let found = rule(&diags, IDENTIFIER_TOO_LONG);
    assert_eq!(found.len(), 1, "{diags:?}");
    assert_eq!(found[0].json_path.as_deref(), Some("$.fields[0].name"));
    assert!(found[0].message.contains("80 bytes"));
}

#[test]
fn pg017_names_equal_after_truncation() {
    let (mut p, mut ids) = project();
    let e = entity_mut(&mut p, "order");
    e.indexes[0].name = format!("{}x", "i".repeat(63));
    let mut other = e.indexes[0].clone();
    other.id = ids.next_id();
    other.name = format!("{}y", "i".repeat(63));
    e.indexes.push(other);
    let diags = run(&p);
    let found = rule(&diags, IDENTIFIER_TOO_LONG);
    assert_eq!(found.len(), 3, "{diags:?}"); // two too long, one collision
    assert!(found.iter().any(|d| d.message.contains("equal after")));
}

#[test]
fn pg017_relation_names_collide_across_tables_of_a_schema() {
    let (mut p, mut ids) = project();
    let long = "i".repeat(63);
    let mut idx = entity_mut(&mut p, "order").indexes[0].clone();
    idx.name = format!("{long}x");
    entity_mut(&mut p, "order").indexes[0] = idx.clone();
    idx.id = ids.next_id();
    idx.name = format!("{long}y");
    entity_mut(&mut p, "customer").indexes.push(idx);
    let diags = run(&p);
    let found = rule(&diags, IDENTIFIER_TOO_LONG);
    assert_eq!(found.len(), 3, "{diags:?}"); // two too long, one collision
    assert!(found.iter().any(|d| d.message.contains("equal after")));
}

#[test]
fn pg017_table_and_key_names_share_the_relation_namespace() {
    let (mut p, _) = project();
    let long = "k".repeat(63);
    entity_mut(&mut p, "order").name = format!("{long}a");
    entity_mut(&mut p, "customer")
        .primary_key
        .as_mut()
        .unwrap()
        .name = Some(format!("{long}b"));
    let diags = run(&p);
    let found = rule(&diags, IDENTIFIER_TOO_LONG);
    assert!(
        found.iter().any(|d| d.message.contains("equal after")),
        "{diags:?}"
    );
}

#[test]
fn pg017_constraint_names_collide_only_within_a_table() {
    let (mut p, mut ids) = project();
    let long = "c".repeat(63);
    let mut check = entity_mut(&mut p, "order").checks[0].clone();
    check.name = format!("{long}x");
    entity_mut(&mut p, "order").checks[0] = check.clone();
    check.id = ids.next_id();
    check.name = format!("{long}y");
    entity_mut(&mut p, "customer").checks.push(check);
    let diags = run(&p);
    let found = rule(&diags, IDENTIFIER_TOO_LONG);
    assert_eq!(found.len(), 2, "{diags:?}"); // only the length, no collision
    assert!(found.iter().all(|d| !d.message.contains("equal after")));
}

#[test]
fn pg017_only_for_postgres() {
    let (mut p, _) = project();
    entity_mut(&mut p, "order").name = "a".repeat(64);
    p.dialect = Dialect::Sqlite;
    assert!(rule(&run(&p), IDENTIFIER_TOO_LONG).is_empty());
}
