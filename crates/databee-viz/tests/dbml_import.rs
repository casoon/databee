#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_diff::compare;
use databee_model::*;
use databee_viz::dbml::{REFERENCE, SYNTAX, UNSUPPORTED, from_dbml};
use databee_viz::to_dbml;
use fixture::*;

fn import(text: &str) -> (Project, Vec<Diagnostic>) {
    from_dbml(text, &mut SeqIdGen::new())
}

fn assert_equal(left: &Project, right: &Project) {
    let diffs = compare(left, right);
    assert!(diffs.is_empty(), "{diffs:#?}");
}

#[test]
fn fixture_round_trips() {
    let (p, _) = project();
    let (text, losses) = to_dbml(&p);
    assert!(losses.is_empty(), "{losses:?}");
    let (back, diagnostics) = import(&text);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    assert_equal(&p, &back);
    assert!(validate_ids(&back).is_empty());
    // Stable: exporting the import gives the same text.
    assert_eq!(to_dbml(&back).0, text);
}

/// Dangling references would show up as a missing target in compare; check IDs directly.
fn validate_ids(p: &Project) -> Vec<String> {
    let mut bad = Vec::new();
    for e in &p.entities {
        for fk in &e.foreign_keys {
            let target = p.entities.iter().find(|t| t.id == fk.target_entity);
            if target.is_none_or(|t| {
                fk.target_fields
                    .iter()
                    .any(|f| t.fields.iter().all(|x| x.id != *f))
            }) {
                bad.push(fk.name.clone());
            }
        }
    }
    bad
}

#[test]
fn introspection_style_model_round_trips() {
    // Everything named (nothing generated), composite keys, other namespace,
    // enum array, expression and typed index, 1:1 reference, actions.
    let (mut p, mut ids) = project();
    let sales = ids.next_id();
    p.namespaces.push(Namespace {
        id: sales,
        name: "sales".into(),
        comment: Some("Sales data".into()),
        extensions: Extensions::default(),
    });
    let int32 = LogicalType::Int { bits: IntBits::B32 };
    let status = p.types[0].id;
    let mut a = field(&mut ids, "a", int32.clone());
    a.default = Some(Expr::new("0"));
    let b = field(&mut ids, "b", int32.clone());
    let tags = field(
        &mut ids,
        "tags",
        LogicalType::Array {
            item: Box::new(LogicalType::Enum { type_id: status }),
        },
    );
    let mut note = field(&mut ids, "note", LogicalType::Text { max_len: None });
    note.nullable = true;
    note.comment = Some("it's \"quoted\"\nsecond line".into());
    let mut ts = field(&mut ids, "ts", LogicalType::Timestamp { tz: false });
    ts.extensions = extension(1, serde_json::json!({ "precision": 3 }));
    let other = field(
        &mut ids,
        "other_id",
        LogicalType::Int { bits: IntBits::B64 },
    );
    let fields = vec![a, b, tags, note, ts, other];
    let mut t = entity(&mut ids, sales, "pair", fields);
    t.comment = Some("A composite table".into());
    t.primary_key = Some(Key {
        id: ids.next_id(),
        name: Some("pair_custom_pk".into()),
        name_generated: false,
        fields: vec![t.fields[0].id, t.fields[1].id],
        extensions: Extensions::default(),
    });
    t.unique_keys.push(Key {
        id: ids.next_id(),
        name: Some("pair_ab_uniq".into()),
        name_generated: false,
        fields: vec![t.fields[0].id, t.fields[1].id],
        extensions: Extensions::default(),
    });
    t.indexes.push(Index {
        id: ids.next_id(),
        name: "pair_expr_idx".into(),
        name_generated: false,
        unique: true,
        parts: vec![
            IndexPart::Expr(Expr::new("lower(note)")),
            IndexPart::Field(t.fields[1].id),
        ],
        predicate: None,
        extensions: extension(1, serde_json::json!({ "method": "btree" })),
    });
    let customer = find(&p, "customer").clone();
    t.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "pair_other_fk".into(),
        name_generated: false,
        fields: vec![t.fields[5].id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::SetNull,
        on_update: RefAction::Cascade,
        extensions: Extensions::default(),
    });
    p.entities.push(t);
    p.canonicalize();

    let (text, losses) = to_dbml(&p);
    assert!(losses.is_empty(), "{losses:?}");
    let (back, diagnostics) = import(&text);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    assert_equal(&p, &back);
}

const SAMPLE: &str = r#"
// A line comment
/* a block
   comment */
Project shop {
  database_type: 'PostgreSQL'
  Note: 'Shop model'
}

Enum status {
  open [note: 'ignored']
  "in progress"
}

Table users as U [headercolor: #3498DB] {
  id integer [pk, increment_not_supported]
  name varchar(50) [not null, unique, note: '''
    multi
      line
  ''']
  state status [default: 'open']
  score decimal(10, 2) [default: -1.5]
  active bool [default: true]
  created timestamptz [default: `now()`]
  tags text[]
  Note: "Users of the shop"

  indexes {
    (name, state) [name: 'idx_users_name', type: btree]
    `lower(name)` [unique]
  }
  checks {
    `score >= -1` [name: 'users_score_check']
    `active is not null`
  }
}

Table "order items" {
  id int8 [pk]
  user_id int [ref: > U.id]
  order_id int [not null]
  sku text
  indexes {
    (id, order_id) [pk]
  }
}

Ref fk_items_user: "order items".user_id > users.id [delete: cascade, update: set null]
Ref: users.id - "order items".id
Ref long_form {
  users.id < "order items".order_id [delete: restrict]
}
"#;

#[test]
fn sample_imports_all_supported_constructs() {
    let (p, diagnostics) = import(SAMPLE);
    // `increment_not_supported` is an unknown setting; the duplicate primary key is ignored.
    let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("line 16") && m.contains("increment_not_supported")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("duplicate was ignored")),
        "{messages:?}"
    );
    assert!(diagnostics.iter().all(|d| d.severity == Severity::Warning));

    assert_eq!(p.name, "shop");
    let users = find(&p, "users");
    assert_eq!(users.comment.as_deref(), Some("Users of the shop"));
    assert_eq!(users.fields[1].ty, LogicalType::Text { max_len: Some(50) });
    assert_eq!(users.fields[1].comment.as_deref(), Some("multi\n  line"));
    assert!(!users.fields[1].nullable);
    assert_eq!(users.unique_keys[0].name.as_deref(), Some("users_name_key"));
    assert_eq!(users.fields[2].default.as_ref().unwrap().source, "'open'");
    assert_eq!(users.fields[3].default.as_ref().unwrap().source, "-1.5");
    assert_eq!(
        users.fields[3].ty,
        LogicalType::Decimal {
            precision: 10,
            scale: 2
        }
    );
    assert_eq!(users.fields[4].default.as_ref().unwrap().source, "true");
    assert_eq!(users.fields[5].ty, LogicalType::Timestamp { tz: true });
    assert_eq!(users.fields[5].default.as_ref().unwrap().source, "now()");
    assert_eq!(
        users.fields[6].ty,
        LogicalType::Array {
            item: Box::new(LogicalType::Text { max_len: None })
        }
    );
    assert!(matches!(users.fields[2].ty, LogicalType::Enum { .. }));
    assert_eq!(users.indexes.len(), 2);
    let named = users
        .indexes
        .iter()
        .find(|i| i.name == "idx_users_name")
        .unwrap();
    assert_eq!(named.parts.len(), 2);
    assert!(!named.name_generated);
    assert_eq!(
        named.extensions.0["postgres"].data,
        serde_json::json!({ "method": "btree" })
    );
    let expr = users.indexes.iter().find(|i| i.unique).unwrap();
    assert!(expr.name_generated);
    assert!(matches!(&expr.parts[0], IndexPart::Expr(e) if e.source == "lower(name)"));
    assert_eq!(users.checks.len(), 2);
    assert!(
        users
            .checks
            .iter()
            .any(|c| c.name == "users_score_check" && !c.name_generated)
    );
    assert!(users.checks.iter().any(|c| c.name_generated));

    let items = find(&p, "order items");
    assert_eq!(
        items.primary_key.as_ref().unwrap().fields.len(),
        1,
        "{items:?}"
    );
    // Inline ref, `fk_items_user` and the long-form `<` ref put keys on the items table;
    // `-` puts one on users.
    assert_eq!(items.foreign_keys.len(), 3);
    assert_eq!(users.foreign_keys.len(), 1);
    let named = items
        .foreign_keys
        .iter()
        .find(|f| f.name == "fk_items_user")
        .unwrap();
    assert_eq!(named.on_delete, RefAction::Cascade);
    assert_eq!(named.on_update, RefAction::SetNull);
}

#[test]
fn references_follow_the_operator() {
    let text = r#"
Table a { id int [pk] }
Table b { id int [pk]  a_id int }
Ref one: b.a_id > a.id [delete: cascade]
Ref: a.id < b.a_id
Ref: b.id - a.id
"#;
    let (p, diagnostics) = import(text);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let a = find(&p, "a");
    let b = find(&p, "b");
    // `>` and `<` both put the key on b (the many side); `-` puts it on the left (b).
    assert!(a.foreign_keys.is_empty());
    assert_eq!(b.foreign_keys.len(), 3);
    let one = b.foreign_keys.iter().find(|f| f.name == "one").unwrap();
    assert_eq!(one.on_delete, RefAction::Cascade);
    assert_eq!(one.target_entity, a.id);
    assert!(b.foreign_keys.iter().filter(|f| f.name_generated).count() == 2);
}

#[test]
fn composite_references() {
    let text = r#"
Table a { x int  y int  indexes { (x, y) [pk] } }
Table b { p int  q int }
Ref: b.(p, q) > a.(x, y)
"#;
    let (p, diagnostics) = import(text);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(find(&p, "b").foreign_keys[0].fields.len(), 2);
}

fn rules(diagnostics: &[Diagnostic]) -> Vec<(&str, &str)> {
    diagnostics
        .iter()
        .map(|d| (d.rule_id.as_str(), d.message.as_str()))
        .collect()
}

#[test]
fn unsupported_constructs_warn_with_line_and_are_skipped() {
    let text = "Table a {\n  id int [pk]\n}\n\nTableGroup g {\n  a\n}\n\nTablePartial tp {\n  x int\n}\nRecords a(id) {\n  1\n}\nNote sticky {\n  'hi'\n}\nTable b {\n  ~tp\n  id int\n}\nRef: a.id <> b.id\n";
    let (p, diagnostics) = import(text);
    let found = rules(&diagnostics);
    assert!(
        diagnostics
            .iter()
            .all(|d| d.rule_id == UNSUPPORTED && d.severity == Severity::Warning),
        "{found:?}"
    );
    for (line, what) in [
        (5, "TableGroup"),
        (9, "TablePartial"),
        (12, "Records"),
        (15, "Note"),
        (19, "~tp"),
        (22, "<>"),
    ] {
        assert!(
            found
                .iter()
                .any(|(_, m)| m.starts_with(&format!("line {line}:")) && m.contains(what)),
            "missing {what} at line {line}: {found:?}"
        );
    }
    assert_eq!(p.entities.len(), 2);
    assert!(find(&p, "b").foreign_keys.is_empty());
    assert_eq!(find(&p, "b").fields.len(), 1);
}

#[test]
fn syntax_errors_report_line_and_column() {
    let cases = [
        ("Table a {\n  id int [pk\n}\n", "line 3, column 1"),
        ("Table a {\n  id\n}\n", "line 3, column 1"),
        ("Table a { id int }\nEnum {\n", "line 2, column 6"),
        ("Table a { id int } $", "line 1, column 20"),
        ("Table a {\n  id int [note: 'open\n", "line 2, column 17"),
        ("/* open", "line 1, column 1"),
        ("Foo bar", "line 1, column 1"),
        ("Ref: a.id ? b.id", "line 1, column 11"),
    ];
    for (text, at) in cases {
        let (p, diagnostics) = import(text);
        let errors: Vec<_> = diagnostics.iter().filter(|d| d.is_error()).collect();
        assert_eq!(errors.len(), 1, "{text:?}: {diagnostics:?}");
        assert_eq!(errors[0].rule_id, SYNTAX);
        assert!(
            errors[0].message.starts_with(at),
            "{text:?}: {}",
            errors[0].message
        );
        assert!(p.entities.is_empty());
    }
}

#[test]
fn unresolved_references_are_errors_with_the_line() {
    let text = "Table a { id int }\n\nRef: a.id > missing.id\nRef: a.nope > a.id\n";
    let (_, diagnostics) = import(text);
    let found = rules(&diagnostics);
    assert!(
        found
            .iter()
            .any(|(r, m)| *r == REFERENCE && m.starts_with("line 3:") && m.contains("missing")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|(r, m)| *r == REFERENCE && m.starts_with("line 4:") && m.contains("nope")),
        "{found:?}"
    );
}

#[test]
fn types_map_through_the_postgres_mapping() {
    let text = r#"
Enum mood { happy }
Table t {
  a serial
  b "double precision"
  c varchar
  d inet
  e mood
  f public.mood[]
  g "timestamp(6) with time zone"
  h bigint[]
}
"#;
    let (p, diagnostics) = import(text);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let t = find(&p, "t");
    let ty = |i: usize| &t.fields[i].ty;
    assert_eq!(ty(0), &LogicalType::Native);
    assert_eq!(t.fields[0].extensions.0["postgres"].data["type"], "serial");
    assert_eq!(ty(1), &LogicalType::Float { bits: 64 });
    assert_eq!(ty(2), &LogicalType::Text { max_len: None });
    assert_eq!(
        t.fields[2].extensions.0["postgres"].data["type"],
        "character varying"
    );
    assert_eq!(ty(3), &LogicalType::Native);
    assert_eq!(t.fields[3].extensions.0["postgres"].data["type"], "inet");
    assert!(matches!(ty(4), LogicalType::Enum { .. }));
    assert!(
        matches!(ty(5), LogicalType::Array { item } if matches!(**item, LogicalType::Enum { .. }))
    );
    assert_eq!(ty(6), &LogicalType::Timestamp { tz: true });
    assert_eq!(t.fields[6].extensions.0["postgres"].data["precision"], 6);
    assert!(matches!(ty(7), LogicalType::Array { .. }));
}

#[test]
fn empty_input_is_an_empty_project() {
    let (p, diagnostics) = import("  // nothing\n");
    assert!(diagnostics.is_empty());
    assert!(p.entities.is_empty() && p.namespaces.is_empty());
}
