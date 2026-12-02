//! Small order management model shared by model and core tests.
#![allow(dead_code)]

use databee_model::*;

pub fn field(ids: &mut SeqIdGen, name: &str, ty: LogicalType) -> Field {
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

pub fn entity(ids: &mut SeqIdGen, namespace: Id, name: &str, fields: Vec<Field>) -> Entity {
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

pub fn extension(version: u32, data: serde_json::Value) -> Extensions {
    let mut map = std::collections::BTreeMap::new();
    map.insert("postgres".to_owned(), Extension { version, data });
    Extensions(map)
}

pub fn find<'a>(project: &'a Project, name: &str) -> &'a Entity {
    project.entities.iter().find(|e| e.name == name).unwrap()
}

/// Returns the project in canonical order plus the id generator to continue with.
pub fn project() -> (Project, SeqIdGen) {
    let mut ids = SeqIdGen::new();
    let mut project = Project::new("orders");

    let public = ids.next_id();
    project.namespaces.push(Namespace {
        id: public,
        name: "public".into(),
        comment: Some("Default namespace".into()),
        extensions: Extensions::default(),
    });

    let status = ids.next_id();
    project.types.push(TypeDef {
        id: status,
        namespace: public,
        name: "order_status".into(),
        kind: TypeKind::Enum {
            values: ["pending", "paid", "shipped", "cancelled"]
                .map(String::from)
                .to_vec(),
        },
        extensions: Extensions::default(),
    });

    let now = Expr::new("now()");
    let ts = LogicalType::Timestamp { tz: true };
    let int64 = LogicalType::Int { bits: IntBits::B64 };

    // customer
    let mut c_id = field(&mut ids, "id", int64.clone());
    c_id.comment = Some("Surrogate key".into());
    let mut c_email = field(&mut ids, "email", LogicalType::Native);
    c_email.extensions = extension(1, serde_json::json!({ "type": "citext" }));
    let c_name = field(&mut ids, "name", LogicalType::Text { max_len: Some(200) });
    let mut c_created = field(&mut ids, "created_at", ts.clone());
    c_created.default = Some(now.clone());
    let mut customer = entity(
        &mut ids,
        public,
        "customer",
        vec![c_id, c_email, c_name, c_created],
    );
    customer.primary_key = Some(Key {
        id: ids.next_id(),
        name: Some("customer_pkey".into()),
        name_generated: true,
        fields: vec![customer.fields[0].id],
        extensions: Extensions::default(),
    });
    customer.unique_keys.push(Key {
        id: ids.next_id(),
        name: Some("customer_email_key".into()),
        name_generated: false,
        fields: vec![customer.fields[1].id],
        extensions: Extensions::default(),
    });

    // order
    let o_id = field(&mut ids, "id", int64.clone());
    let o_customer = field(&mut ids, "customer_id", int64);
    let o_status = field(&mut ids, "status", LogicalType::Enum { type_id: status });
    let o_total = field(
        &mut ids,
        "total",
        LogicalType::Decimal {
            precision: 12,
            scale: 2,
        },
    );
    let mut o_created = field(&mut ids, "created_at", ts);
    o_created.default = Some(now);
    let mut order = entity(
        &mut ids,
        public,
        "order",
        vec![o_id, o_customer, o_status, o_total, o_created],
    );
    order.primary_key = Some(Key {
        id: ids.next_id(),
        name: Some("order_pkey".into()),
        name_generated: true,
        fields: vec![order.fields[0].id],
        extensions: Extensions::default(),
    });
    order.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "order_customer_id_fkey".into(),
        name_generated: true,
        fields: vec![order.fields[1].id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::Restrict,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    order.checks.push(Check {
        id: ids.next_id(),
        name: "order_total_check".into(),
        name_generated: false,
        expr: Expr::new("total >= 0"),
        extensions: Extensions::default(),
    });
    order.indexes.push(Index {
        id: ids.next_id(),
        name: "order_customer_id_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(order.fields[1].id)],
        predicate: None,
        extensions: Extensions::default(),
    });

    project.entities.push(customer);
    project.entities.push(order);
    (project, ids)
}
