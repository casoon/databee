//! `init`, `pull` and `inspect` against a real PostgreSQL (see `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::collections::BTreeMap;
use std::path::Path;

use databee_core::{PullReport, PullRequest, init, inspect, project, pull};
use databee_model::{IndexPart, LogicalType, Project};
use serde_json::json;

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

async fn pull_url(dir: &Path, config: &Path, url: &str) -> PullReport {
    pull(PullRequest {
        project_dir: dir,
        config_dir: config,
        connection: None,
        url: Some(url),
        schemas: &[],
    })
    .await
    .unwrap()
}

fn entity<'a>(p: &'a Project, name: &str) -> &'a databee_model::Entity {
    p.entities.iter().find(|e| e.name == name).unwrap()
}

#[tokio::test]
async fn init_then_pull_fixture() {
    let Some(db) = pg::TestDb::create("init_then_pull_fixture").await else {
        return;
    };
    db.load_fixture().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    let config = tmp.path().join("config");
    init(&dir, None).unwrap();
    let report = pull_url(&dir, &config, &db.url).await;

    // The project, loaded from disk.
    let loaded = project::open(&dir).unwrap();
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let p = &loaded.project;
    assert_eq!(p.name, "shop");
    let customer = entity(p, "customer");
    let order = entity(p, "order");
    assert_eq!(
        customer.fields[0].ty,
        LogicalType::Int {
            bits: databee_model::IntBits::B64
        }
    );
    assert_eq!(
        customer.fields[0].extensions.0["postgres"].data,
        json!({"identity": "always"})
    );
    assert_eq!(
        customer.fields[1].extensions.0["postgres"].data,
        json!({"type": "citext"})
    );
    assert_eq!(customer.fields[3].default.as_ref().unwrap().source, "now()");
    assert!(customer.primary_key.is_some() && customer.unique_keys.len() == 1);
    assert_eq!(order.foreign_keys[0].target_entity, customer.id);
    assert_eq!(p.types[0].name, "order_status");
    let status = order.fields.iter().find(|f| f.name == "status").unwrap();
    assert_eq!(
        status.ty,
        LogicalType::Enum {
            type_id: p.types[0].id
        }
    );
    assert!(order.indexes.iter().any(|i| i.predicate.is_some()));
    assert!(
        customer
            .indexes
            .iter()
            .any(|i| matches!(i.parts[..], [IndexPart::Expr(_)]))
    );

    // Gaps are reported with their qualified names.
    let gaps: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-INT-001")
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        gaps.contains(&"view public.open_orders is not captured"),
        "{gaps:?}"
    );
    assert!(
        gaps.contains(&"function public.order_count(c bigint) is not captured"),
        "{gaps:?}"
    );

    // Catalog refs live in the snapshots folder, keyed by model ID.
    assert_eq!(report.refs_file, "snapshots/default.refs.json");
    let refs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(&report.refs_file)).unwrap()).unwrap();
    let customer_ref = &refs[customer.id.to_string()];
    assert_eq!(customer_ref["qualified_name"], "public.customer");
    assert!(customer_ref["oid"].as_u64().unwrap() > 0);

    // inspect reports what is in the project.
    let inspected = inspect(&dir).unwrap();
    assert_eq!(inspected.summary, report.summary);
    assert_eq!(inspected.summary.entities, 2);
    assert_eq!(inspected.summary.types, 1);
}

#[tokio::test]
async fn second_pull_changes_nothing() {
    let Some(db) = pg::TestDb::create("second_pull_changes_nothing").await else {
        return;
    };
    db.load_fixture().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url).await;
    let before = snapshot(&dir);
    assert!(before.len() > 5);
    let report = pull_url(&dir, &config, &db.url).await;
    assert_eq!(snapshot(&dir), before);
    assert!(report.removed.is_empty());
}

#[tokio::test]
async fn repeated_pull_keeps_ids_by_name_and_reports_removals() {
    let Some(db) = pg::TestDb::create("repeated_pull_keeps_ids").await else {
        return;
    };
    db.load_fixture().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url).await;
    let first = project::open(&dir).unwrap().project;

    db.run_script(
        "ALTER TABLE customer ADD COLUMN nickname text;
         DROP INDEX order_open_idx;
         DROP TABLE \"order\" CASCADE;",
    )
    .await;
    let report = pull_url(&dir, &config, &db.url).await;
    let second = project::open(&dir).unwrap().project;

    let (c1, c2) = (entity(&first, "customer"), entity(&second, "customer"));
    assert_eq!(c1.id, c2.id);
    for (a, b) in c1.fields.iter().zip(&c2.fields) {
        assert_eq!(a.id, b.id, "{}", a.name);
    }
    assert_eq!(c2.fields.len(), c1.fields.len() + 1);
    assert_eq!(first.namespaces[0].id, second.namespaces[0].id);
    assert_eq!(first.types[0].id, second.types[0].id);
    assert!(second.entities.iter().all(|e| e.name != "order"));
    assert_eq!(report.removed["entity"], 1);
    assert_eq!(report.removed["index"], 2);
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-INT-003"));
    assert!(!dir.join("schema/public/order.json").exists());
}

#[tokio::test]
async fn project_files_never_contain_connection_secrets() {
    let Some(db) = pg::TestDb::create("project_files_never_contain_connection_secrets").await
    else {
        return;
    };
    db.load_fixture().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    init(&dir, Some("p")).unwrap();

    // A profile whose URL carries a password and whose password also comes from `env:`.
    let url = db.url.replacen("://", "://:urlsecret@", 1);
    let url = if db.url.contains('@') {
        db.url.replacen('@', ":urlsecret@", 1)
    } else {
        url
    };
    std::fs::write(
        config.join("connections.toml"),
        format!("[connections.local]\ndialect = \"postgres\"\nurl = \"{url}\"\npassword = \"env:HOME\"\n"),
    )
    .unwrap();
    let report = pull(PullRequest {
        project_dir: &dir,
        config_dir: &config,
        connection: Some("local"),
        url: None,
        schemas: &[],
    })
    .await
    .unwrap();
    assert_eq!(report.connection, "local");
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-CFG-001"));
    assert_eq!(report.refs_file, "snapshots/local.refs.json");

    let user = db
        .url
        .split("://")
        .nth(1)
        .unwrap()
        .split('@')
        .next()
        .unwrap()
        .to_owned();
    let user = user.split(':').next().unwrap().to_owned();
    let home = std::env::var("HOME").unwrap();
    let mut needles = vec![
        db.url.clone(),
        "urlsecret".to_owned(),
        home,
        db.name.clone(),
    ];
    if db.url.contains('@') {
        // The bare user name may be `postgres`, which is also the extension key.
        needles.push(format!("{user}@"));
    }
    let rendered_report = serde_json::to_string(&report).unwrap();
    for (path, bytes) in snapshot(&dir) {
        let text = String::from_utf8(bytes).unwrap();
        for needle in &needles {
            assert!(!text.contains(needle.as_str()), "{path} contains {needle}");
        }
    }
    for needle in &needles[..3] {
        assert!(
            !rendered_report.contains(needle.as_str()),
            "report contains {needle}"
        );
    }
}

#[tokio::test]
async fn pull_without_project_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    let err = pull(PullRequest {
        project_dir: tmp.path(),
        config_dir: tmp.path(),
        connection: None,
        url: Some("postgres://localhost/none"),
        schemas: &[],
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("databee init"), "{err}");
}

#[test]
fn init_refuses_an_existing_project() {
    let tmp = tempfile::tempdir().unwrap();
    init(tmp.path(), Some("x")).unwrap();
    let err = init(tmp.path(), Some("y")).unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(inspect(tmp.path()).unwrap().project, "x");
}

async fn pull_only(dir: &Path, config: &Path, url: &str, schemas: &[String]) -> PullReport {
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

#[tokio::test]
async fn partial_pull_leaves_other_namespaces_untouched() {
    let Some(db) = pg::TestDb::create("partial_pull_leaves_other_namespaces_untouched").await
    else {
        return;
    };
    db.load_fixture().await;
    db.run_script("CREATE SCHEMA other; CREATE TABLE other.t (i int);")
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url).await;
    let before = snapshot(&dir);

    db.run_script(
        "ALTER TABLE customer ADD COLUMN nickname text;
         ALTER TABLE other.t ADD COLUMN j int;",
    )
    .await;
    let report = pull_only(&dir, &config, &db.url, &["public".to_owned()]).await;
    let after = snapshot(&dir);
    assert!(report.removed.is_empty(), "{:?}", report.removed);
    assert!(report.diagnostics.iter().all(|d| d.rule_id != "DB-INT-003"));
    // Everything of `other` (schema files and its catalog refs) is untouched.
    assert_eq!(after["schema/other/t.json"], before["schema/other/t.json"]);
    let p = project::open(&dir).unwrap().project;
    assert_eq!(entity(&p, "t").fields.len(), 1);
    assert_eq!(p.namespaces.len(), 2);
    // `public` was refreshed.
    assert!(
        entity(&p, "customer")
            .fields
            .iter()
            .any(|f| f.name == "nickname")
    );
    let refs: serde_json::Value =
        serde_json::from_slice(&after["snapshots/default.refs.json"]).unwrap();
    let t = entity(&p, "t");
    assert_eq!(refs[t.id.to_string()]["qualified_name"], "other.t");
    assert_eq!(report.summary.namespaces, 2);
    // A second identical partial pull changes nothing.
    pull_only(&dir, &config, &db.url, &["public".to_owned()]).await;
    assert_eq!(snapshot(&dir), after);
}

#[tokio::test]
async fn cross_namespace_foreign_keys_resolve_against_the_project() {
    let Some(db) = pg::TestDb::create("cross_namespace_foreign_keys_resolve").await else {
        return;
    };
    db.run_script(
        "CREATE SCHEMA a; CREATE SCHEMA b;
         CREATE TABLE a.parent (id int PRIMARY KEY);
         CREATE TABLE b.child (id int PRIMARY KEY, parent_id int REFERENCES a.parent (id));",
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let dir = tmp.path().join("p");
    init(&dir, Some("p")).unwrap();
    pull_url(&dir, &config, &db.url).await;
    let full = project::open(&dir).unwrap().project;
    let parent = entity(&full, "parent");
    let fk_id = entity(&full, "child").foreign_keys[0].id;

    db.run_script("ALTER TABLE b.child ADD COLUMN note text;")
        .await;
    let report = pull_only(&dir, &config, &db.url, &["b".to_owned()]).await;
    assert!(report.diagnostics.iter().all(|d| d.rule_id != "DB-INT-002"));
    let p = project::open(&dir).unwrap().project;
    let child = entity(&p, "child");
    assert_eq!(child.foreign_keys.len(), 1);
    assert_eq!(child.foreign_keys[0].id, fk_id);
    assert_eq!(child.foreign_keys[0].target_entity, parent.id);
    assert_eq!(child.foreign_keys[0].target_fields, [parent.fields[0].id]);
    assert_eq!(report.refs_file, "snapshots/default.refs.json");
    let refs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(&report.refs_file)).unwrap()).unwrap();
    assert_eq!(
        refs[fk_id.to_string()]["qualified_name"],
        "b.child.child_parent_id_fkey"
    );

    // Target neither in the pull nor in the project: skipped with DB-INT-002.
    let dir2 = tmp.path().join("q");
    init(&dir2, Some("q")).unwrap();
    let report = pull_only(&dir2, &config, &db.url, &["b".to_owned()]).await;
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-INT-002"));
    let q = project::open(&dir2).unwrap().project;
    assert!(entity(&q, "child").foreign_keys.is_empty());
}

#[tokio::test]
async fn serial_columns_are_captured_and_the_generated_ddl_applies_to_an_empty_database() {
    let Some(db) = pg::TestDb::create("pull_serial").await else {
        return;
    };
    db.run_script(
        "CREATE TABLE t (id serial PRIMARY KEY, big bigserial, name text);
         CREATE SEQUENCE lone;",
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("p")).unwrap();
    let report = pull_url(&dir, &config, &db.url).await;

    // Only the sequence without an owner is a gap, and it is shown.
    let gaps: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-INT-001")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(gaps, ["sequence public.lone is not captured"]);

    let first = project::open(&dir).unwrap().project;
    let t = entity(&first, "t");
    assert_eq!(
        t.fields[0].extensions.0["postgres"].data["sequence"]["name"],
        "t_id_seq"
    );

    // The DDL creates the sequences, so it applies to an empty database.
    let ddl = databee_core::generate_ddl(&dir).unwrap();
    assert!(
        ddl.sql
            .contains("CREATE SEQUENCE \"public\".\"t_id_seq\" AS integer;")
    );
    assert!(ddl.sql.contains("OWNED BY \"public\".\"t\".\"big\""));
    let target = pg::TestDb::create("pull_serial_target").await.unwrap();
    target.run_script(&ddl.sql).await;

    // Pulling again changes nothing and keeps the IDs; the copy matches the model.
    let before = snapshot(&dir);
    pull_url(&dir, &config, &db.url).await;
    assert_eq!(snapshot(&dir), before);
    let again = project::open(&dir).unwrap().project;
    assert_eq!(entity(&again, "t").id, t.id);
    assert_eq!(entity(&again, "t").fields[0].id, t.fields[0].id);

    let dir_b = tmp.path().join("b");
    init(&dir_b, Some("p")).unwrap();
    pull_url(&dir_b, &tmp.path().join("config_b"), &target.url).await;
    let copy = project::open(&dir_b).unwrap().project;
    let differences = databee_diff::compare(&first, &copy);
    assert!(differences.is_empty(), "{differences:#?}");
}
