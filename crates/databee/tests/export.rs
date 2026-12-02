//! `databee export` and the MCP tool `export_run`: same operation, same bytes.

#[path = "../../../tests/common/pg.rs"]
mod pg;
#[path = "../../../tests/common/subset_shop.rs"]
mod shop;
#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;
#[path = "../../../tests/common/export_zoo.rs"]
mod zoo;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use databee_mcp::{DatabeeServer, Profile};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};

fn databee(config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env("DATABEE_CONFIG_DIR", config)
        .env_remove("DATABASE_URL")
        .args(args)
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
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

const PROFILE: &str = r#"
connection = "dev"
[[data]]
entities = ["*"]
format = "ndjson"
[[data]]
entities = ["public.*"]
format = "sql-insert"
[[data]]
entities = ["public.a_parent", "public.b_child"]
format = "csv"
[[schema]]
kind = "ddl"
[[schema]]
kind = "json-schema"
[[schema]]
kind = "dictionary"
"#;

#[tokio::test(flavor = "multi_thread")]
async fn cli_and_mcp_write_the_same_files() {
    let Some(db) = pg::TestDb::create("export_cli_vs_mcp").await else {
        return;
    };
    db.run_script(zoo::ZOO_SQL).await;
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("connections.toml"),
        format!(
            "[connections.dev]\ndialect = \"postgres\"\nurl = \"{}\"\n",
            db.url
        ),
    )
    .unwrap();
    let p = project.to_str().unwrap();
    assert!(
        databee(&config, &["--project", p, "init", "--name", "zoo"])
            .status
            .success()
    );
    assert!(
        databee(&config, &["--project", p, "pull", "--connection", "dev"])
            .status
            .success()
    );
    std::fs::create_dir_all(project.join("exports")).unwrap();
    std::fs::write(project.join("exports/full.toml"), PROFILE).unwrap();

    // CLI: the profile names the connection; `--output` picks the directory.
    let cli_dir = tmp.path().join("cli-output");
    let out = databee(
        &config,
        &[
            "--project",
            p,
            "--json",
            "export",
            "full",
            "--output",
            cli_dir.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(cli["ok"], true);
    assert_eq!(cli["written"], true);

    // MCP: the default output below out/, the connection from the same profile.
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server =
        DatabeeServer::with_profiles(&project, [Profile::Exporter]).with_config_dir(&config);
    tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.unwrap();
    let mut params = CallToolRequestParams::new("export_run");
    params.arguments = json!({"profile": "full"}).as_object().cloned();
    let reply = client.call_tool(params).await.unwrap();
    assert_ne!(reply.is_error, Some(true), "{:?}", reply.structured_content);
    let mcp = reply.structured_content.unwrap();
    assert_eq!(mcp["output"], "out/exports/full");

    let (a, b) = (tree(&cli_dir), tree(&project.join("out/exports/full")));
    assert!(a.len() > 15, "{:?}", a.keys());
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for (path, bytes) in &a {
        assert_eq!(bytes, &b[path], "{path} differs between CLI and MCP");
    }
    // The reports agree too: files, rows, hashes, revision.
    assert_eq!(cli["files"], mcp["files"]);
    assert_eq!(cli["revision"], mcp["revision"]);
    assert_eq!(cli["manifest"], mcp["manifest"]);
    assert_eq!(cli["diagnostics"], mcp["diagnostics"]);

    // The listed profile and the check agree with what ran.
    let out = databee(&config, &["--project", p, "--json", "export", "list"]);
    let list: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(list["profiles"][0]["name"], "full");
    let out = databee(
        &config,
        &["--project", p, "--json", "export", "check", "full"],
    );
    let check: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(check["needs_connection"], true);
    assert_eq!(check["tables"].as_array().unwrap().len(), 4);
}

#[test]
fn check_and_list_work_offline_and_errors_exit_with_one() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let p = project.to_str().unwrap();
    let config = tmp.path();
    assert!(databee(config, &["--project", p, "init"]).status.success());
    let gitignore = std::fs::read_to_string(project.join(".gitignore")).unwrap();
    assert!(gitignore.lines().any(|l| l == "out/"), "{gitignore}");

    let out = databee(config, &["--project", p, "export", "list"]);
    assert!(
        stdout(&out).contains("No export profiles"),
        "{}",
        stdout(&out)
    );

    std::fs::create_dir_all(project.join("exports")).unwrap();
    std::fs::write(
        project.join("exports/ok.toml"),
        "[[schema]]\nkind = \"ddl\"\n",
    )
    .unwrap();
    let out = databee(config, &["--project", p, "export", "check", "ok"]);
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(stdout(&out).contains("needs no connection"));

    std::fs::write(
        project.join("exports/bad.toml"),
        "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\nmask = { a = \"b\" }\n",
    )
    .unwrap();
    let out = databee(
        config,
        &["--project", p, "--json", "export", "check", "bad"],
    );
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["diagnostics"][0]["rule_id"], "DB-EXP-004");
    assert_eq!(v["diagnostics"][0]["file"], "exports/bad.toml");
    assert_eq!(v["diagnostics"][0]["json_path"], "$.data[0].mask.a");

    // A schema-only profile runs without any connection.
    let out = databee(config, &["--project", p, "export", "ok"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(project.join("out/exports/ok/manifest.json").exists());
    assert!(project.join("out/exports/ok/schema/schema.sql").exists());

    // A data profile that matches nothing in the empty project is an error; nothing is written.
    std::fs::write(
        project.join("exports/data.toml"),
        "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\n",
    )
    .unwrap();
    let out = databee(config, &["--project", p, "export", "data"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("DB-EXP-005"), "{}", stdout(&out));
    assert!(!project.join("out/exports/data").exists());

    // The JSON Schema of profiles ships with the project.
    assert!(
        PathBuf::from(p)
            .join(".databee/schemas/export.schema.json")
            .exists()
    );
}

const MASKED_SUBSET: &str = r#"
connection = "dev"
[[data]]
entities = ["main.customers"]
format = "ndjson"
where = "country = 'DE'"
sample = { rows = 6 }
include_children = true
[data.mask]
id = "hash"
email = { fake = "email" }
full_name = { fake = "name" }
phone = "keep_format"
note = "null"
[[data]]
entities = ["main.*"]
format = "csv"
[[data]]
entities = ["main.orders", "main.order_items", "main.products"]
format = "ndjson"
[[schema]]
kind = "ddl"
"#;

/// The subset and the masks are one operation behind the CLI and the MCP tool: same files,
/// same reports, and the reply never carries values.
#[tokio::test(flavor = "multi_thread")]
async fn cli_and_mcp_write_the_same_masked_subset() {
    let db = sqlite::TestDb::create("shop");
    db.run_script(shop::SQLITE_DDL).await;
    db.run_script(&shop::data_sql()).await;
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("connections.toml"),
        format!(
            "[connections.dev]\ndialect = \"sqlite\"\nurl = \"{}\"\n",
            db.url
        ),
    )
    .unwrap();
    let p = project.to_str().unwrap();
    assert!(
        databee(&config, &["--project", p, "init", "--name", "shop"])
            .status
            .success()
    );
    assert!(
        databee(&config, &["--project", p, "pull", "--connection", "dev"])
            .status
            .success()
    );
    std::fs::create_dir_all(project.join("exports")).unwrap();
    std::fs::write(project.join("exports/masked.toml"), MASKED_SUBSET).unwrap();

    const KEY: &str = "cli and mcp share this key";
    // SAFETY: this test is the only one of the binary that touches the variable, and it
    // sets it before any thread reads it.
    unsafe { std::env::set_var("DATABEE_MASK_KEY", KEY) };

    let cli_dir = tmp.path().join("cli-output");
    let out = Command::new(env!("CARGO_BIN_EXE_databee"))
        .env("DATABEE_CONFIG_DIR", &config)
        .env("DATABEE_MASK_KEY", KEY)
        .env_remove("DATABASE_URL")
        .args([
            "--project",
            p,
            "--json",
            "export",
            "masked",
            "--output",
            cli_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(cli["written"], true);

    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server =
        DatabeeServer::with_profiles(&project, [Profile::Exporter]).with_config_dir(&config);
    tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.unwrap();
    let mut params = CallToolRequestParams::new("export_run");
    params.arguments = json!({"profile": "masked"}).as_object().cloned();
    let reply = client.call_tool(params).await.unwrap();
    assert_ne!(reply.is_error, Some(true), "{:?}", reply.structured_content);
    let mcp = reply.structured_content.unwrap();

    let (a, b) = (tree(&cli_dir), tree(&project.join("out/exports/masked")));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for (path, bytes) in &a {
        assert_eq!(bytes, &b[path], "{path} differs between CLI and MCP");
    }
    assert_eq!(cli["files"], mcp["files"]);
    assert_eq!(cli["subset"], mcp["subset"]);
    assert_eq!(cli["masked"], mcp["masked"]);
    assert_eq!(cli["subset"]["roots"][0]["sample"]["rows"], 6);
    assert_eq!(
        cli["masked"]["main.orders"]["customer_id"]["follows"],
        "main.customers.id"
    );

    // Neither the report nor the MCP reply holds a value, original or masked.
    let reply_text = serde_json::to_string(&mcp).unwrap() + &stdout(&out);
    let masked_rows = std::fs::read_to_string(cli_dir.join("data/main.customers.ndjson")).unwrap();
    for i in 1..=shop::CUSTOMERS {
        assert!(!reply_text.contains(&shop::email(i)));
        assert!(!reply_text.contains(&shop::full_name(i)));
    }
    let first: Value = serde_json::from_str(masked_rows.lines().next().unwrap()).unwrap();
    assert!(!reply_text.contains(first["email"].as_str().unwrap()));
    assert!(!reply_text.contains(KEY));

    // `--strict` stops before writing when a sensitive column has no rule.
    let entity = project.join("schema/main/orders.json");
    let mut model: Value =
        serde_json::from_str(&std::fs::read_to_string(&entity).unwrap()).unwrap();
    model["fields"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["name"] == "total")
        .unwrap()["sensitive"] = json!(true);
    std::fs::write(&entity, serde_json::to_string_pretty(&model).unwrap()).unwrap();
    let strict_dir = tmp.path().join("strict-output");
    let args = [
        "--project",
        p,
        "export",
        "masked",
        "--output",
        strict_dir.to_str().unwrap(),
    ];
    let lenient = databee(&config, &args);
    assert_eq!(lenient.status.code(), Some(0), "{}", stdout(&lenient));
    assert!(
        stdout(&lenient).contains("DB-EXP-015"),
        "{}",
        stdout(&lenient)
    );
    std::fs::remove_dir_all(&strict_dir).unwrap();
    let mut strict_args = args.to_vec();
    strict_args.push("--strict");
    let strict = databee(&config, &strict_args);
    assert_eq!(strict.status.code(), Some(1), "{}", stdout(&strict));
    assert!(stdout(&strict).contains("DB-EXP-015"));
    assert!(!strict_dir.exists(), "nothing is written");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

const GENERATED: &str = r#"
output = "out/generated"
[[data]]
entities = ["shop.customers"]
format = "ndjson"
generate = { rows = 5, seed = 3 }
[data.columns]
name = { fake = "last_name" }
[[data]]
entities = ["shop.orders"]
format = "ndjson"
generate = { per_parent = "1..3", seed = 3 }
[[data]]
entities = ["shop.products", "shop.tags", "shop.order_items", "shop.product_tags", "shop.customer_profiles"]
format = "ndjson"
generate = { rows = 4, seed = 3 }
[[schema]]
kind = "ddl"
"#;

#[tokio::test(flavor = "multi_thread")]
async fn cli_and_mcp_write_the_same_generated_data_without_a_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let config = tmp.path().join("config");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/orders_pg_model"),
        &project,
    );
    std::fs::create_dir_all(project.join("exports")).unwrap();
    std::fs::write(project.join("exports/gen.toml"), GENERATED).unwrap();
    let p = project.to_str().unwrap();

    // The profile checks offline and needs no connection.
    let check = databee(
        &config,
        &["--project", p, "--json", "export", "check", "gen"],
    );
    assert!(check.status.success(), "{}", stdout(&check));
    let check: Value = serde_json::from_str(&stdout(&check)).unwrap();
    assert_eq!(check["needs_connection"], false);

    let cli_dir = tmp.path().join("cli-output");
    let out = databee(
        &config,
        &[
            "--project",
            p,
            "--json",
            "export",
            "gen",
            "--output",
            cli_dir.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(cli["written"], true);

    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server =
        DatabeeServer::with_profiles(&project, [Profile::Exporter]).with_config_dir(&config);
    tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        running.waiting().await.ok();
    });
    let client = ().serve(client_io).await.unwrap();
    let mut params = CallToolRequestParams::new("export_run");
    params.arguments = json!({"profile": "gen"}).as_object().cloned();
    let reply = client.call_tool(params).await.unwrap();
    assert_ne!(reply.is_error, Some(true), "{:?}", reply.structured_content);
    let mcp = reply.structured_content.unwrap();

    let (a, b) = (tree(&cli_dir), tree(&project.join("out/generated")));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for (path, bytes) in &a {
        assert_eq!(bytes, &b[path], "{path} differs between CLI and MCP");
    }
    assert_eq!(cli["files"], mcp["files"]);
    assert_eq!(cli["generated"], mcp["generated"]);
    assert_eq!(cli["generated"]["entities"]["shop.customers"]["rows"], 5);

    // `generate data` without a profile writes what the equivalent profile writes.
    let free = tmp.path().join("free-output");
    let free_run = databee(
        &config,
        &[
            "--project",
            p,
            "--json",
            "generate",
            "data",
            "--rows",
            "7",
            "--seed",
            "2",
            "--format",
            "ndjson",
            "--output",
            free.to_str().unwrap(),
        ],
    );
    assert!(free_run.status.success(), "{}", stdout(&free_run));
    std::fs::write(
        project.join("exports/generate.toml"),
        "output = \"out/generated\"\n[[data]]\nentities = [\"*\"]\nformat = \"ndjson\"\ngenerate = { rows = 7, seed = 2 }\n",
    )
    .unwrap();
    let mut params = CallToolRequestParams::new("export_run");
    params.arguments = json!({"profile": "generate"}).as_object().cloned();
    let reply = client.call_tool(params).await.unwrap();
    assert_ne!(reply.is_error, Some(true), "{:?}", reply.structured_content);
    let (a, b) = (tree(&free), tree(&project.join("out/generated")));
    for (path, bytes) in &a {
        assert_eq!(
            bytes, &b[path],
            "{path} differs between `generate data` and MCP"
        );
    }

    // A profile that reads from a database still needs a connection; generated ones do not
    // read the connection profiles at all.
    assert!(!stdout(&out).contains("connection"));
}
