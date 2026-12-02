//! The SQL Server DDL emitter on hand-made models and on the committed pulled model (pure,
//! no server).

use std::path::Path;

use databee_model::*;
use databee_mssql::{emit_ddl, extensions};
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

fn project() -> (Project, SeqIdGen) {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("shop");
    p.dialect = Dialect::Mssql;
    let dbo = ids.next_id();
    p.namespaces.push(Namespace {
        id: dbo,
        name: "dbo".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let sales = ids.next_id();
    p.namespaces.push(Namespace {
        id: sales,
        name: "sa]les".into(),
        comment: Some("Sales, it's".into()),
        extensions: Extensions::default(),
    });
    let mut id = field(
        &mut ids,
        "id",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({"identity": {"seed": 100, "increment": 10}}),
    );
    id.comment = Some("the key".into());
    let mut name = field(
        &mut ids,
        "name",
        LogicalType::Text { max_len: Some(80) },
        false,
        json!({"collation": "Latin1_General_100_BIN2", "default_name": "df_t_name"}),
    );
    name.default = Some(Expr::new("N'x'"));
    let mut plain = field(
        &mut ids,
        "n",
        LogicalType::Int { bits: IntBits::B32 },
        true,
        json!({}),
    );
    plain.default = Some(Expr::new("((7))"));
    let at = field(
        &mut ids,
        "at",
        LogicalType::Timestamp { tz: true },
        true,
        json!({}),
    );
    let double = field(
        &mut ids,
        "double",
        LogicalType::Int { bits: IntBits::B32 },
        true,
        json!({"generated": "[id]*(2)", "storage": "stored"}),
    );
    let fields = vec![id, name, plain, at, double];
    let name_id = fields[1].id;
    let key_id = fields[0].id;
    let mut e = Entity {
        id: ids.next_id(),
        namespace: sales,
        name: "t".into(),
        kind: EntityKind::Table,
        comment: Some("A table".into()),
        primary_key: Some(Key {
            id: ids.next_id(),
            name: Some("pk_t".into()),
            name_generated: false,
            fields: vec![key_id],
            extensions: ext(json!({"clustered": false})),
        }),
        fields,
        unique_keys: vec![Key {
            id: ids.next_id(),
            name: Some("uq_name".into()),
            name_generated: false,
            fields: vec![name_id],
            extensions: ext(json!({"clustered": true})),
        }],
        foreign_keys: vec![],
        checks: vec![Check {
            id: ids.next_id(),
            name: "chk".into(),
            name_generated: false,
            expr: Expr::new("[id]>(0)"),
            extensions: Extensions::default(),
        }],
        indexes: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    };
    e.indexes.push(Index {
        id: ids.next_id(),
        name: "ix_name".into(),
        name_generated: false,
        unique: true,
        parts: vec![IndexPart::Field(name_id)],
        predicate: Some(Expr::new("[name]<>N''")),
        extensions: ext(json!({"include": ["n"], "parts": [{"desc": true}]})),
    });
    p.entities.push(e);
    (p, ids)
}

#[test]
fn a_table_is_emitted_with_its_native_properties() {
    let (p, _) = project();
    let sql = emit_ddl(&p).unwrap().to_sql();
    assert_eq!(
        sql,
        "EXEC(N'CREATE SCHEMA [sa]]les]');

CREATE TABLE [sa]]les].[t] (
    [id] bigint IDENTITY(100,10) NOT NULL,
    [name] nvarchar(80) COLLATE Latin1_General_100_BIN2 NOT NULL CONSTRAINT [df_t_name] DEFAULT (N'x'),
    [n] int NULL DEFAULT ((7)),
    [at] datetimeoffset(7) NULL,
    [double] AS ([id]*(2)) PERSISTED,
    CONSTRAINT [pk_t] PRIMARY KEY NONCLUSTERED ([id]),
    CONSTRAINT [uq_name] UNIQUE CLUSTERED ([name]),
    CONSTRAINT [chk] CHECK ([id]>(0))
);

CREATE UNIQUE NONCLUSTERED INDEX [ix_name] ON [sa]]les].[t] ([name] DESC) INCLUDE ([n]) WHERE [name]<>N'';

EXEC sp_addextendedproperty @name = N'MS_Description', @value = N'Sales, it''s', @level0type = N'SCHEMA', @level0name = N'sa]les';

EXEC sp_addextendedproperty @name = N'MS_Description', @value = N'A table', @level0type = N'SCHEMA', @level0name = N'sa]les', @level1type = N'TABLE', @level1name = N't';

EXEC sp_addextendedproperty @name = N'MS_Description', @value = N'the key', @level0type = N'SCHEMA', @level0name = N'sa]les', @level1type = N'TABLE', @level1name = N't', @level2type = N'COLUMN', @level2name = N'id';
"
    );
}

#[test]
fn what_sql_server_cannot_express_is_reported() {
    let (mut p, mut ids) = project();
    let ns = p.namespaces[0].id;
    let bad = field(
        &mut ids,
        "tz",
        LogicalType::Time { tz: true },
        true,
        json!({}),
    );
    let native = field(&mut ids, "x", LogicalType::Native, true, json!({}));
    let key = field(
        &mut ids,
        "id",
        LogicalType::Int { bits: IntBits::B32 },
        false,
        json!({}),
    );
    let target = p.entities[0].id;
    let target_field = p.entities[0].fields[0].id;
    let mut e = Entity {
        id: ids.next_id(),
        namespace: ns,
        name: "u".into(),
        kind: EntityKind::Table,
        comment: None,
        primary_key: None,
        fields: vec![key, bad, native],
        unique_keys: vec![],
        foreign_keys: vec![],
        checks: vec![],
        indexes: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    };
    e.foreign_keys.push(ForeignKey {
        id: ids.next_id(),
        name: "fk_u".into(),
        name_generated: false,
        fields: vec![e.fields[0].id],
        target_entity: target,
        target_fields: vec![target_field],
        on_delete: RefAction::Restrict,
        on_update: RefAction::SetDefault,
        meta: Meta::default(),
        extensions: Extensions::default(),
    });
    p.entities.push(e);
    let errors = emit_ddl(&p).unwrap_err();
    let rules: Vec<_> = errors.iter().map(|d| d.rule_id.as_str()).collect();
    assert!(rules.contains(&"DB-DDL-001"), "{errors:?}");
    assert!(rules.contains(&"DB-DDL-002"), "{errors:?}");
    // Without the unsupported columns the foreign key is emitted, RESTRICT as NO ACTION.
    p.entities[1].fields.truncate(1);
    let artifact = emit_ddl(&p).unwrap();
    let fk = artifact
        .statements
        .iter()
        .find(|s| s.sql.contains("FOREIGN KEY"))
        .unwrap();
    assert!(fk.sql.ends_with("ON UPDATE SET DEFAULT"), "{}", fk.sql);
    assert_eq!(artifact.diagnostics.len(), 1);
    assert_eq!(artifact.diagnostics[0].rule_id, "DB-DDL-015");
}

#[test]
fn the_committed_model_of_the_fixture_emits_complete_statements() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mssql_model");
    let mut files = Files::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                files.insert(
                    RelativePath::new(&rel),
                    std::fs::read_to_string(&path).unwrap(),
                );
            }
        }
    }
    let loaded = from_files(&files).unwrap();
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.project.dialect, Dialect::Mssql);
    let artifact = emit_ddl(&loaded.project).unwrap();
    assert!(artifact.diagnostics.is_empty());
    // One statement per object, none of them a batch of several.
    assert!(
        artifact.statements.iter().all(|s| !s.sql.contains(";\n")),
        "{:?}",
        artifact.statements
    );
    assert_eq!(
        artifact
            .statements
            .iter()
            .filter(|s| s.sql.starts_with("CREATE TABLE"))
            .count(),
        11
    );
    // Natively typed columns without an equivalent elsewhere are kept as they are.
    let sql = artifact.to_sql();
    for native in [
        "hierarchyid",
        "sql_variant",
        "geography",
        "rowversion",
        "xml",
    ] {
        assert!(sql.contains(&format!(" {native} ")), "{native}");
    }
}
