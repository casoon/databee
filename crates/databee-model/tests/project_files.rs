#[path = "common/fixture.rs"]
mod fixture;

use std::collections::BTreeMap;

use databee_model::*;
use fixture::*;

fn files(project: &Project) -> Files {
    to_files(project).unwrap()
}

fn loaded(files: &Files) -> Loaded {
    from_files(files).unwrap()
}

fn changed(base: &Files, new: &Files) -> Vec<String> {
    new.iter()
        .filter(|(p, c)| base.get(*p) != Some(*c))
        .map(|(p, _)| p.to_string())
        .collect()
}

#[test]
fn snapshot_of_file_set() {
    let (project, _) = project();
    let rendered: BTreeMap<String, serde_json::Value> = files(&project)
        .into_iter()
        .filter(|(p, _)| !p.as_str().starts_with(".databee/"))
        .map(|(p, c)| {
            let v = serde_json::from_str(&c).unwrap_or(serde_json::Value::String(c));
            (p.to_string(), databee_model::sort_keys(v))
        })
        .collect();
    insta::assert_json_snapshot!(rendered);
}

#[test]
fn roundtrip_through_file_set_is_equal() {
    let (project, _) = project();
    let back = loaded(&files(&project));
    assert!(back.diagnostics.is_empty());
    assert_eq!(back.project, project);
}

#[test]
fn export_is_byte_identical_for_reversed_insertion_order() {
    let (project, mut ids) = project();
    let mut a = project.clone();
    let order = a.entities.iter_mut().find(|e| e.name == "order").unwrap();
    let customer_pk = order.foreign_keys[0].target_fields[0];
    let customer = project
        .entities
        .iter()
        .find(|e| e.name == "customer")
        .unwrap();
    order.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "order_other_fkey".into(),
        name_generated: false,
        fields: vec![order.fields[1].id],
        target_entity: customer.id,
        target_fields: vec![customer_pk],
        on_delete: RefAction::Cascade,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    order.indexes.push(Index {
        id: ids.next_id(),
        name: "order_status_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(order.fields[2].id)],
        predicate: Some(Expr::new("status <> 'cancelled'")),
        extensions: Extensions::default(),
    });
    let mut b = a.clone();
    let order_b = b.entities.iter_mut().find(|e| e.name == "order").unwrap();
    order_b.foreign_keys.reverse();
    order_b.indexes.reverse();
    b.entities.reverse();
    b.types.reverse();
    assert_ne!(a, b);
    assert_eq!(files(&a), files(&b));
}

#[test]
fn rename_keeps_foreign_key_target_and_moves_file() {
    let (mut project, _) = project();
    let customer_id = find(&project, "customer").id;
    project
        .entities
        .iter_mut()
        .find(|e| e.id == customer_id)
        .unwrap()
        .name = "client".into();
    let files = files(&project);
    assert!(files.contains_key(&RelativePath::new("schema/public/client.json")));
    assert!(!files.contains_key(&RelativePath::new("schema/public/customer.json")));
    let back = loaded(&files).project;
    let order = find(&back, "order");
    assert_eq!(order.foreign_keys[0].target_entity, customer_id);
    assert_eq!(
        back.entities
            .iter()
            .find(|e| e.id == customer_id)
            .unwrap()
            .name,
        "client"
    );
}

#[test]
fn independent_additions_touch_disjoint_files() {
    let (base, ids) = project();
    let base_files = files(&base);
    let public = base.namespaces[0].id;

    let add = |name: &str, mut ids: SeqIdGen| {
        let mut p = base.clone();
        let f = field(&mut ids, "id", LogicalType::Uuid);
        p.entities.push(entity(&mut ids, public, name, vec![f]));
        files(&p)
    };
    let mut other_ids = ids.clone();
    for _ in 0..100 {
        other_ids.next_id();
    }
    let a = changed(&base_files, &add("invoice", ids));
    let b = changed(&base_files, &add("payment", other_ids));
    assert_eq!(a, ["schema/public/invoice.json"]);
    assert_eq!(b, ["schema/public/payment.json"]);
}

#[test]
fn unknown_dialect_extension_survives_byte_identical() {
    let (mut project, _) = project();
    let customer = project
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap();
    customer.extensions.0.insert(
        "futuredb".into(),
        Extension {
            version: 7,
            data: serde_json::json!({ "shards": [1, 2, 3], "mode": { "x": null } }),
        },
    );
    customer.fields[0].extensions.0.insert(
        "futuredb".into(),
        Extension {
            version: 1,
            data: serde_json::json!("opaque"),
        },
    );
    let first = files(&project);
    let second = files(&loaded(&first).project);
    assert_eq!(first, second);
    assert!(first[&RelativePath::new("schema/public/customer.json")].contains("futuredb"));
}

#[test]
fn newer_format_version_is_rejected() {
    let (project, _) = project();
    let mut files = files(&project);
    files.insert(
        RelativePath::new(MANIFEST_PATH),
        "format_version = 2\nname = \"orders\"\n".into(),
    );
    let diags = from_files(&files).unwrap_err();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].rule_id, "DB-FMT-001");
    assert_eq!(upgrade(&files).unwrap_err()[0].rule_id, "DB-FMT-001");
}

#[test]
fn broken_entity_file_is_reported_and_others_load() {
    let (project, _) = project();
    let mut files = files(&project);
    files.insert(
        RelativePath::new("schema/public/order.json"),
        r#"{ "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV", "namespace": 5 }"#.into(),
    );
    let loaded = loaded(&files);
    assert_eq!(loaded.diagnostics.len(), 1);
    let d = &loaded.diagnostics[0];
    assert_eq!(d.file.as_deref(), Some("schema/public/order.json"));
    assert_eq!(d.json_path.as_deref(), Some("$.namespace"));
    assert!(loaded.project.entities.iter().any(|e| e.name == "customer"));
    assert!(!loaded.project.entities.iter().any(|e| e.name == "order"));

    files.insert(
        RelativePath::new("schema/public/order.json"),
        "{ not json".into(),
    );
    let loaded = from_files(&files).unwrap();
    assert_eq!(
        loaded.diagnostics[0].file.as_deref(),
        Some("schema/public/order.json")
    );
    assert!(loaded.project.entities.iter().any(|e| e.name == "customer"));
}

#[test]
fn file_name_collision_is_an_error() {
    let (mut project, mut ids) = project();
    let public = project.namespaces[0].id;
    project
        .entities
        .push(entity(&mut ids, public, "Customer", vec![]));
    let diags = to_files(&project).unwrap_err();
    assert_eq!(diags[0].rule_id, "DB-FMT-002");
    assert_eq!(
        diags[0].file.as_deref(),
        Some("schema/public/customer.json")
    );
}

#[test]
fn file_stem_replaces_unusual_characters() {
    assert_eq!(file_stem("Order Item/ü-1"), "order_item__-1");
}

#[test]
fn project_name_with_quotes_roundtrips() {
    let (mut project, _) = project();
    project.name = "my \"orders\" \\ app".into();
    assert_eq!(loaded(&files(&project)).project, project);
}

#[test]
fn a_postgres_project_has_no_dialect_in_its_manifest() {
    let (project, _) = project();
    assert_eq!(project.dialect, Dialect::Postgres);
    let manifest = files(&project)[&RelativePath::new("project.toml")].clone();
    assert!(!manifest.contains("dialect"), "{manifest}");
    assert!(!manifest.contains("extensions"), "{manifest}");
    // A manifest without the key still loads as PostgreSQL.
    assert_eq!(loaded(&files(&project)).project.dialect, Dialect::Postgres);
}

#[test]
fn dialect_and_project_extensions_roundtrip() {
    let (mut project, _) = project();
    project.dialect = Dialect::Mysql;
    project.extensions = Extensions(BTreeMap::from([(
        "mysql".to_owned(),
        Extension {
            version: 1,
            data: serde_json::json!({"flavor": "mariadb", "sql_mode": "STRICT_TRANS_TABLES", "lower_case_table_names": 0}),
        },
    )]));
    let f = files(&project);
    let manifest = &f[&RelativePath::new("project.toml")];
    assert!(manifest.contains("dialect = \"mysql\""), "{manifest}");
    assert!(manifest.contains("[extensions.mysql]"), "{manifest}");
    let back = loaded(&f).project;
    assert_eq!(back.dialect, Dialect::Mysql);
    assert_eq!(back.extensions, project.extensions);

    // Editing a manifest keeps comments and updates dialect and extensions.
    let existing = format!("# my notes\n{manifest}");
    let mut sqlite = project.clone();
    sqlite.dialect = Dialect::Sqlite;
    sqlite.extensions = Extensions::default();
    let rendered = files(&sqlite)[&RelativePath::new("project.toml")].clone();
    let merged = merge_manifest(&existing, &rendered).unwrap();
    assert!(merged.starts_with("# my notes"), "{merged}");
    assert!(merged.contains("dialect = \"sqlite\""), "{merged}");
    assert!(!merged.contains("extensions"), "{merged}");
}

#[test]
fn dialect_names() {
    assert_eq!(Dialect::parse("mariadb"), Some(Dialect::Mysql));
    assert_eq!(Dialect::parse("oracle"), None);
    assert_eq!(Dialect::from_url("mariadb://u@h/db"), Some(Dialect::Mysql));
    assert_eq!(Dialect::from_url("sqlite:/tmp/x.db"), Some(Dialect::Sqlite));
    assert_eq!(
        Dialect::from_url("postgresql://h/db"),
        Some(Dialect::Postgres)
    );
    assert_eq!(Dialect::from_url("mongodb://h"), Some(Dialect::Mongodb));
    assert_eq!(
        Dialect::from_url("mongodb+srv://h/db"),
        Some(Dialect::Mongodb)
    );
    assert_eq!(Dialect::parse("mongodb"), Some(Dialect::Mongodb));
    assert_eq!(Dialect::from_url("oracle://h"), None);
}
