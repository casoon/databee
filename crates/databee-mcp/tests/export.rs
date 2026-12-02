//! The `exporter` profile: validation and confinement (no database needed).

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

async fn session() -> Session {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("p");
    databee_core::init(&root, Some("shop")).unwrap();
    let (project, _) = {
        #[path = "../../databee-model/tests/common/fixture.rs"]
        mod fixture;
        fixture::project()
    };
    databee_core::project::save(&root, &project).unwrap();
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server = DatabeeServer::with_profiles(&root, [Profile::Exporter])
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

    fn put(&self, name: &str, text: &str) {
        std::fs::create_dir_all(self.root.join("exports")).unwrap();
        std::fs::write(self.root.join(format!("exports/{name}.toml")), text).unwrap();
    }
}

fn meta(r: &CallToolResult) -> &Value {
    r.structured_content.as_ref().expect("structured content")
}

fn is_error(r: &CallToolResult) -> bool {
    r.is_error == Some(true)
}

const DOCS: &str = "[[schema]]\nkind = \"dictionary\"\n[[schema]]\nkind = \"ddl\"\n";

#[tokio::test]
async fn save_validates_and_writes_only_below_exports() {
    let s = session().await;
    let r = s
        .call(
            "export_profile_save",
            json!({"name": "docs", "content": DOCS}),
        )
        .await;
    assert!(!is_error(&r), "{:?}", meta(&r));
    assert_eq!(meta(&r)["file"], "exports/docs.toml");
    assert!(s.root.join("exports/docs.toml").exists());

    // Invalid content is refused with file and JSON path, and nothing is written.
    let r = s
        .call(
            "export_profile_save",
            json!({"name": "bad", "content": "[[data]]\nentities = [\"*\"]\nformat = \"parquet\"\n"}),
        )
        .await;
    assert!(is_error(&r));
    assert_eq!(meta(&r)["saved"], false);
    let d = &meta(&r)["diagnostics"][0];
    assert_eq!(d["rule_id"], "DB-EXP-004");
    assert_eq!(d["file"], "exports/bad.toml");
    assert_eq!(d["json_path"], "$.data[0].format");
    assert!(!s.root.join("exports/bad.toml").exists());

    // A sample must say rows or percent.
    let r = s
        .call(
            "export_profile_save",
            json!({"name": "masked", "content": "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\nsample = 10\n"}),
        )
        .await;
    assert!(is_error(&r));
    assert_eq!(meta(&r)["diagnostics"][0]["rule_id"], "DB-EXP-004");
    assert_eq!(meta(&r)["diagnostics"][0]["json_path"], "$.data[0].sample");

    // Names that would leave exports/ are not profile names.
    for name in ["../evil", "a/b", "/abs", ".hidden", "", "x\\y"] {
        let r = s
            .call(
                "export_profile_save",
                json!({"name": name, "content": DOCS}),
            )
            .await;
        assert!(is_error(&r), "{name}");
    }
    // A profile cannot choose an output outside the project.
    let r = s
        .call(
            "export_profile_save",
            json!({"name": "esc", "content": "output = \"../../etc\"\n[[schema]]\nkind = \"ddl\"\n"}),
        )
        .await;
    assert!(is_error(&r));
    assert_eq!(meta(&r)["diagnostics"][0]["json_path"], "$.output");

    let mut found: Vec<_> = std::fs::read_dir(s.root.join("exports"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    assert_eq!(found, ["docs.toml"]);
    assert!(!s.root.parent().unwrap().join("evil.toml").exists());
}

#[tokio::test]
async fn list_and_check_report_profiles() {
    let s = session().await;
    s.put("docs", DOCS);
    s.put("broken", "[[schema]]\nkind = \"nope\"\n");
    let r = s.call("export_list", json!({})).await;
    assert_eq!(meta(&r)["profiles"][0]["name"], "docs");
    assert_eq!(meta(&r)["profiles"][0]["output"], "out/exports/docs");
    assert_eq!(meta(&r)["profiles"][0]["schema_entries"], 2);
    assert_eq!(meta(&r)["diagnostics"][0]["file"], "exports/broken.toml");
    assert_eq!(meta(&r)["content_origin"], "data");

    let r = s.call("export_check", json!({"profile": "docs"})).await;
    assert!(!is_error(&r), "{:?}", meta(&r));
    assert_eq!(meta(&r)["needs_connection"], false);
    let r = s.call("export_check", json!({"profile": "broken"})).await;
    assert!(is_error(&r));
    assert_eq!(meta(&r)["diagnostics"][0]["json_path"], "$.schema[0].kind");
}

fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    walk(root, root, &mut out);
    out.sort();
    out
}

#[tokio::test]
async fn run_writes_only_below_out() {
    let s = session().await;
    s.put("docs", DOCS);
    let r = s.call("export_run", json!({"profile": "docs"})).await;
    assert!(!is_error(&r), "{:?}", meta(&r));
    assert_eq!(meta(&r)["written"], true);
    assert_eq!(meta(&r)["output"], "out/exports/docs");
    let written = tree(&s.root.join("out"));
    assert_eq!(
        written,
        [
            "exports/docs/manifest.json",
            "exports/docs/schema/dictionary.html",
            "exports/docs/schema/dictionary.md",
            "exports/docs/schema/schema.sql"
        ]
    );
    // The reply has sizes and hashes, not content.
    assert!(!meta(&r).to_string().contains("CREATE TABLE"));

    // A profile whose output is not below out/ does not run.
    for output in ["exports/elsewhere", "diagrams", "out"] {
        s.put("escape", &format!("output = \"{output}\"\n{DOCS}"));
        let r = s.call("export_run", json!({"profile": "escape"})).await;
        assert!(is_error(&r), "{output}: {:?}", meta(&r));
        assert!(
            meta(&r)["error"].as_str().unwrap().contains("out"),
            "{:?}",
            meta(&r)
        );
    }
    assert!(!s.root.join("exports/elsewhere").exists());
    assert!(!s.root.join("diagrams").exists());

    // `..` and absolute outputs fail the profile check.
    for output in ["out/../exports/x", "/tmp/x", "../x", ".", ""] {
        s.put("escape", &format!("output = \"{output}\"\n{DOCS}"));
        let r = s.call("export_run", json!({"profile": "escape"})).await;
        assert!(is_error(&r), "{output}");
        assert_eq!(meta(&r)["written"], false);
    }
    // Names of profiles are names, not paths.
    let r = s.call("export_run", json!({"profile": "../docs"})).await;
    assert!(is_error(&r));
}

#[cfg(unix)]
#[tokio::test]
async fn run_does_not_follow_links_out_of_out() {
    let s = session().await;
    s.put("docs", DOCS);
    let outside = s.root.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    // `out/exports` is a link to a directory outside the project.
    std::fs::create_dir_all(s.root.join("out")).unwrap();
    std::os::unix::fs::symlink(&outside, s.root.join("out/exports")).unwrap();
    let r = s.call("export_run", json!({"profile": "docs"})).await;
    assert!(is_error(&r), "{:?}", meta(&r));
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());

    // A link in the place of a file is not written through either.
    std::fs::remove_file(s.root.join("out/exports")).unwrap();
    std::fs::create_dir_all(s.root.join("out/exports/docs")).unwrap();
    let target = s.root.parent().unwrap().join("victim.txt");
    std::fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, s.root.join("out/exports/docs/manifest.json")).unwrap();
    let r = s.call("export_run", json!({"profile": "docs"})).await;
    assert!(is_error(&r), "{:?}", meta(&r));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
}

#[tokio::test]
async fn a_data_export_without_a_connection_fails_before_writing() {
    let s = session().await;
    s.put(
        "data",
        "connection = \"nowhere\"\n[[data]]\nentities = [\"*\"]\nformat = \"csv\"\n[[schema]]\nkind = \"ddl\"\n",
    );
    let r = s.call("export_run", json!({"profile": "data"})).await;
    assert!(is_error(&r));
    assert!(
        meta(&r)["error"]
            .as_str()
            .unwrap()
            .contains("unknown connection")
    );
    assert!(
        !s.root.join("out").exists(),
        "nothing is written without a connection"
    );
}

#[tokio::test]
async fn subsets_and_masks_are_validated_and_reported_without_values() {
    let s = session().await;
    let profile = "[[data]]\nentities = [\"public.customer\"]\nformat = \"csv\"\nwhere = \"id < 100\"\nsample = { percent = 10, seed = 3 }\ninclude_children = true\n[data.mask]\nid = \"hash\"\ncreated_at = { shift_date = 5 }\nname = { constant = \"anonymous\" }\n[[data]]\nentities = [\"public.order\"]\nformat = \"csv\"\n";
    let r = s
        .call(
            "export_profile_save",
            json!({"name": "masked", "content": profile}),
        )
        .await;
    assert!(!is_error(&r), "{:?}", meta(&r));
    assert!(s.root.join("exports/masked.toml").exists());

    // The check lists the roots and the masked columns with their strategies; the order's key
    // follows the masked customer id.
    let r = s.call("export_check", json!({"profile": "masked"})).await;
    assert!(!is_error(&r), "{:?}", meta(&r));
    assert_eq!(meta(&r)["subset"]["roots"][0]["entity"], "public.customer");
    assert_eq!(meta(&r)["subset"]["roots"][0]["sample"]["percent"], 10.0);
    assert_eq!(
        meta(&r)["masked"]["public.customer"]["created_at"]["strategy"],
        "shift_date"
    );
    assert_eq!(
        meta(&r)["masked"]["public.customer"]["name"]["strategy"],
        "constant"
    );
    assert_eq!(
        meta(&r)["masked"]["public.order"]["customer_id"]["follows"],
        "public.customer.id"
    );
    let text = serde_json::to_string(meta(&r)).unwrap();
    assert!(!text.contains("anonymous"), "constants are not echoed");

    // A predicate with a comment, a conflicting rule and a rule that does not fit are refused.
    for (content, rule, path) in [
        (
            "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\nwhere = \"id < 1 -- x\"\n",
            "DB-EXP-011",
            "$.data[0].where",
        ),
        (
            "[[data]]\nentities = [\"public.customer\"]\nformat = \"csv\"\n[data.mask]\nemail = \"null\"\n",
            "DB-EXP-014",
            "$.data[0].mask.email",
        ),
        (
            "[[data]]\nentities = [\"public.*\"]\nformat = \"csv\"\n[data.mask]\ncustomer_id = \"hash\"\n",
            "DB-EXP-013",
            "$.data[0].mask.customer_id",
        ),
    ] {
        let r = s
            .call(
                "export_profile_save",
                json!({"name": "refused", "content": content}),
            )
            .await;
        assert!(is_error(&r), "{content}");
        let d = meta(&r)["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["rule_id"] == rule)
            .unwrap_or_else(|| panic!("{rule}: {:?}", meta(&r)));
        assert_eq!(d["json_path"], path);
    }
    assert!(!s.root.join("exports/refused.toml").exists());
}
