//! Reconciliation by catalog reference and the partial-pull limit (see `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::collections::BTreeMap;
use std::path::Path;

use databee_core::{PullReport, PullRequest, init, project, pull};
use databee_model::{Entity, Project};

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

async fn pull_url(dir: &Path, config: &Path, url: &str, schemas: &[String]) -> PullReport {
    pull(PullRequest {
        project_dir: dir,
        config_dir: config,
        connection: None,
        url: Some(url),
        schemas,
    })
    .await
    .unwrap()
}

fn entity<'a>(p: &'a Project, name: &str) -> &'a Entity {
    p.entities.iter().find(|e| e.name == name).unwrap()
}

fn field(e: &Entity, name: &str) -> databee_model::Id {
    e.fields.iter().find(|f| f.name == name).unwrap().id
}

#[tokio::test]
async fn renames_in_the_database_keep_model_ids_via_the_catalog_reference() {
    let Some(db) = pg::TestDb::create("renames_keep_model_ids").await else {
        return;
    };
    db.load_fixture().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url, &[]).await;
    let first = project::open(&dir).unwrap().project;
    assert!(dir.join("schema/public/order.json").exists());

    db.run_script(
        "ALTER TABLE \"order\" RENAME TO purchase;
         ALTER TABLE purchase RENAME COLUMN total TO amount;
         ALTER TABLE customer RENAME COLUMN name TO full_name;
         ALTER TYPE order_status RENAME TO purchase_status;",
    )
    .await;
    let report = pull_url(&dir, &config, &db.url, &[]).await;
    let loaded = project::open(&dir).unwrap();
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let second = loaded.project;

    // Same IDs under the new names.
    let (old_order, purchase) = (entity(&first, "order"), entity(&second, "purchase"));
    assert_eq!(old_order.id, purchase.id);
    assert_eq!(field(old_order, "total"), field(purchase, "amount"));
    let (old_customer, customer) = (entity(&first, "customer"), entity(&second, "customer"));
    assert_eq!(field(old_customer, "name"), field(customer, "full_name"));
    assert_eq!(first.types[0].id, second.types[0].id);
    assert_eq!(second.types[0].name, "purchase_status");
    // Nothing was dropped and recreated.
    assert!(report.removed.is_empty(), "{:?}", report.removed);
    assert!(report.diagnostics.iter().all(|d| d.rule_id != "DB-INT-003"));
    // The foreign key is unchanged and still points at the same customer column.
    let (old_fk, fk) = (&old_order.foreign_keys[0], &purchase.foreign_keys[0]);
    assert_eq!(old_fk.id, fk.id);
    assert_eq!(fk.target_entity, customer.id);
    assert_eq!(fk.target_fields, old_fk.target_fields);
    assert_eq!(fk.fields, old_fk.fields);
    // The entity file moved with its name.
    assert!(!dir.join("schema/public/order.json").exists());
    assert!(dir.join("schema/public/purchase.json").exists());
    // The refs file records the column numbers.
    let refs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("snapshots/default.refs.json")).unwrap())
            .unwrap();
    let amount = &refs[field(purchase, "amount").to_string()];
    assert_eq!(amount["qualified_name"], "public.purchase.amount");
    assert_eq!(amount["attnum"], 4);
}

#[tokio::test]
async fn a_dropped_and_recreated_table_still_matches_by_name() {
    let Some(db) = pg::TestDb::create("recreated_table_matches_by_name").await else {
        return;
    };
    db.run_script("CREATE TABLE t (a int, b int);").await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url, &[]).await;
    let first = project::open(&dir).unwrap().project;
    db.run_script("DROP TABLE t; CREATE TABLE t (a int, b int);")
        .await;
    let report = pull_url(&dir, &config, &db.url, &[]).await;
    let second = project::open(&dir).unwrap().project;
    assert_eq!(entity(&first, "t").id, entity(&second, "t").id);
    assert_eq!(
        field(entity(&first, "t"), "b"),
        field(entity(&second, "t"), "b")
    );
    assert!(report.removed.is_empty());
}

#[tokio::test]
async fn partial_pull_with_a_vanished_foreign_key_target_fails_with_db_int_004() {
    let Some(db) = pg::TestDb::create("partial_pull_vanished_fk_target").await else {
        return;
    };
    db.run_script(
        "CREATE SCHEMA a; CREATE SCHEMA b;
         CREATE TABLE a.parent (id int PRIMARY KEY);
         CREATE TABLE b.child (id int PRIMARY KEY, parent_id int REFERENCES a.parent (id));",
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url, &[]).await;
    let before = snapshot(&dir);

    db.run_script("DROP TABLE a.parent CASCADE;").await;
    let err = pull(PullRequest {
        project_dir: &dir,
        config_dir: &config,
        connection: None,
        url: Some(&db.url),
        schemas: &["a".to_owned()],
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("DB-INT-004"), "{err}");
    assert!(!err.contains("DB-VAL-002"), "{err}");
    assert!(err.contains("b.child.child_parent_id_fkey"), "{err}");
    assert!(err.contains("table a.parent"), "{err}");
    assert!(err.contains("without --schema"), "{err}");
    // Nothing was saved.
    assert_eq!(snapshot(&dir), before);

    // A full pull refreshes everything and succeeds.
    pull_url(&dir, &config, &db.url, &[]).await;
    let p = project::open(&dir).unwrap().project;
    assert!(entity(&p, "child").foreign_keys.is_empty());
}
