//! `schema_transform` and `schema_analyze` of the planner profile.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_mcp::{DatabeeServer, Profile};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use serde_json::{Value, json};

struct Session {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    client: RunningService<RoleClient, ()>,
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

async fn session(fixture: &str, profiles: &[Profile]) -> Session {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("p");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(fixture),
        &root,
    );
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server = DatabeeServer::with_profiles(&root, profiles.iter().copied())
        .with_config_dir(tmp.path().join("config"));
    tokio::spawn(async move {
        let running = server.serve(server_io).await.expect("server starts");
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.expect("client connects");
    Session {
        _tmp: tmp,
        root,
        client,
    }
}

impl Session {
    async fn call(&self, tool: &'static str, args: Value) -> CallToolResult {
        let mut params = CallToolRequestParams::new(tool);
        if let Value::Object(map) = args {
            params.arguments = Some(map);
        }
        self.client.call_tool(params).await.expect("tool call")
    }
}

fn meta(r: &CallToolResult) -> &Value {
    r.structured_content.as_ref().expect("structured content")
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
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

#[tokio::test]
async fn transform_writes_only_below_out_transform() {
    let s = session("shop_mysql_model", &[Profile::Planner]).await;
    let before = tree(&s.root);
    let r = s
        .call("schema_transform", json!({"to": "postgres", "name": "pg"}))
        .await;
    // Open decisions: an error reply, with the model written and the status named.
    assert_eq!(r.is_error, Some(true));
    assert_eq!(meta(&r)["status"], "incomplete");
    assert_eq!(meta(&r)["content_origin"], "data");
    assert!(
        meta(&r)["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["rule_id"] == "DB-TRF-012")
    );
    let after = tree(&s.root);
    for (path, content) in &before {
        assert_eq!(after.get(path), Some(content), "{path} changed");
    }
    let new: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert!(!new.is_empty());
    for path in &new {
        assert!(
            path.starts_with("out/transform/pg/") || path.as_str() == ".gitignore",
            "{path}"
        );
    }
    assert!(
        s.root
            .join("out/transform/pg/transform/report.json")
            .is_file()
    );

    // A mapping from mappings/ completes it; the same name is replaced.
    std::fs::create_dir_all(s.root.join("mappings")).unwrap();
    std::fs::write(
        s.root.join("mappings/full.toml"),
        r#"
[defaults]
tinyint1 = "bool"
enum_strategy = "text_check"
set_strategy = "text"
bigint_unsigned = "numeric20"
zero_date = "error"
case_insensitive_unique = "citext"
prefix_index = "expression"
fulltext = "drop"
spatial = "text"
"#,
    )
    .unwrap();
    let r = s
        .call(
            "schema_transform",
            json!({"to": "postgres", "name": "pg", "mapping": "full.toml"}),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r)["diagnostics"]);
    assert_eq!(meta(&r)["status"], "complete");
}

#[tokio::test]
async fn transform_rejects_paths_and_unknown_dialects() {
    let s = session("shop_mysql_model", &[Profile::Planner]).await;
    let before = tree(&s.root);
    for args in [
        json!({"to": "postgres", "name": "../escape"}),
        json!({"to": "postgres", "name": "a/b"}),
        json!({"to": "postgres", "name": ""}),
        json!({"to": "postgres", "name": "ok", "mapping": "../x.toml"}),
        json!({"to": "postgres", "name": "ok", "mapping": "absent.toml"}),
        json!({"to": "oracle", "name": "ok"}),
        json!({"to": "mysql", "name": "ok"}),
    ] {
        let r = s.call("schema_transform", args.clone()).await;
        assert_eq!(r.is_error, Some(true), "{args}");
    }
    assert!(!s.root.join("escape").exists());
    assert!(!s.root.parent().unwrap().join("escape").exists());
    assert_eq!(tree(&s.root).keys().collect::<Vec<_>>().len(), before.len());
}

#[tokio::test]
async fn analyze_reports_compatibility_and_fit_without_writing() {
    let s = session("shop_mysql_model", &[Profile::Planner]).await;
    let before = tree(&s.root);
    let r = s
        .call(
            "schema_analyze",
            json!({"kind": "compatibility", "to": "postgres"}),
        )
        .await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(meta(&r)["status"], "incomplete");
    assert!(meta(&r)["conversions"].as_array().unwrap().len() > 50);
    let r = s.call("schema_analyze", json!({"kind": "fit"})).await;
    assert_ne!(r.is_error, Some(true));
    assert_eq!(meta(&r)["targets"].as_array().unwrap().len(), 5);
    for args in [
        json!({"kind": "compatibility"}),
        json!({"kind": "other"}),
        json!({"kind": "compatibility", "to": "postgres", "mapping": "../x"}),
    ] {
        let r = s.call("schema_analyze", args).await;
        assert_eq!(r.is_error, Some(true));
    }
    assert_eq!(tree(&s.root), before);
}

#[tokio::test]
async fn documents_are_transformed_in_both_directions_with_explicit_decisions() {
    let s = session("orders_pg_model", &[Profile::Planner]).await;
    let r = s
        .call("schema_transform", json!({"to": "mongodb", "name": "docs"}))
        .await;
    // Every relationship is open and comes with a recommendation.
    assert_eq!(r.is_error, Some(true));
    assert_eq!(meta(&r)["status"], "incomplete");
    let open: Vec<&Value> = meta(&r)["conversions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["class"] == "manual" && c["decision"] == "relationship")
        .collect();
    assert_eq!(open.len(), 6);
    assert!(open.iter().all(|c| c["recommendation"].is_string()));
    std::fs::create_dir_all(s.root.join("mappings")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/mappings/orders_pg_to_mongodb_embed.toml"),
        s.root.join("mappings/embed.toml"),
    )
    .unwrap();
    let r = s
        .call(
            "schema_transform",
            json!({"to": "mongodb", "name": "docs", "mapping": "embed.toml"}),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r)["diagnostics"]);
    assert_eq!(meta(&r)["status"], "complete");
    let rules: Value = serde_json::from_str(
        &std::fs::read_to_string(s.root.join("out/transform/docs/transform/data-rules.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        rules["documents"]["to_documents"].as_array().unwrap().len(),
        3
    );

    // The transformed project is a MongoDB project: fit and the script work on it.
    let docs = session(
        "shop_mongodb_model",
        &[Profile::Planner, Profile::Generator],
    )
    .await;
    let r = docs.call("schema_analyze", json!({"kind": "fit"})).await;
    assert_ne!(r.is_error, Some(true));
    assert_eq!(meta(&r)["recommendation"], "mongodb");
    let r = docs
        .call("generate_ddl", json!({"dialect": "mongodb"}))
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r));
    assert!(
        meta(&r)["sql"]
            .as_str()
            .unwrap()
            .contains("db.createCollection(\"orders\"")
    );
    let r = docs
        .call("generate_ddl", json!({"dialect": "postgres"}))
        .await;
    assert_eq!(r.is_error, Some(true));
    // And back to PostgreSQL with open decisions.
    let r = docs
        .call("schema_transform", json!({"to": "postgres", "name": "pg"}))
        .await;
    assert_eq!(r.is_error, Some(true));
    assert!(
        meta(&r)["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["rule_id"] == "DB-TRF-029")
    );
}

#[tokio::test]
async fn a_sqlserver_model_is_analyzed_and_transformed_into_postgres() {
    let s = session("shop_mssql_model", &[Profile::Planner]).await;
    let before = tree(&s.root);
    let r = s
        .call(
            "schema_analyze",
            json!({"kind": "compatibility", "to": "postgres"}),
        )
        .await;
    assert_eq!(r.is_error, Some(true), "open decisions are errors");
    let conversions = meta(&r)["conversions"].as_array().unwrap().clone();
    assert!(conversions.iter().any(|c| c["code"] == "DB-TRF-021"
        && c["object"] == "shop.usp_recent_orders"
        && c["class"] == "unsupported"));
    assert!(conversions.iter().any(|c| c["code"] == "DB-TRF-039"
        && c["object"] == "shop.category.node"
        && c["class"] == "manual"));
    let r = s.call("schema_analyze", json!({"kind": "fit"})).await;
    assert_ne!(r.is_error, Some(true));
    assert!(
        meta(&r)["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["dialect"] == "mssql")
    );
    for to in ["mssql", "mysql"] {
        let r = s
            .call("schema_analyze", json!({"kind": "compatibility", "to": to}))
            .await;
        assert_eq!(r.is_error, Some(true), "{to}");
        let r = s
            .call("schema_transform", json!({"to": to, "name": "x"}))
            .await;
        assert_eq!(r.is_error, Some(true), "{to}");
    }
    assert_eq!(tree(&s.root), before);

    // With a mapping from the project, the transformation is written below out/transform.
    std::fs::create_dir_all(s.root.join("mappings")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/mappings/shop_mssql_to_postgres.toml"),
        s.root.join("mappings/decided.toml"),
    )
    .unwrap();
    let r = s
        .call(
            "schema_transform",
            json!({"to": "postgres", "name": "pg", "mapping": "decided.toml"}),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r)["diagnostics"]);
    assert_eq!(meta(&r)["status"], "complete");
    assert!(
        s.root
            .join("out/transform/pg/transform/data-rules.json")
            .is_file()
    );
}
