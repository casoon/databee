//! The SQLite DDL emitter on hand-made models (pure, no database).

use databee_model::*;
use databee_sqlite::{emit_ddl, extensions};
use serde_json::{Value, json};

fn ext(v: Value) -> Extensions {
    let Value::Object(m) = v else { panic!() };
    extensions(m)
}

fn field(ids: &mut SeqIdGen, name: &str, ty: LogicalType, nullable: bool, data: Value) -> Field {
    Field {
        optional: false,
        sensitive: false,
        id: ids.next_id(),
        name: name.into(),
        ty,
        nullable,
        default: None,
        comment: None,
        children: vec![],
        meta: Meta::default(),
        extensions: ext(data),
    }
}

fn table(ids: &mut SeqIdGen, ns: Id, name: &str, fields: Vec<Field>, data: Value) -> Entity {
    Entity {
        id: ids.next_id(),
        namespace: ns,
        name: name.into(),
        kind: EntityKind::Table,
        comment: None,
        primary_key: Some(Key {
            id: ids.next_id(),
            name: None,
            name_generated: false,
            fields: vec![fields[0].id],
            extensions: Extensions::default(),
        }),
        fields,
        unique_keys: vec![],
        foreign_keys: vec![],
        checks: vec![],
        indexes: vec![],
        meta: Meta::default(),
        extensions: ext(data),
    }
}

fn project() -> (Project, SeqIdGen) {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("shop");
    p.dialect = Dialect::Sqlite;
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "main".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let id = field(
        &mut ids,
        "id",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({"autoincrement": true}),
    );
    let mut name = field(
        &mut ids,
        "name",
        LogicalType::Text { max_len: None },
        false,
        json!({"collation": "NOCASE"}),
    );
    name.default = Some(Expr::new("'x'"));
    let double = field(
        &mut ids,
        "double",
        LogicalType::Int { bits: IntBits::B64 },
        true,
        json!({"generated": "id * 2", "storage": "virtual"}),
    );
    let mut parent = table(
        &mut ids,
        ns,
        "parent",
        vec![id, name, double],
        json!({"strict": true}),
    );
    let name_id = parent.fields[1].id;
    parent.unique_keys.push(Key {
        id: ids.next_id(),
        name: Some("sqlite_autoindex_parent_1".into()),
        name_generated: true,
        fields: vec![name_id],
        extensions: Extensions::default(),
    });
    parent.checks.push(Check {
        id: ids.next_id(),
        name: "named".into(),
        name_generated: false,
        expr: Expr::new("length(name) > 1"),
        extensions: Extensions::default(),
    });
    parent.indexes.push(Index {
        id: ids.next_id(),
        name: "idx_name".into(),
        name_generated: false,
        unique: true,
        parts: vec![
            IndexPart::Field(name_id),
            IndexPart::Expr(Expr::new("lower(name)")),
        ],
        predicate: Some(Expr::new("name IS NOT NULL")),
        extensions: ext(json!({"parts": [{"desc": true, "collation": "NOCASE"}]})),
    });
    let cid = field(
        &mut ids,
        "a",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({}),
    );
    let cb = field(
        &mut ids,
        "p",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({}),
    );
    let mut child = table(
        &mut ids,
        ns,
        "child",
        vec![cid, cb],
        json!({"without_rowid": true}),
    );
    child.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "fk_x".into(),
        name_generated: false,
        fields: vec![child.fields[1].id],
        target_entity: parent.id,
        target_fields: vec![parent.fields[0].id],
        on_delete: RefAction::Cascade,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    p.entities.push(parent);
    p.entities.push(child);
    (p, ids)
}

#[test]
fn tables_are_emitted_with_constraints_inside() {
    let (p, _) = project();
    let artifact = emit_ddl(&p).unwrap();
    assert!(artifact.diagnostics.is_empty());
    assert_eq!(
        artifact.to_sql(),
        "CREATE TABLE \"child\" (
    \"a\" INTEGER NOT NULL,
    \"p\" INTEGER NOT NULL,
    PRIMARY KEY (\"a\"),
    CONSTRAINT \"fk_x\" FOREIGN KEY (\"p\") REFERENCES \"parent\" (\"id\") ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE \"parent\" (
    \"id\" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    \"name\" TEXT COLLATE NOCASE NOT NULL DEFAULT 'x',
    \"double\" INTEGER GENERATED ALWAYS AS (id * 2) VIRTUAL,
    UNIQUE (\"name\"),
    CONSTRAINT \"named\" CHECK (length(name) > 1)
) STRICT;

CREATE UNIQUE INDEX \"idx_name\" ON \"parent\" (\"name\" COLLATE NOCASE DESC, (lower(name))) WHERE name IS NOT NULL;
"
    );
}

#[test]
fn logical_types_of_another_dialect_get_sqlite_types() {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("x");
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let cols = vec![
        field(&mut ids, "id", LogicalType::Uuid, false, json!({})),
        field(&mut ids, "b", LogicalType::Bool, false, json!({})),
        field(
            &mut ids,
            "d",
            LogicalType::Decimal {
                precision: 10,
                scale: 2,
            },
            true,
            json!({}),
        ),
        field(
            &mut ids,
            "t",
            LogicalType::Timestamp { tz: true },
            true,
            json!({}),
        ),
    ];
    let mut e = table(&mut ids, ns, "t", cols, json!({}));
    e.comment = Some("dropped".into());
    p.entities.push(e);
    let artifact = emit_ddl(&p).unwrap();
    let sql = artifact.to_sql();
    for line in [
        "\"id\" TEXT NOT NULL",
        "\"b\" BOOLEAN NOT NULL",
        "\"d\" DECIMAL(10,2)",
        "\"t\" TIMESTAMP",
    ] {
        assert!(sql.contains(line), "{line}\n{sql}");
    }
    assert_eq!(artifact.diagnostics.len(), 1);
    assert_eq!(artifact.diagnostics[0].rule_id, "DB-DDL-008");
}

#[test]
fn what_sqlite_cannot_express_is_an_error() {
    let (mut p, mut ids) = project();
    let ns2 = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns2,
        name: "other".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let f = field(&mut ids, "span", LogicalType::Interval, true, json!({}));
    p.entities[0].fields.push(f);
    let errors = emit_ddl(&p).unwrap_err();
    assert_eq!(
        errors.iter().filter(|d| d.rule_id == "DB-DDL-002").count(),
        2,
        "{errors:?}"
    );
}
