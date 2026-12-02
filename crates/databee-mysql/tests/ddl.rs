//! The MySQL DDL emitter on hand-made models (pure, no server).

use databee_model::*;
use databee_mysql::{Flavor, emit_ddl, extensions};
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

fn entity(ids: &mut SeqIdGen, ns: Id, name: &str, fields: Vec<Field>) -> Entity {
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
        extensions: Extensions::default(),
    }
}

fn project() -> (Project, SeqIdGen) {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("shop");
    p.dialect = Dialect::Mysql;
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "shop".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let mut id = field(
        &mut ids,
        "id",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({"type": "bigint unsigned", "unsigned": true, "auto_increment": true}),
    );
    id.comment = Some("it's the key".into());
    let mut name = field(
        &mut ids,
        "name",
        LogicalType::Text { max_len: Some(80) },
        false,
        json!({"charset": "latin1", "collation": "latin1_bin"}),
    );
    name.default = Some(Expr::new("'x'"));
    let at = field(
        &mut ids,
        "at",
        LogicalType::Timestamp { tz: true },
        true,
        json!({"on_update": "CURRENT_TIMESTAMP"}),
    );
    let double = field(
        &mut ids,
        "double",
        LogicalType::Int { bits: IntBits::B32 },
        true,
        json!({"generated": "`id` * 2", "storage": "stored"}),
    );
    let mut e = entity(&mut ids, ns, "t", vec![id, name, at, double]);
    e.extensions =
        ext(json!({"engine": "InnoDB", "charset": "utf8mb4", "collation": "utf8mb4_general_ci"}));
    e.comment = Some("A table".into());
    let name_id = e.fields[1].id;
    e.indexes.push(Index {
        id: ids.next_id(),
        name: "idx_name".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(name_id)],
        predicate: None,
        extensions: ext(json!({"method": "BTREE", "parts": [{"prefix": 10, "desc": true}]})),
    });
    e.unique_keys.push(Key {
        id: ids.next_id(),
        name: Some("uq_name".into()),
        name_generated: false,
        fields: vec![name_id],
        extensions: Extensions::default(),
    });
    e.checks.push(Check {
        id: ids.next_id(),
        name: "chk".into(),
        name_generated: false,
        expr: Expr::new("`id` > 0"),
        extensions: ext(json!({"enforced": false})),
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
        "CREATE TABLE `t` (
    `id` bigint unsigned NOT NULL AUTO_INCREMENT COMMENT 'it''s the key',
    `name` varchar(80) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'x',
    `at` timestamp NULL ON UPDATE CURRENT_TIMESTAMP,
    `double` int GENERATED ALWAYS AS (`id` * 2) STORED,
    PRIMARY KEY (`id`),
    UNIQUE KEY `uq_name` (`name`),
    CONSTRAINT `chk` CHECK (`id` > 0) NOT ENFORCED
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci COMMENT='A table';

CREATE INDEX `idx_name` USING BTREE ON `t` (`name`(10) DESC);
"
    );
}

#[test]
fn indexes_come_before_foreign_keys_and_two_namespaces_are_qualified() {
    let (mut p, mut ids) = project();
    let ns2 = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns2,
        name: "other".into(),
        comment: None,
        extensions: ext(json!({"charset": "utf8mb4", "collation": "utf8mb4_bin"})),
    });
    let child_id = field(
        &mut ids,
        "id",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({}),
    );
    let parent_ref = field(
        &mut ids,
        "t_id",
        LogicalType::Int { bits: IntBits::B64 },
        false,
        json!({}),
    );
    let mut child = entity(&mut ids, ns2, "child", vec![child_id, parent_ref]);
    child.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "fk_child_t".into(),
        name_generated: false,
        fields: vec![child.fields[1].id],
        target_entity: p.entities[0].id,
        target_fields: vec![p.entities[0].fields[0].id],
        on_delete: RefAction::Cascade,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    child.indexes.push(Index {
        id: ids.next_id(),
        name: "fk_child_t".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(child.fields[1].id)],
        predicate: None,
        extensions: Extensions::default(),
    });
    p.entities.push(child);
    let artifact = emit_ddl(&p).unwrap();
    let sqls: Vec<&str> = artifact.statements.iter().map(|s| s.sql.as_str()).collect();
    assert_eq!(
        sqls[0],
        "CREATE DATABASE IF NOT EXISTS `other` DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_bin"
    );
    assert_eq!(sqls[1], "CREATE DATABASE IF NOT EXISTS `shop`");
    assert!(
        sqls[2].starts_with("CREATE TABLE `other`.`child`"),
        "{}",
        sqls[2]
    );
    let index = sqls
        .iter()
        .position(|s| s.starts_with("CREATE INDEX `fk_child_t`"))
        .unwrap();
    let fk = sqls
        .iter()
        .position(|s| s.starts_with("ALTER TABLE"))
        .unwrap();
    assert!(index < fk);
    assert_eq!(
        sqls[fk],
        "ALTER TABLE `other`.`child` ADD CONSTRAINT `fk_child_t` FOREIGN KEY (`t_id`) REFERENCES `shop`.`t` (`id`) ON DELETE CASCADE"
    );
}

#[test]
fn logical_types_of_another_dialect_get_mysql_types() {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("x");
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let enum_id = ids.next_id();
    p.types.push(TypeDef {
        id: enum_id,
        namespace: ns,
        name: "status".into(),
        kind: TypeKind::Enum {
            values: vec!["a".into(), "it's".into()],
        },
        extensions: Extensions::default(),
    });
    let cols = vec![
        field(&mut ids, "id", LogicalType::Uuid, false, json!({})),
        field(&mut ids, "b", LogicalType::Bool, false, json!({})),
        field(
            &mut ids,
            "s",
            LogicalType::Enum { type_id: enum_id },
            false,
            json!({}),
        ),
        field(&mut ids, "j", LogicalType::Json, true, json!({})),
        field(
            &mut ids,
            "tz",
            LogicalType::Timestamp { tz: false },
            true,
            json!({}),
        ),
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
    ];
    p.entities.push(entity(&mut ids, ns, "t", cols));
    let sql = emit_ddl(&p).unwrap().to_sql();
    for line in [
        "`id` char(36) NOT NULL",
        "`b` tinyint(1) NOT NULL",
        "`s` enum('a','it''s') NOT NULL",
        "`j` json,",
        "`tz` datetime,",
        "`d` decimal(10,2),",
    ] {
        assert!(sql.contains(line), "{line}\n{sql}");
    }
}

#[test]
fn what_mysql_cannot_express_is_an_error() {
    let (mut p, mut ids) = project();
    let f = field(&mut ids, "span", LogicalType::Interval, true, json!({}));
    p.entities[0].fields.push(f);
    let n = field(&mut ids, "raw", LogicalType::Native, true, json!({}));
    p.entities[0].fields.push(n);
    p.entities[0].indexes[0].predicate = Some(Expr::new("id > 0"));
    let errors = emit_ddl(&p).unwrap_err();
    let rules: Vec<&str> = errors.iter().map(|d| d.rule_id.as_str()).collect();
    assert_eq!(
        rules.iter().filter(|r| **r == "DB-DDL-002").count(),
        2,
        "{errors:?}"
    );
    assert_eq!(rules.iter().filter(|r| **r == "DB-DDL-001").count(), 1);
}

#[test]
fn mariadb_has_no_expression_indexes_and_zero_dates_warn() {
    let (mut p, mut ids) = project();
    p.extensions = ext(json!({"flavor": "mariadb"}));
    assert_eq!(Flavor::of(&p), Flavor::Mariadb);
    p.entities[0].indexes.push(Index {
        id: ids.next_id(),
        name: "idx_expr".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Expr(Expr::new("lower(`name`)"))],
        predicate: None,
        extensions: Extensions::default(),
    });
    assert!(emit_ddl(&p).is_err());
    p.extensions = Extensions::default();
    assert!(emit_ddl(&p).is_ok());
    p.entities[0].indexes.pop();
    let mut at = field(
        &mut ids,
        "z",
        LogicalType::Timestamp { tz: false },
        false,
        json!({}),
    );
    at.default = Some(Expr::new("'0000-00-00 00:00:00'"));
    p.entities[0].fields.push(at);
    let artifact = emit_ddl(&p).unwrap();
    assert_eq!(artifact.diagnostics.len(), 1);
    assert_eq!(artifact.diagnostics[0].rule_id, "DB-DDL-005");
}

#[test]
fn the_script_does_not_depend_on_the_order_of_the_model() {
    let (p, _) = project();
    let mut q = p.clone();
    q.entities[0].indexes.reverse();
    q.entities[0].unique_keys.reverse();
    assert_eq!(
        emit_ddl(&p).unwrap().to_sql(),
        emit_ddl(&q).unwrap().to_sql()
    );
}
