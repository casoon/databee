//! The migration tools: connections are profile names, the project is the transformed one
//! below `out/transform/`, and `migration_execute` and `migration_resume` run only for an
//! approved, unchanged plan. There is no tool that approves.

use std::path::{Path, PathBuf};

use databee_mcp::{DatabeeServer, Profile};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use serde_json::{Value, json};

struct Session {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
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

const COMPLETE: &str = r#"
[defaults]
tinyint1 = "bool"
enum_strategy = "pg_enum"
set_strategy = "text_array"
bigint_unsigned = "bigint"
zero_date = "null"
case_insensitive_unique = "lower_index"
prefix_index = "full"
fulltext = "tsvector"
spatial = "text"
"#;

/// A project with the transformed `shop` in `out/transform/pg/` and a plan `m1` in it.
async fn session() -> Session {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("p");
    let config = tmp.path().join("config");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mysql_model"),
        &root,
    );
    std::fs::create_dir_all(root.join("mappings")).unwrap();
    std::fs::write(root.join("mappings/mysql-to-postgres.toml"), COMPLETE).unwrap();
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server = DatabeeServer::with_profiles(
        &root,
        [Profile::Reader, Profile::Planner, Profile::Operator],
    )
    .with_config_dir(&config);
    tokio::spawn(async move {
        let running = server.serve(server_io).await.expect("server starts");
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.expect("client connects");
    let s = Session {
        _tmp: tmp,
        root,
        config,
        client,
    };
    let r = s
        .call("schema_transform", json!({"to": "postgres", "name": "pg"}))
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", r.structured_content);

    // The plan needs no database to be built; the tool that plans connects.
    let dir = s.root.join("out/transform/pg");
    let target = databee_core::project::open(&dir).unwrap().project;
    let rules: databee_migrate::StoredRules = serde_json::from_str(
        &std::fs::read_to_string(dir.join("transform/data-rules.json")).unwrap(),
    )
    .unwrap();
    let revision = databee_core::revision(&dir).unwrap().revision;
    let plan = databee_migrate::build(databee_migrate::BuildInput {
        name: "m1",
        target: &target,
        rules: &rules,
        source_dialect: databee_model::Dialect::Mysql,
        source_project: "shop",
        source_revision: "r",
        target_revision: &revision,
        batch_size: 100,
    });
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/m1.json"),
        serde_json::to_string_pretty(&plan).unwrap(),
    )
    .unwrap();
    s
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

fn error_text(r: &CallToolResult) -> String {
    r.structured_content.as_ref().unwrap()["error"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn execute_and_resume_need_an_approval_for_the_current_hash() {
    let s = session().await;
    let dir = s.root.join("out/transform/pg");
    let args = json!({"transform":"pg","name":"m1","from":"src","to":"dst"});
    for tool in ["migration_execute", "migration_resume"] {
        let r = s.call(tool, args.clone()).await;
        assert_eq!(r.is_error, Some(true));
        assert!(
            error_text(&r).contains("not approved"),
            "{tool}: {}",
            error_text(&r)
        );
    }

    // The preview is open to the planner and says so.
    let r = s
        .call("migration_preview", json!({"transform":"pg","name":"m1"}))
        .await;
    assert_ne!(r.is_error, Some(true));
    let shown = r.structured_content.as_ref().unwrap();
    assert_eq!(shown["approved"], false);
    assert_eq!(shown["content_origin"], "data");

    // A human approves; the gate opens (the run then fails at the unknown connection).
    databee_core::migrate_approve(&dir, &s.config, "m1", &mut |_| true).unwrap();
    let r = s
        .call("migration_preview", json!({"transform":"pg","name":"m1"}))
        .await;
    assert_eq!(r.structured_content.as_ref().unwrap()["approved"], true);
    let r = s.call("migration_execute", args.clone()).await;
    assert_eq!(r.is_error, Some(true));
    let text = error_text(&r);
    assert!(
        !text.contains("not approved") && !text.contains("changed after"),
        "{text}"
    );
    assert!(text.contains("unknown connection"), "{text}");

    // The plan file is edited after the approval.
    let file = dir.join("migrations/m1.json");
    let mut plan: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    plan["batch_size"] = json!(1);
    std::fs::write(&file, serde_json::to_string_pretty(&plan).unwrap()).unwrap();
    for tool in ["migration_execute", "migration_resume"] {
        let r = s.call(tool, args.clone()).await;
        assert!(
            error_text(&r).contains("changed after"),
            "{tool}: {}",
            error_text(&r)
        );
    }
}

#[tokio::test]
async fn connections_are_names_and_the_project_is_confined() {
    let s = session().await;
    for (tool, args) in [
        (
            "migration_plan",
            json!({"transform":"pg","from":"mysql://root:secret@h/db","to":"dst"}),
        ),
        (
            "migration_plan",
            json!({"transform":"pg","from":"src","to":"postgres://u@h/db"}),
        ),
        (
            "migration_verify",
            json!({"transform":"pg","name":"m1","from":"src","to":"a/b"}),
        ),
        (
            "migration_execute",
            json!({"transform":"pg","name":"m1","from":"sqlite:/tmp/x.db","to":"dst"}),
        ),
        (
            "migration_preview",
            json!({"transform":"pg","name":"m1","from":"mysql://h/db"}),
        ),
    ] {
        let r = s.call(tool, args).await;
        assert_eq!(r.is_error, Some(true), "{tool}");
        let text = error_text(&r);
        assert!(
            text.contains("name of a connection profile"),
            "{tool}: {text}"
        );
        assert!(!text.contains("secret"), "{text}");
    }
    for bad in ["../pg", "a/b", "", ".hidden", "missing"] {
        let r = s
            .call(
                "migration_plan",
                json!({"transform": bad, "from": "src", "to": "dst"}),
            )
            .await;
        assert_eq!(r.is_error, Some(true), "{bad}");
    }
    // The plan was not touched and nothing was written outside out/.
    assert!(!s.root.join("migrations").exists());
}
