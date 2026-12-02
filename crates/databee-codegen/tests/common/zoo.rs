//! A model with every logical type and everything the generators cannot carry.
#![allow(dead_code)]

use databee_model::*;
use serde_json::json;

use crate::fixture::{entity, extension, field};

fn key(ids: &mut SeqIdGen, name: &str, fields: Vec<Id>) -> Key {
    Key {
        id: ids.next_id(),
        name: Some(name.into()),
        name_generated: false,
        fields,
        extensions: Extensions::default(),
    }
}

fn fk(
    ids: &mut SeqIdGen,
    name: &str,
    fields: Vec<Id>,
    target: &Entity,
    target_fields: Vec<Id>,
    on_delete: RefAction,
) -> ForeignKey {
    ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: name.into(),
        name_generated: false,
        fields,
        target_entity: target.id,
        target_fields,
        on_delete,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    }
}

pub fn zoo() -> Project {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("type zoo");
    let public = ids.next_id();
    let sales = ids.next_id();
    for (id, name) in [(public, "public"), (sales, "sales")] {
        p.namespaces.push(Namespace {
            id,
            name: name.into(),
            comment: None,
            extensions: Extensions::default(),
        });
    }

    let mut enum_type = |ids: &mut SeqIdGen, ns: Id, name: &str, values: &[&str]| {
        let id = ids.next_id();
        p.types.push(TypeDef {
            id,
            namespace: ns,
            name: name.into(),
            kind: TypeKind::Enum {
                values: values.iter().map(|v| (*v).to_owned()).collect(),
            },
            extensions: Extensions::default(),
        });
        id
    };
    let status = enum_type(
        &mut ids,
        public,
        "status",
        &["active", "in-progress", "type", "Active"],
    );
    let priority = enum_type(&mut ids, sales, "priority", &["low", "high"]);
    let empty = enum_type(&mut ids, public, "empty_kind", &[]);
    p.types.push(TypeDef {
        id: ids.next_id(),
        namespace: public,
        name: "positive_int".into(),
        kind: TypeKind::Domain {
            base: LogicalType::Int { bits: IntBits::B32 },
            check: Some(Expr::new("VALUE > 0")),
        },
        extensions: Extensions::default(),
    });

    let int = |bits| LogicalType::Int { bits };
    let ty = |ids: &mut SeqIdGen, name: &str, t: LogicalType| field(ids, name, t);
    let native = |ids: &mut SeqIdGen, name: &str, pg: &str| {
        let mut f = field(ids, name, LogicalType::Native);
        f.extensions = extension(1, json!({ "type": pg }));
        f
    };

    // The zoo: one column per logical type.
    let mut id = ty(&mut ids, "id", int(IntBits::B64));
    id.extensions = extension(1, json!({ "identity": "always" }));
    let mut note = ty(&mut ids, "note", LogicalType::Text { max_len: None });
    note.nullable = true;
    note.comment = Some("Free text.\nSecond line.".into());
    let mut fixed = ty(
        &mut ids,
        "fixed_code",
        LogicalType::Text { max_len: Some(3) },
    );
    fixed.extensions = extension(1, json!({ "type": "character(3)" }));
    let mut timetz = ty(&mut ids, "at_time_tz", LogicalType::Time { tz: true });
    timetz.nullable = true;
    let mut ts_tz = ty(&mut ids, "ts_tz", LogicalType::Timestamp { tz: true });
    ts_tz.default = Some(Expr::new("now()"));
    let mut ts_prec = ty(&mut ids, "ts_prec", LogicalType::Timestamp { tz: true });
    ts_prec.extensions = extension(1, json!({ "precision": 3 }));
    let mut doc_text = ty(&mut ids, "doc_text", LogicalType::Json);
    doc_text.extensions = extension(1, json!({ "type": "json" }));
    let mut state = ty(&mut ids, "state", LogicalType::Enum { type_id: status });
    state.default = Some(Expr::new("'active'::status"));
    let mut prio = ty(&mut ids, "prio", LogicalType::Enum { type_id: priority });
    prio.nullable = true;
    let mut total = ty(&mut ids, "total", int(IntBits::B64));
    total.extensions = extension(1, json!({ "generated": "big * 2" }));
    let mut nested = ty(&mut ids, "nested", LogicalType::Object);
    nested
        .children
        .push(ty(&mut ids, "inner", int(IntBits::B32)));
    let mut tags = ty(
        &mut ids,
        "tags",
        LogicalType::Array {
            item: Box::new(LogicalType::Text { max_len: None }),
        },
    );
    tags.default = Some(Expr::new("'{}'::text[]"));
    let states = ty(
        &mut ids,
        "states",
        LogicalType::Array {
            item: Box::new(LogicalType::Enum { type_id: status }),
        },
    );
    let matrix = ty(
        &mut ids,
        "matrix",
        LogicalType::Array {
            item: Box::new(LogicalType::Array {
                item: Box::new(int(IntBits::B32)),
            }),
        },
    );
    let union = ty(
        &mut ids,
        "either",
        LogicalType::Union {
            variants: vec![int(IntBits::B32), LogicalType::Bool],
        },
    );
    let fields = vec![
        id,
        ty(&mut ids, "flag", LogicalType::Bool),
        ty(&mut ids, "small", int(IntBits::B16)),
        ty(&mut ids, "medium", int(IntBits::B32)),
        ty(&mut ids, "big", int(IntBits::B64)),
        ty(
            &mut ids,
            "price",
            LogicalType::Decimal {
                precision: 12,
                scale: 2,
            },
        ),
        ty(
            &mut ids,
            "huge",
            LogicalType::Decimal {
                precision: 40,
                scale: 10,
            },
        ),
        native(&mut ids, "any_num", "numeric"),
        ty(&mut ids, "f32", LogicalType::Float { bits: 32 }),
        ty(&mut ids, "f64", LogicalType::Float { bits: 64 }),
        note,
        ty(&mut ids, "code", LogicalType::Text { max_len: Some(20) }),
        fixed,
        native(&mut ids, "ci", "citext"),
        ty(&mut ids, "raw", LogicalType::Bytes),
        ty(&mut ids, "uid", LogicalType::Uuid),
        ty(&mut ids, "day", LogicalType::Date),
        ty(&mut ids, "at_time", LogicalType::Time { tz: false }),
        timetz,
        ty(&mut ids, "ts", LogicalType::Timestamp { tz: false }),
        ts_tz,
        ts_prec,
        ty(&mut ids, "span", LogicalType::Interval),
        ty(&mut ids, "doc", LogicalType::Json),
        doc_text,
        nested,
        tags,
        ty(
            &mut ids,
            "scores",
            LogicalType::Array {
                item: Box::new(int(IntBits::B32)),
            },
        ),
        states,
        matrix,
        state,
        prio,
        ty(&mut ids, "kind", LogicalType::Enum { type_id: empty }),
        native(&mut ids, "addr", "inet"),
        union,
        total,
        ty(&mut ids, "type", LogicalType::Text { max_len: None }),
        ty(&mut ids, "Type", LogicalType::Text { max_len: None }),
        ty(&mut ids, "class", LogicalType::Text { max_len: None }),
        ty(&mut ids, "metadata", LogicalType::Text { max_len: None }),
        ty(&mut ids, "my col-1", LogicalType::Text { max_len: None }),
        native(&mut ids, "span_ym", "interval year to month"),
    ];
    let mut zoo = entity(&mut ids, public, "type_zoo", fields);
    zoo.comment = Some("Every logical type once.".into());
    zoo.primary_key = Some(key(&mut ids, "type_zoo_pkey", vec![zoo.fields[0].id]));
    let by = |e: &Entity, n: &str| e.fields.iter().find(|f| f.name == n).unwrap().id;
    zoo.checks.push(Check {
        id: ids.next_id(),
        name: "type_zoo_price_check".into(),
        name_generated: false,
        expr: Expr::new("price >= 0"),
        extensions: Extensions::default(),
    });
    let index = |ids: &mut SeqIdGen, name: &str, unique: bool, parts: Vec<IndexPart>| Index {
        id: ids.next_id(),
        name: name.into(),
        name_generated: false,
        unique,
        parts,
        predicate: None,
        extensions: Extensions::default(),
    };
    let mut partial = index(
        &mut ids,
        "type_zoo_flag_idx",
        false,
        vec![IndexPart::Field(by(&zoo, "flag"))],
    );
    partial.predicate = Some(Expr::new("flag"));
    let expression = index(
        &mut ids,
        "type_zoo_lower_code_idx",
        false,
        vec![IndexPart::Expr(Expr::new("lower(code)"))],
    );
    let mut gin = index(
        &mut ids,
        "type_zoo_tags_idx",
        false,
        vec![IndexPart::Field(by(&zoo, "tags"))],
    );
    gin.extensions = extension(1, json!({ "method": "gin" }));
    let mut include = index(
        &mut ids,
        "type_zoo_big_idx",
        false,
        vec![IndexPart::Field(by(&zoo, "big"))],
    );
    include.extensions = extension(1, json!({ "method": "btree", "include": ["f32"] }));
    let plain = index(
        &mut ids,
        "type_zoo_small_medium_idx",
        false,
        vec![
            IndexPart::Field(by(&zoo, "small")),
            IndexPart::Field(by(&zoo, "medium")),
        ],
    );
    let unique = index(
        &mut ids,
        "type_zoo_uid_idx",
        true,
        vec![IndexPart::Field(by(&zoo, "uid"))],
    );
    zoo.indexes = vec![partial, expression, gin, include, plain, unique];
    zoo.unique_keys
        .push(key(&mut ids, "type_zoo_code_key", vec![by(&zoo, "code")]));

    // Self references, two keys to the same table.
    let node_id = ty(&mut ids, "id", int(IntBits::B64));
    let mut parent_id = ty(&mut ids, "parent_id", int(IntBits::B64));
    parent_id.nullable = true;
    let mut other_id = ty(&mut ids, "other_id", int(IntBits::B64));
    other_id.nullable = true;
    let mut node = entity(&mut ids, public, "node", vec![node_id, parent_id, other_id]);
    node.primary_key = Some(key(&mut ids, "node_pkey", vec![node.fields[0].id]));
    let node_ref = node.clone();
    node.foreign_keys.push(fk(
        &mut ids,
        "node_parent_fk",
        vec![node.fields[1].id],
        &node_ref,
        vec![node_ref.fields[0].id],
        RefAction::SetNull,
    ));
    node.foreign_keys.push(fk(
        &mut ids,
        "node_other_fk",
        vec![node.fields[2].id],
        &node_ref,
        vec![node_ref.fields[0].id],
        RefAction::NoAction,
    ));

    // Composite key, a foreign key to a unique key, deferrable, update and SET DEFAULT.
    let header_id = ty(&mut ids, "id", int(IntBits::B64));
    let ha = ty(&mut ids, "a", int(IntBits::B32));
    let hb = ty(&mut ids, "b", int(IntBits::B32));
    let mut header = entity(&mut ids, public, "header", vec![header_id, ha, hb]);
    header.primary_key = Some(key(&mut ids, "header_pk", vec![header.fields[0].id]));
    header.unique_keys.push(key(
        &mut ids,
        "header_a_b_key",
        vec![header.fields[1].id, header.fields[2].id],
    ));
    let da = ty(&mut ids, "a", int(IntBits::B32));
    let db = ty(&mut ids, "b", int(IntBits::B32));
    let dn = ty(&mut ids, "line_no", int(IntBits::B32));
    let mut detail = entity(&mut ids, public, "detail", vec![da, db, dn]);
    detail.primary_key = Some(key(
        &mut ids,
        "detail_pkey",
        vec![
            detail.fields[0].id,
            detail.fields[1].id,
            detail.fields[2].id,
        ],
    ));
    let mut dfk = fk(
        &mut ids,
        "detail_header_fk",
        vec![detail.fields[0].id, detail.fields[1].id],
        &header,
        vec![header.fields[1].id, header.fields[2].id],
        RefAction::SetDefault,
    );
    dfk.on_update = RefAction::Cascade;
    dfk.extensions = extension(1, json!({ "deferrable": true, "initially_deferred": true }));
    detail.foreign_keys.push(dfk);

    // Names that need care: a reserved word as table name, the same name in two namespaces,
    // a table without primary key, a collection.
    let c = ty(&mut ids, "select", LogicalType::Text { max_len: None });
    let class = entity(&mut ids, public, "class", vec![c]);
    let l1 = ty(&mut ids, "prio", LogicalType::Enum { type_id: priority });
    let l2 = ty(&mut ids, "msg", LogicalType::Text { max_len: None });
    let log = entity(&mut ids, sales, "type_zoo", vec![l1, l2]);
    let mut events = entity(&mut ids, public, "events", vec![]);
    events.kind = EntityKind::Collection;

    p.entities = vec![zoo, node, header, detail, class, log, events];
    p.canonicalize();
    p
}
