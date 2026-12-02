//! MongoDB through the core: pull with sampling, reconcile, validate and lint, DDL and
//! transformation refusals, ndjson export (needs `DATABEE_TEST_MONGODB_URL`).

#[path = "../../../tests/common/mongo.rs"]
mod mongo;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_core::{
    ExportRequest, PullRequest, SampleMode, Sampling, connection_test, init, inspect, lint,
    pull_sampled, run_export, validate,
};
use mongodb::bson::{Document, doc};

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
}

fn env(profile: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("shop")).unwrap();
    std::fs::create_dir_all(dir.join("exports")).unwrap();
    std::fs::write(dir.join("exports/all.toml"), profile).unwrap();
    Env {
        _tmp: tmp,
        dir,
        config,
    }
}

const FIRST: Option<Sampling> = Some(Sampling {
    size: 1000,
    mode: SampleMode::First,
});

async fn pull_url(env: &Env, url: &str, sampling: Option<Sampling>) -> databee_core::PullReport {
    pull_sampled(
        PullRequest {
            project_dir: &env.dir,
            config_dir: &env.config,
            connection: None,
            url: Some(url),
            schemas: &[],
        },
        sampling,
    )
    .await
    .unwrap()
}

/// Every file of the project (not `exports/`) by relative path.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel.starts_with("exports") || rel.starts_with("out") || rel.starts_with(".git") {
                continue;
            }
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn project_toml(env: &Env) -> String {
    std::fs::read_to_string(env.dir.join("project.toml")).unwrap()
}

#[tokio::test]
async fn a_mongodb_database_is_pulled_idempotently() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let env = env("");

    // The dialect comes from the URL scheme; the empty project adopts it.
    let report = pull_url(&env, &db.url, FIRST).await;
    assert_eq!(report.summary.entities, 5);
    assert!(project_toml(&env).contains("dialect = \"mongodb\""));
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-INT-001" && d.message.contains("order_summaries"))
    );
    let first = tree(&env.dir);
    assert!(
        first.keys().any(|k| k.ends_with("customers.json")),
        "{:?}",
        first.keys()
    );

    // The same data in the reproducible mode: no change at all, no object removed.
    let again = pull_url(&env, &db.url, FIRST).await;
    assert!(again.removed.is_empty());
    assert_eq!(tree(&env.dir), first, "a second pull changed the project");
    assert_eq!(inspect(&env.dir).unwrap().summary.entities, 5);

    // A random sample of collections that fit in it is the whole collection: the same
    // model, except for the mode that is recorded.
    let random = pull_url(&env, &db.url, None).await;
    assert!(random.removed.is_empty());
    let after_random = tree(&env.dir);
    assert_eq!(
        after_random.keys().collect::<Vec<_>>(),
        first.keys().collect::<Vec<_>>()
    );

    // The pulled model is valid and has no findings from the relational rules.
    let v = validate(&env.dir, false).unwrap();
    assert!(v.diagnostics.is_empty(), "{:?}", v.diagnostics);
    let l = lint(&env.dir, false, None).unwrap();
    assert!(l.diagnostics.is_empty(), "{:?}", l.diagnostics);
}

#[tokio::test]
async fn ids_survive_a_pull_after_the_data_changed() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let env = env("");
    pull_url(&env, &db.url, FIRST).await;
    let before = serde_json::from_slice::<serde_json::Value>(
        &tree(&env.dir)
            .into_iter()
            .find(|(k, _)| k.ends_with("customers.json"))
            .unwrap()
            .1,
    )
    .unwrap();

    // A document with a new field, and one that makes a required field optional.
    db.db()
        .collection::<Document>("customers")
        .insert_one(doc! {
            "name": "New Customer", "status": "active",
            "created_at": mongodb::bson::DateTime::now(), "vip_level": 3,
        })
        .await
        .unwrap();
    let report = pull_url(&env, &db.url, FIRST).await;
    // `email` is gone from one document: the field stays, now optional.
    assert!(report.removed.is_empty(), "{:?}", report.removed);
    let after = serde_json::from_slice::<serde_json::Value>(
        &tree(&env.dir)
            .into_iter()
            .find(|(k, _)| k.ends_with("customers.json"))
            .unwrap()
            .1,
    )
    .unwrap();
    let field = |v: &serde_json::Value, name: &str| {
        v["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == name)
            .cloned()
    };
    assert_eq!(
        field(&before, "email").unwrap()["id"],
        field(&after, "email").unwrap()["id"]
    );
    assert_eq!(after["id"], before["id"]);
    assert!(field(&before, "email").unwrap().get("optional").is_none());
    assert_eq!(field(&after, "email").unwrap()["optional"], true);
    assert!(field(&before, "vip_level").is_none());
    assert!(field(&after, "vip_level").is_some());
}

#[tokio::test]
async fn sampling_options_need_a_document_database() {
    let env = env("");
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("x.db");
    std::fs::write(&file, "").unwrap();
    let err = pull_sampled(
        PullRequest {
            project_dir: &env.dir,
            config_dir: &env.config,
            connection: None,
            url: Some(&format!("sqlite:{}", file.display())),
            schemas: &[],
        },
        FIRST,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("MongoDB only"), "{err}");
    let err = pull_sampled(
        PullRequest {
            project_dir: &env.dir,
            config_dir: &env.config,
            connection: None,
            url: Some("mongodb://127.0.0.1:1/x"),
            schemas: &[],
        },
        Some(Sampling {
            size: 0,
            mode: SampleMode::First,
        }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("at least 1"), "{err}");
}

const NDJSON: &str = r#"
[[data]]
entities = ["*"]
format = "ndjson"
"#;

async fn export(env: &Env, url: &str, output: &Path, profile: &str) -> databee_core::ExportReport {
    std::fs::write(env.dir.join("exports/all.toml"), profile).unwrap();
    run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile: "all",
        connection: None,
        url: Some(url),
        output: Some(output),
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn collections_export_as_ndjson_and_nothing_else() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let env = env("");
    pull_url(&env, &db.url, FIRST).await;
    let out = tempfile::tempdir().unwrap();

    let a = export(&env, &db.url, &out.path().join("a"), NDJSON).await;
    assert!(a.written, "{:?}", a.diagnostics);
    assert!(
        !a.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        a.diagnostics
    );
    let orders = a
        .files
        .iter()
        .find(|f| f.entity.as_deref() == Some(&format!("{}.orders", db.name)))
        .unwrap();
    assert_eq!(orders.format, "ndjson");
    assert_eq!(orders.rows, Some(6));
    let text = std::fs::read_to_string(out.path().join("a").join(&orders.path)).unwrap();
    assert_eq!(text.lines().count(), 6);
    assert!(
        text.lines()
            .next()
            .unwrap()
            .starts_with(r#"{"_id":{"$oid":"d00000000000000000000001"}"#)
    );
    assert!(a.files.iter().all(|f| f.format == "ndjson"));
    // Parents before children: the references are inferred but still order the files.
    let customers = a
        .load_order
        .iter()
        .position(|n| n.ends_with(".customers"))
        .unwrap();
    let orders_at = a
        .load_order
        .iter()
        .position(|n| n.ends_with(".orders"))
        .unwrap();
    assert!(customers < orders_at, "{:?}", a.load_order);

    // Two runs on unchanged data write the same bytes.
    let b = export(&env, &db.url, &out.path().join("b"), NDJSON).await;
    let sums = |r: &databee_core::ExportReport| {
        r.files
            .iter()
            .map(|f| (f.path.clone(), f.sha256.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(sums(&a), sums(&b));
    assert_eq!(
        std::fs::read(out.path().join("a/manifest.json"))
            .unwrap()
            .len(),
        std::fs::read(out.path().join("b/manifest.json"))
            .unwrap()
            .len()
    );

    // Other formats are refused with a diagnostic per collection; nothing is written.
    let refused = export(
        &env,
        &db.url,
        &out.path().join("c"),
        r#"
[[data]]
entities = ["*"]
format = "csv"
"#,
    )
    .await;
    assert!(!refused.written);
    let errors: Vec<_> = refused
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .collect();
    assert_eq!(errors.len(), 5, "{errors:?}");
    assert!(errors.iter().all(|d| d.rule_id == "DB-EXP-010"));
    assert!(errors[0].message.contains("cannot be exported as csv"));
    assert!(!out.path().join("c").exists());
}

#[tokio::test]
async fn a_connection_profile_names_the_dialect() {
    let Some(server) = mongo::server() else {
        return;
    };
    let env = env("");
    std::fs::create_dir_all(&env.config).unwrap();
    std::fs::write(
        env.config.join("connections.toml"),
        format!("[connections.docs]\nurl = \"{server}\"\n"),
    )
    .unwrap();
    let test = connection_test(&env.config, "docs").await.unwrap();
    assert!(
        test.server_version.starts_with(char::is_numeric),
        "{}",
        test.server_version
    );
}
