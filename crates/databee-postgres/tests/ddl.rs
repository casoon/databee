//! DDL emission is pure: this test file needs neither the `live` feature nor a database.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_model::*;
use databee_postgres::emit_ddl;
use fixture::*;
use serde_json::json;

fn rules(ds: &[Diagnostic]) -> Vec<&str> {
    ds.iter().map(|d| d.rule_id.as_str()).collect()
}

#[test]
fn fixture_ddl_snapshot() {
    let (project, _) = project();
    let artifact = emit_ddl(&project).unwrap();
    let diagnostics: Vec<String> = artifact.diagnostics.iter().map(|d| d.to_string()).collect();
    insta::assert_snapshot!(format!(
        "{}\n-- diagnostics: {diagnostics:?}\n",
        artifact.to_sql()
    ));
    assert_eq!(rules(&artifact.diagnostics), ["DB-DDL-003"]);
    // Every statement names the model object it came from.
    assert!(artifact.statements.iter().all(|s| s.object.is_some()));
}

#[test]
fn output_does_not_depend_on_model_order() {
    let (project, _) = project();
    let mut reversed = project.clone();
    reversed.entities.reverse();
    reversed.types.reverse();
    for e in &mut reversed.entities {
        e.foreign_keys.reverse();
        e.indexes.reverse();
    }
    assert_eq!(
        emit_ddl(&project).unwrap().to_sql(),
        emit_ddl(&reversed).unwrap().to_sql()
    );
}

/// One table `t` in schema `we"ird` with the given column.
fn single(ty: LogicalType, ext: Option<serde_json::Value>) -> Project {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("p");
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "we\"ird".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let mut f = field(&mut ids, "c", ty);
    f.nullable = true;
    if let Some(data) = ext {
        f.extensions = extension(1, data);
    }
    p.entities.push(entity(&mut ids, ns, "t", vec![f]));
    p
}

fn column_sql(ty: LogicalType, ext: Option<serde_json::Value>) -> String {
    let sql = emit_ddl(&single(ty, ext)).unwrap().to_sql();
    let line = sql.lines().find(|l| l.starts_with("    \"c\"")).unwrap();
    line.trim().trim_start_matches("\"c\" ").to_owned()
}

#[test]
fn types_are_the_inverse_of_the_introspection_mapping() {
    let int = |b| LogicalType::Int { bits: b };
    assert_eq!(column_sql(int(IntBits::B16), None), "smallint");
    assert_eq!(column_sql(int(IntBits::B32), None), "integer");
    assert_eq!(column_sql(LogicalType::Bool, None), "boolean");
    assert_eq!(
        column_sql(
            LogicalType::Decimal {
                precision: 12,
                scale: 2
            },
            None
        ),
        "numeric(12,2)"
    );
    assert_eq!(
        column_sql(LogicalType::Text { max_len: None }, None),
        "text"
    );
    assert_eq!(
        column_sql(LogicalType::Text { max_len: Some(9) }, None),
        "character varying(9)"
    );
    assert_eq!(column_sql(LogicalType::Json, None), "jsonb");
    assert_eq!(
        column_sql(LogicalType::Json, Some(json!({"type": "json"}))),
        "json"
    );
    assert_eq!(
        column_sql(
            LogicalType::Timestamp { tz: true },
            Some(json!({"precision": 3}))
        ),
        "timestamp(3) with time zone"
    );
    assert_eq!(
        column_sql(LogicalType::Time { tz: false }, None),
        "time without time zone"
    );
    assert_eq!(
        column_sql(
            LogicalType::Array {
                item: Box::new(LogicalType::Text { max_len: None })
            },
            None
        ),
        "text[]"
    );
    assert_eq!(
        column_sql(
            LogicalType::Array {
                item: Box::new(LogicalType::Native)
            },
            Some(json!({"item": {"type": "inet"}}))
        ),
        "inet[]"
    );
    // The extension wins over the logical type.
    assert_eq!(
        column_sql(
            LogicalType::Text { max_len: Some(3) },
            Some(json!({"type": "character(3)"}))
        ),
        "character(3)"
    );
}

#[test]
fn identifiers_are_quoted_and_comments_escaped() {
    let mut p = single(LogicalType::Bool, None);
    p.entities[0].comment = Some("it's".into());
    let sql = emit_ddl(&p).unwrap().to_sql();
    assert!(
        sql.contains("CREATE SCHEMA IF NOT EXISTS \"we\"\"ird\";"),
        "{sql}"
    );
    assert!(sql.contains("CREATE TABLE \"we\"\"ird\".\"t\" ("), "{sql}");
    assert!(
        sql.contains("COMMENT ON TABLE \"we\"\"ird\".\"t\" IS 'it''s';"),
        "{sql}"
    );
    assert!(!sql.contains("CREATE SCHEMA IF NOT EXISTS \"public\""));
}

#[test]
fn native_without_extension_is_an_error() {
    let errors = emit_ddl(&single(LogicalType::Native, None)).unwrap_err();
    assert_eq!(rules(&errors), ["DB-DDL-001"]);
}

#[test]
fn document_types_are_not_representable() {
    for ty in [
        LogicalType::Object,
        LogicalType::Union {
            variants: vec![LogicalType::Bool],
        },
    ] {
        let errors = emit_ddl(&single(ty, None)).unwrap_err();
        assert_eq!(rules(&errors), ["DB-DDL-002"]);
        assert!(
            errors[0]
                .message
                .contains("not representable in PostgreSQL")
        );
    }
}

#[test]
fn extension_types_warn_but_builtin_native_types_do_not() {
    let ok = emit_ddl(&single(LogicalType::Native, Some(json!({"type": "inet"})))).unwrap();
    assert!(ok.diagnostics.is_empty());
    let warn = emit_ddl(&single(
        LogicalType::Native,
        Some(json!({"type": "citext"})),
    ))
    .unwrap();
    assert_eq!(rules(&warn.diagnostics), ["DB-DDL-003"]);
    assert_eq!(warn.diagnostics[0].severity, Severity::Warning);
}

#[test]
fn index_is_built_from_parts_and_ignores_the_stored_definition() {
    let (mut project, mut ids) = project();
    let order = project
        .entities
        .iter_mut()
        .find(|e| e.name == "order")
        .unwrap();
    let customer_id = order.fields[1].id;
    order.indexes.push(Index {
        id: ids.next_id(),
        name: "order_cover_idx".into(),
        name_generated: false,
        unique: true,
        parts: vec![
            IndexPart::Field(customer_id),
            IndexPart::Expr(Expr {
                source: "lower(x)".into(),
                canonical: Some("lower(y)".into()),
            }),
        ],
        predicate: Some(Expr::new("total > 0")),
        extensions: extension(
            1,
            json!({"method": "btree", "include": ["total"], "definition": "CREATE INDEX stale ON t (x)"}),
        ),
    });
    let sql = emit_ddl(&project).unwrap().to_sql();
    assert!(
        sql.contains(
            "CREATE UNIQUE INDEX \"order_cover_idx\" ON \"public\".\"order\" USING btree (\"customer_id\", (lower(y))) INCLUDE (total) WHERE total > 0;"
        ),
        "{sql}"
    );
    assert!(!sql.contains("stale"));
}

#[test]
fn identity_generated_and_foreign_key_options() {
    let (mut project, _) = project();
    let order = project
        .entities
        .iter_mut()
        .find(|e| e.name == "order")
        .unwrap();
    order.fields[0].extensions = extension(1, json!({"identity": "by_default"}));
    order.fields[3].extensions = extension(1, json!({"generated": "(qty * 2)"}));
    order.foreign_keys[0].on_delete = RefAction::Cascade;
    order.foreign_keys[0].extensions =
        extension(1, json!({"deferrable": true, "initially_deferred": true}));
    let sql = emit_ddl(&project).unwrap().to_sql();
    assert!(
        sql.contains("\"id\" bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL"),
        "{sql}"
    );
    assert!(
        sql.contains("\"total\" numeric(12,2) GENERATED ALWAYS AS ((qty * 2)) STORED NOT NULL"),
        "{sql}"
    );
    assert!(
        sql.contains(
            "REFERENCES \"public\".\"customer\" (\"id\") ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED;"
        ),
        "{sql}"
    );
}

/// A table `t` in `public` with a serial `id` (owned sequence `t_id_seq`) and a bigint
/// `n` that owns a sequence with custom parameters.
fn serial_table() -> Project {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("p");
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let mut id = field(&mut ids, "id", LogicalType::Int { bits: IntBits::B32 });
    id.default = Some(Expr::new("nextval('t_id_seq'::regclass)"));
    id.extensions = extension(
        1,
        json!({"sequence": {"schema": "public", "name": "t_id_seq", "as": "integer"}}),
    );
    let mut n = field(&mut ids, "n", LogicalType::Int { bits: IntBits::B64 });
    n.default = Some(Expr::new("nextval('t_n_seq'::regclass)"));
    n.extensions = extension(
        1,
        json!({"sequence": {
            "schema": "public", "name": "t_n_seq", "as": "bigint",
            "start": 100, "increment": 5, "min": 10, "max": 100000, "cache": 3, "cycle": true
        }}),
    );
    let mut t = entity(&mut ids, ns, "t", vec![id, n]);
    t.primary_key = Some(Key {
        id: ids.next_id(),
        name: None,
        name_generated: false,
        fields: vec![t.fields[0].id],
        extensions: Extensions::default(),
    });
    p.entities.push(t);
    p
}

#[test]
fn owned_sequences_are_created_before_and_attached_after_their_table() {
    let p = serial_table();
    let sql = emit_ddl(&p).unwrap().to_sql();
    insta::assert_snapshot!(sql);
    // The model order does not matter.
    let mut q = p.clone();
    q.entities[0].fields.reverse();
    let reversed = emit_ddl(&q).unwrap().to_sql();
    assert!(reversed.starts_with("CREATE SEQUENCE \"public\".\"t_id_seq\" AS integer;"));
    assert!(reversed.contains("OWNED BY \"public\".\"t\".\"n\""));
}
