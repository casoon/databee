//! Profiles, changesets over MCP, and the approval gate of `plan_apply`.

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
    config: PathBuf,
    client: RunningService<RoleClient, ()>,
}

async fn session(profiles: &[Profile]) -> Session {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("p");
    let config = tmp.path().join("config");
    databee_core::init(&root, Some("shop")).unwrap();
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server =
        DatabeeServer::with_profiles(&root, profiles.iter().copied()).with_config_dir(&config);
    tokio::spawn(async move {
        let running = server.serve(server_io).await.expect("server starts");
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.expect("client connects");
    Session {
        _tmp: tmp,
        root,
        config,
        client,
    }
}

impl Session {
    async fn try_call(
        &self,
        tool: &'static str,
        args: Value,
    ) -> Result<CallToolResult, rmcp::ServiceError> {
        let mut params = CallToolRequestParams::new(tool);
        if let Value::Object(map) = args {
            params.arguments = Some(map);
        }
        self.client.call_tool(params).await
    }

    async fn call(&self, tool: &'static str, args: Value) -> CallToolResult {
        self.try_call(tool, args).await.expect("tool call")
    }

    async fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .client
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();
        names
    }

    async fn revision(&self) -> String {
        let r = self.call("schema_get", json!({})).await;
        meta(&r)["revision"].as_str().unwrap().to_owned()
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
            } else if !path.ends_with(".databee/lock") {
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

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

const READER: &[&str] = &[
    "schema_diff",
    "schema_get",
    "schema_summary",
    "schema_validate",
    "schema_visualize",
];

fn with(extra: &[&str]) -> Vec<String> {
    let mut all = strings(READER);
    all.extend(strings(extra));
    all.sort();
    all
}

#[tokio::test]
async fn every_profile_has_exactly_its_tools_and_none_can_approve() {
    let cases: [(&[Profile], Vec<String>); 7] = [
        (&[], with(&[])),
        (&[Profile::Reader], with(&[])),
        (
            &[Profile::Designer],
            with(&[
                "schema_add_entity",
                "schema_add_field",
                "schema_add_foreign_key",
                "schema_apply_changeset",
                "schema_undo",
            ]),
        ),
        (
            &[Profile::Generator],
            with(&["generate_code", "generate_dbml", "generate_ddl"]),
        ),
        (
            &[Profile::Planner],
            with(&[
                "migration_plan",
                "migration_preview",
                "migration_verify",
                "plan_generate_alter",
                "plan_show",
                "schema_analyze",
                "schema_snapshot",
                "schema_transform",
            ]),
        ),
        (
            &[Profile::Operator],
            with(&["migration_execute", "migration_resume", "plan_apply"]),
        ),
        (
            &[Profile::Exporter],
            with(&[
                "export_check",
                "export_list",
                "export_profile_save",
                "export_run",
            ]),
        ),
    ];
    for (profiles, expected) in cases {
        let s = session(profiles).await;
        assert_eq!(s.names().await, expected, "{profiles:?}");
    }
    let all = session(&[
        Profile::Reader,
        Profile::Designer,
        Profile::Generator,
        Profile::Planner,
        Profile::Operator,
        Profile::Exporter,
    ])
    .await;
    let names = all.names().await;
    assert_eq!(names.len(), 5 + 5 + 3 + 8 + 3 + 4);
    for name in &names {
        for word in ["approve", "approval", "confirm", "grant"] {
            assert!(!name.contains(word), "{name}");
        }
    }
}

#[tokio::test]
async fn a_reader_cannot_modify_the_model() {
    let s = session(&[Profile::Reader]).await;
    let before = tree(&s.root);
    for tool in [
        "schema_apply_changeset",
        "schema_undo",
        "schema_add_entity",
        "schema_snapshot",
        "plan_apply",
        "plan_approve",
    ] {
        let r = s.try_call(tool, json!({})).await;
        assert!(r.is_err(), "{tool} must not exist for a reader");
    }
    assert_eq!(tree(&s.root), before);
}

fn customer_ops() -> Value {
    json!([
        {"op":"add_namespace","name":"public","ref":"ns"},
        {"op":"add_entity","namespace":"@ns","name":"customer","ref":"customer",
         "fields":[{"name":"id","type":{"kind":"int","bits":64}},
                   {"name":"email","type":{"kind":"text"}}],
         "primary_key":["id"]},
    ])
}

#[tokio::test]
async fn designer_applies_with_dry_run_stale_check_and_undo() {
    let s = session(&[Profile::Designer]).await;
    let start = tree(&s.root);
    let base = s.revision().await;

    let dry = s
        .call(
            "schema_apply_changeset",
            json!({"base_revision": base, "ops": customer_ops(), "dry_run": true}),
        )
        .await;
    assert_ne!(dry.is_error, Some(true), "{:?}", meta(&dry));
    assert_eq!(meta(&dry)["applied"], false);
    assert_eq!(meta(&dry)["content_origin"], "data");
    assert_eq!(tree(&s.root), start);

    let applied = s
        .call(
            "schema_apply_changeset",
            json!({"base_revision": base, "ops": customer_ops()}),
        )
        .await;
    assert_ne!(applied.is_error, Some(true), "{:?}", meta(&applied));
    assert_eq!(meta(&applied)["applied"], true);
    let labels = meta(&applied)["labels"].as_object().unwrap();
    assert_eq!(labels.len(), 2);
    let after = s.revision().await;
    assert_eq!(meta(&applied)["revision"], after.as_str());

    let get = s.call("schema_get", json!({})).await;
    assert_eq!(
        meta(&get)["entities"][0]["qualified_name"],
        "public.customer"
    );
    assert_eq!(meta(&get)["entities"][0]["id"], labels["customer"]);
    assert_eq!(meta(&get)["content_origin"], "data");

    // The old revision is stale now.
    let mid = tree(&s.root);
    let stale = s
        .call(
            "schema_apply_changeset",
            json!({"base_revision": base, "ops": [{"op":"drop_entity","entity":"public.customer"}]}),
        )
        .await;
    assert_eq!(stale.is_error, Some(true));
    assert_eq!(meta(&stale)["diagnostics"][0]["rule_id"], "DB-CHG-001");
    assert_eq!(tree(&s.root), mid);

    let dry_undo = s.call("schema_undo", json!({"dry_run": true})).await;
    assert_ne!(dry_undo.is_error, Some(true), "{:?}", meta(&dry_undo));
    assert_eq!(meta(&dry_undo)["available"], true);
    assert_eq!(tree(&s.root), mid);

    let undone = s.call("schema_undo", json!({})).await;
    assert_eq!(meta(&undone)["undone"], true);
    assert_eq!(tree(&s.root), start);
    assert_eq!(s.revision().await, base);
    let dry_again = s.call("schema_undo", json!({"dry_run": true})).await;
    assert_eq!(dry_again.is_error, Some(true));
    assert_eq!(meta(&dry_again)["diagnostics"][0]["rule_id"], "DB-CHG-003");
    let again = s.call("schema_undo", json!({})).await;
    assert_eq!(again.is_error, Some(true));
    assert_eq!(meta(&again)["diagnostics"][0]["rule_id"], "DB-CHG-003");
}

#[tokio::test]
async fn an_invalid_changeset_is_rejected_whole() {
    let s = session(&[Profile::Designer]).await;
    let base = s.revision().await;
    let before = tree(&s.root);
    let r = s
        .call(
            "schema_apply_changeset",
            json!({"base_revision": base, "ops": [
                {"op":"add_namespace","name":"public"},
                {"op":"drop_entity","entity":"public.ghost"},
                {"op":"add_field","entity":"@nothing","field":{"name":"x","type":{"kind":"bool"}}},
            ]}),
        )
        .await;
    assert_eq!(r.is_error, Some(true));
    let diagnostics = meta(&r)["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 2);
    assert!(diagnostics.iter().all(|d| d["rule_id"] == "DB-CHG-002"));
    assert_eq!(tree(&s.root), before);
}

#[tokio::test]
async fn convenience_tools_build_changesets() {
    let s = session(&[Profile::Designer]).await;
    let base = s.revision().await;
    let r = s
        .call(
            "schema_apply_changeset",
            json!({"base_revision": base, "ops": customer_ops()}),
        )
        .await;
    assert_ne!(r.is_error, Some(true));
    let r = s
        .call(
            "schema_add_entity",
            json!({"namespace":"public","name":"address","primary_key":["id"],
                   "fields":[{"name":"id","type":{"kind":"int","bits":64}},
                             {"name":"customer_id","type":{"kind":"int","bits":64}}]}),
        )
        .await;
    assert_eq!(meta(&r)["applied"], true, "{:?}", meta(&r));
    let r = s
        .call(
            "schema_add_foreign_key",
            json!({"entity":"public.address","fields":["customer_id"],
                   "target_entity":"public.customer","on_delete":"cascade"}),
        )
        .await;
    assert_eq!(meta(&r)["applied"], true, "{:?}", meta(&r));
    let r = s
        .call(
            "schema_add_field",
            json!({"entity":"public.address","field":{"name":"street","type":{"kind":"text"},"nullable":true}}),
        )
        .await;
    assert_eq!(meta(&r)["applied"], true, "{:?}", meta(&r));
    let get = s.call("schema_get", json!({})).await;
    let address = &meta(&get)["entities"][0];
    assert_eq!(
        address["foreign_keys"][0]["target_entity"],
        "public.customer"
    );
    assert_eq!(address["foreign_keys"][0]["on_delete"], "cascade");
    assert_eq!(address["fields"].as_array().unwrap().len(), 3);
}

/// A project with snapshot `v1` and an ALTER plan `p1` (a new column), via core operations.
fn project_with_plan(root: &Path) {
    use databee_core::{AlterRequest, Changeset, apply_changeset_system, generate_alter, revision};
    let apply = |ops: Value| {
        let base = revision(root).unwrap().revision;
        let cs: Changeset =
            serde_json::from_value(json!({"base_revision": base, "ops": ops})).unwrap();
        assert!(apply_changeset_system(root, &cs).unwrap().applied);
    };
    apply(customer_ops());
    databee_core::snapshot(root, Some("v1")).unwrap();
    apply(json!([{"op":"add_field","entity":"public.customer",
                  "field":{"name":"note","type":{"kind":"text"},"nullable":true}}]));
    generate_alter(AlterRequest {
        project_dir: root,
        from: None,
        to: None,
        renames: &[],
        name: Some("p1"),
    })
    .unwrap();
}

fn error_text(r: &CallToolResult) -> String {
    meta(r)["error"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn plan_apply_needs_an_approval_for_the_current_plan_hash() {
    let s = session(&[Profile::Operator, Profile::Planner]).await;
    project_with_plan(&s.root);
    let args = json!({"name":"p1","connection":"nowhere"});

    // Not approved.
    let r = s.call("plan_apply", args.clone()).await;
    assert_eq!(r.is_error, Some(true));
    assert!(
        error_text(&r).contains("not approved"),
        "{}",
        error_text(&r)
    );

    // A human approves; the gate opens (the run then fails only at the connection).
    databee_core::approve_plan(&s.root, &s.config, "p1", &mut |_| true).unwrap();
    let shown = s.call("plan_show", json!({"name":"p1"})).await;
    assert_eq!(meta(&shown)["approved"], true);
    let r = s.call("plan_apply", args.clone()).await;
    assert_eq!(r.is_error, Some(true));
    assert!(
        !error_text(&r).contains("not approved"),
        "{}",
        error_text(&r)
    );
    assert!(
        !error_text(&r).contains("changed after"),
        "{}",
        error_text(&r)
    );

    // The plan file is edited after the approval.
    let file = s.root.join("plans/p1.json");
    let mut plan: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    plan["to"] = json!("tampered");
    std::fs::write(&file, serde_json::to_string_pretty(&plan).unwrap()).unwrap();
    let r = s.call("plan_apply", args.clone()).await;
    assert_eq!(r.is_error, Some(true));
    assert!(
        error_text(&r).contains("changed after"),
        "{}",
        error_text(&r)
    );
}

#[tokio::test]
async fn a_plan_regenerated_after_the_approval_has_no_approval() {
    let s = session(&[Profile::Operator, Profile::Planner, Profile::Designer]).await;
    project_with_plan(&s.root);
    databee_core::approve_plan(&s.root, &s.config, "p1", &mut |_| true).unwrap();
    // The model changes and the plan is generated again under the same name.
    let base = s.revision().await;
    let r = s
        .call(
            "schema_apply_changeset",
            json!({"base_revision": base, "ops": [
                {"op":"add_field","entity":"public.customer","field":{"name":"phone","type":{"kind":"text"},"nullable":true}}]}),
        )
        .await;
    assert_ne!(r.is_error, Some(true));
    let r = s.call("plan_generate_alter", json!({"name":"p1"})).await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r));
    let r = s
        .call("plan_apply", json!({"name":"p1","connection":"nowhere"}))
        .await;
    assert_eq!(r.is_error, Some(true));
    assert!(
        error_text(&r).contains("not approved"),
        "{}",
        error_text(&r)
    );
}

#[tokio::test]
async fn generate_code_returns_files_inline_in_every_language() {
    let s = session(&[Profile::Designer, Profile::Generator]).await;
    let base = s.revision().await;
    s.call(
        "schema_apply_changeset",
        json!({"base_revision": base, "ops": customer_ops()}),
    )
    .await;
    let before = tree(&s.root);
    for (language, file, needle) in [
        ("rust", "public.rs", "pub struct Customer"),
        (
            "typescript",
            "schema.ts",
            "export const customer = pgTable(",
        ),
        ("python", "models.py", "class Customer(Base):"),
        ("csharp", "Customer.cs", "public class Customer"),
    ] {
        let r = s
            .call("generate_code", json!({ "language": language }))
            .await;
        assert_ne!(r.is_error, Some(true), "{language}: {:?}", meta(&r));
        let m = meta(&r);
        assert_eq!(m["content_origin"], "data");
        assert_eq!(m["language"], language);
        let f = m["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == file)
            .unwrap_or_else(|| panic!("{language}: no {file} in {m}"));
        assert!(
            f["content"].as_str().unwrap().contains(needle),
            "{language}"
        );
    }
    assert_eq!(tree(&s.root), before, "inline generation writes nothing");

    let r = s.call("generate_code", json!({ "language": "go" })).await;
    assert_eq!(r.is_error, Some(true));
}

#[tokio::test]
async fn generate_code_writes_under_generated_only() {
    let s = session(&[Profile::Designer, Profile::Generator]).await;
    let base = s.revision().await;
    s.call(
        "schema_apply_changeset",
        json!({"base_revision": base, "ops": customer_ops()}),
    )
    .await;
    let r = s
        .call(
            "generate_code",
            json!({ "language": "python", "output": true }),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r));
    assert_eq!(meta(&r)["output"], "generated/python");
    assert_eq!(meta(&r)["files"][0]["path"], "models.py");
    assert!(meta(&r)["files"][0].get("content").is_none());
    let written = std::fs::read_to_string(s.root.join("generated/python/models.py")).unwrap();
    assert!(written.contains("class Customer(Base):"));

    let r = s
        .call(
            "generate_code",
            json!({ "language": "rust", "output": true, "path": "api/models" }),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{:?}", meta(&r));
    assert!(s.root.join("generated/api/models/public.rs").is_file());

    let outside = s.root.parent().unwrap().join("evil");
    for path in [
        "../evil",
        "../../evil",
        "sub/../../../evil",
        "/tmp/databee-evil",
        ".",
    ] {
        let r = s
            .call(
                "generate_code",
                json!({ "language": "rust", "output": true, "path": path }),
            )
            .await;
        assert_eq!(r.is_error, Some(true), "`{path}` was accepted");
    }
    assert!(!outside.exists());
    assert!(!s.root.join("evil").exists());
    assert!(!Path::new("/tmp/databee-evil").exists());
}

#[tokio::test]
async fn generator_returns_ddl_as_data() {
    let s = session(&[Profile::Designer, Profile::Generator]).await;
    let base = s.revision().await;
    s.call(
        "schema_apply_changeset",
        json!({"base_revision": base, "ops": customer_ops()}),
    )
    .await;
    let r = s.call("generate_ddl", json!({})).await;
    assert_ne!(r.is_error, Some(true));
    assert!(meta(&r)["sql"].as_str().unwrap().contains("CREATE TABLE"));
    assert_eq!(meta(&r)["content_origin"], "data");
    assert_eq!(meta(&r)["dialect"], "postgres");
    let r = s.call("generate_ddl", json!({"dialect": "mysql"})).await;
    assert_eq!(meta(&r)["dialect"], "mysql");
    assert!(meta(&r)["sql"].as_str().unwrap().contains("CREATE TABLE `"));
    let r = s.call("generate_ddl", json!({"dialect": "oracle"})).await;
    assert_eq!(r.is_error, Some(true));
    let r = s.call("generate_dbml", json!({})).await;
    assert!(meta(&r)["dbml"].as_str().unwrap().contains("customer"));
}
