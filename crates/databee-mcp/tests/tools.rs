//! The tools through a real MCP client over an in-process transport.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::path::Path;

use databee_mcp::DatabeeServer;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use serde_json::{Value, json};

struct Session {
    dir: tempfile::TempDir,
    client: RunningService<RoleClient, ()>,
}

fn project_dir() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("p");
    databee_core::init(&root, Some("orders")).unwrap();
    let (project, _) = fixture::project();
    databee_core::project::save(&root, &project).unwrap();
    tmp
}

async fn session() -> Session {
    let dir = project_dir();
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server = DatabeeServer::new(dir.path().join("p"));
    tokio::spawn(async move {
        let running = server.serve(server_io).await.expect("server starts");
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.expect("client connects");
    Session { dir, client }
}

impl Session {
    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("p")
    }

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

fn text(r: &CallToolResult) -> String {
    r.content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn lists_the_reader_tools() {
    let s = session().await;
    let tools = s.client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "schema_diff",
            "schema_get",
            "schema_summary",
            "schema_validate",
            "schema_visualize"
        ]
    );
    let readonly = |n: &str| {
        tools
            .iter()
            .find(|t| t.name == n)
            .and_then(|t| t.annotations.as_ref())
            .and_then(|a| a.read_only_hint)
    };
    assert_eq!(readonly("schema_summary"), Some(true));
    assert_eq!(readonly("schema_validate"), Some(true));
    assert_eq!(readonly("schema_diff"), Some(true));
}

#[tokio::test]
async fn summary_and_validate_report_the_model() {
    let s = session().await;
    let r = s.call("schema_summary", json!({})).await;
    assert_ne!(r.is_error, Some(true));
    assert_eq!(meta(&r)["project"], "orders");
    assert_eq!(meta(&r)["summary"]["entities"], 2);
    let r = s.call("schema_validate", json!({})).await;
    assert_eq!(meta(&r)["ok"], true);
    assert!(meta(&r)["lint"].is_array());
}

#[tokio::test]
async fn visualize_returns_the_svg_inline_with_manifest_and_writes_nothing() {
    let s = session().await;
    let r = s.call("schema_visualize", json!({})).await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
    let body = text(&r);
    assert!(body.starts_with("<svg "), "{}", &body[..80.min(body.len())]);
    let m = meta(&r);
    assert_eq!(m["manifest"]["view"], "erd");
    assert_eq!(m["manifest"]["output_hash"].as_str().unwrap().len(), 64);
    assert_eq!(m["stats"]["entities"], 2);
    assert!(!s.root().join("diagrams").exists());
    // the same input gives the same hashes
    let again = s.call("schema_visualize", json!({})).await;
    assert_eq!(meta(&again)["manifest"], m["manifest"]);
    let html = s
        .call(
            "schema_visualize",
            json!({ "format": "html", "view": "overview" }),
        )
        .await;
    assert!(text(&html).starts_with("<!doctype html>"));
}

#[tokio::test]
async fn output_writes_under_diagrams_only() {
    let s = session().await;
    let r = s.call("schema_visualize", json!({ "output": true })).await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
    assert_eq!(meta(&r)["output"], "diagrams/erd.svg");
    let written = std::fs::read_to_string(s.root().join("diagrams/erd.svg")).unwrap();
    assert!(written.starts_with("<svg "));
    assert_eq!(meta(&r)["bytes"], written.len());
    let r = s
        .call(
            "schema_visualize",
            json!({ "output": true, "path": "sub/focus.html", "format": "html", "view": "focus", "entity": "order" }),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
    assert!(s.root().join("diagrams/sub/focus.html").is_file());
}

#[tokio::test]
async fn output_outside_the_project_is_rejected() {
    let s = session().await;
    let outside = s.dir.path().join("evil.svg");
    let attempts = [
        "../evil.svg".to_owned(),
        "../../evil.svg".to_owned(),
        "sub/../../evil.svg".to_owned(),
        outside.to_str().unwrap().to_owned(),
        "/tmp/databee-evil.svg".to_owned(),
        String::new(),
    ];
    for path in attempts {
        let r = s
            .call("schema_visualize", json!({ "output": true, "path": path }))
            .await;
        assert_eq!(r.is_error, Some(true), "`{path}` was accepted");
    }
    assert!(!outside.exists());
    assert!(!Path::new("/tmp/databee-evil.svg").exists());
    assert!(!s.root().join("evil.svg").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_out_of_diagrams_is_rejected() {
    let s = session().await;
    let elsewhere = s.dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, s.root().join("diagrams")).unwrap();
    let r = s.call("schema_visualize", json!({ "output": true })).await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    // a link to a single file is not followed either
    std::fs::remove_file(s.root().join("diagrams")).unwrap();
    std::fs::create_dir(s.root().join("diagrams")).unwrap();
    let target = s.dir.path().join("target.svg");
    std::fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, s.root().join("diagrams/erd.svg")).unwrap();
    let r = s.call("schema_visualize", json!({ "output": true })).await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
}

#[tokio::test]
async fn diff_needs_a_snapshot_and_then_lists_the_changes() {
    let s = session().await;
    let r = s.call("schema_diff", json!({})).await;
    assert_eq!(r.is_error, Some(true));
    databee_core::snapshot(&s.root(), Some("before")).unwrap();
    let mut project = databee_core::project::open(&s.root()).unwrap().project;
    project
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap()
        .name = "client".into();
    project.canonicalize();
    databee_core::project::save(&s.root(), &project).unwrap();
    let r = s.call("schema_diff", json!({ "from": "before" })).await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
    let changes = meta(&r)["changes"].as_array().unwrap();
    assert!(
        changes
            .iter()
            .any(|c| c["op"] == "rename" && c["to"] == "client"),
        "{changes:?}"
    );
    let v = s
        .call(
            "schema_visualize",
            json!({ "view": "diff", "output": true }),
        )
        .await;
    assert_ne!(v.is_error, Some(true), "{}", text(&v));
    let svg = std::fs::read_to_string(s.root().join("diagrams/diff.svg")).unwrap();
    assert!(svg.contains("data-change=\"renamed\""));
}

#[tokio::test]
async fn bad_arguments_are_tool_errors() {
    let s = session().await;
    let r = s
        .call("schema_visualize", json!({ "view": "sideways" }))
        .await;
    assert_eq!(r.is_error, Some(true));
    let r = s.call("schema_visualize", json!({ "theme": "neon" })).await;
    assert_eq!(r.is_error, Some(true));
}
