//! A schema designed offline through the designer profile opens in the CLI, and the CLI
//! commands for changesets.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use databee_mcp::{DatabeeServer, Profile};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use serde_json::{Value, json};

fn databee(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .arg("--project")
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

fn project() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    let out = Command::new(env!("CARGO_BIN_EXE_databee"))
        .args(["--project"])
        .arg(&dir)
        .args(["init", "--name", "shop"])
        .output()
        .unwrap();
    assert!(out.status.success());
    (tmp, dir)
}

fn int64() -> Value {
    json!({"kind": "int", "bits": 64})
}

async fn call(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    tool: &'static str,
    args: Value,
) -> CallToolResult {
    let mut params = CallToolRequestParams::new(tool);
    if let Value::Object(map) = args {
        params.arguments = Some(map);
    }
    let result = client.call_tool(params).await.expect("tool call");
    assert_ne!(
        result.is_error,
        Some(true),
        "{tool}: {:?}",
        result.structured_content
    );
    result
}

async fn revision(client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>) -> String {
    let r = call(client, "schema_get", json!({})).await;
    r.structured_content.unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn an_order_management_schema_designed_over_mcp_opens_in_the_cli() {
    let (_tmp, dir) = project();
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server = DatabeeServer::with_profiles(&dir, [Profile::Designer]);
    tokio::spawn(async move {
        server.serve(server_io).await.unwrap().waiting().await.ok();
    });
    let client = ().serve(client_io).await.unwrap();

    // 1. Namespace, status enum, customer and product.
    let base = revision(&client).await;
    call(
        &client,
        "schema_apply_changeset",
        json!({"base_revision": base, "ops": [
            {"op":"add_namespace","name":"public","ref":"ns"},
            {"op":"add_enum","namespace":"@ns","name":"order_status","ref":"status",
             "values":["pending","paid","shipped","cancelled"]},
            {"op":"add_entity","namespace":"@ns","name":"customer","ref":"customer",
             "primary_key":["id"],"comment":"People who order",
             "fields":[
                {"name":"id","type":int64(),"default":null},
                {"name":"email","type":{"kind":"text"}},
                {"name":"name","type":{"kind":"text"}}]},
            {"op":"add_unique","entity":"@customer","fields":["email"]},
            {"op":"add_entity","namespace":"@ns","name":"product","ref":"product",
             "primary_key":["id"],
             "fields":[
                {"name":"id","type":int64()},
                {"name":"sku","type":{"kind":"text"}},
                {"name":"name","type":{"kind":"text"}},
                {"name":"price","type":{"kind":"decimal","precision":12,"scale":2}}]},
            {"op":"add_unique","entity":"@product","fields":["sku"]},
            {"op":"add_check","entity":"@product","name":"product_price_check","expr":"price >= 0"},
        ]}),
    )
    .await;

    // 2. Address and order, with foreign keys and an index; the enum by qualified name.
    let base = revision(&client).await;
    call(
        &client,
        "schema_apply_changeset",
        json!({"base_revision": base, "ops": [
            {"op":"add_entity","namespace":"public","name":"address","ref":"address",
             "primary_key":["id"],
             "fields":[
                {"name":"id","type":int64()},
                {"name":"customer_id","type":int64()},
                {"name":"street","type":{"kind":"text"}},
                {"name":"city","type":{"kind":"text"}},
                {"name":"postal_code","type":{"kind":"text","max_len":16}},
                {"name":"country","type":{"kind":"text","max_len":2}}]},
            {"op":"add_foreign_key","entity":"@address","fields":["customer_id"],
             "target_entity":"public.customer","on_delete":"cascade"},
            {"op":"add_index","entity":"@address","parts":["customer_id"]},
            {"op":"add_entity","namespace":"public","name":"order","ref":"order",
             "primary_key":["id"],
             "fields":[
                {"name":"id","type":int64()},
                {"name":"customer_id","type":int64()},
                {"name":"shipping_address_id","type":int64()},
                {"name":"status","type":{"kind":"enum","type_id":"public.order_status"},
                 "default":"'pending'"},
                {"name":"placed_at","type":{"kind":"timestamp","tz":true},"default":"now()"}]},
            {"op":"add_foreign_key","entity":"@order","fields":["customer_id"],
             "target_entity":"public.customer"},
            {"op":"add_foreign_key","entity":"@order","fields":["shipping_address_id"],
             "target_entity":"@address"},
            {"op":"add_index","entity":"@order","parts":["customer_id"]},
            {"op":"add_index","entity":"@order","parts":["shipping_address_id"]},
        ]}),
    )
    .await;

    // 3. Order items.
    let base = revision(&client).await;
    call(
        &client,
        "schema_apply_changeset",
        json!({"base_revision": base, "ops": [
            {"op":"add_entity","namespace":"public","name":"order_item","ref":"item",
             "primary_key":["order_id","line_no"],
             "fields":[
                {"name":"order_id","type":int64()},
                {"name":"line_no","type":{"kind":"int","bits":32}},
                {"name":"product_id","type":int64()},
                {"name":"quantity","type":{"kind":"int","bits":32}},
                {"name":"unit_price","type":{"kind":"decimal","precision":12,"scale":2}}]},
            {"op":"add_foreign_key","entity":"@item","fields":["order_id"],
             "target_entity":"public.order","on_delete":"cascade"},
            {"op":"add_foreign_key","entity":"@item","fields":["product_id"],
             "target_entity":"public.product"},
            {"op":"add_index","entity":"@item","parts":["product_id"]},
            {"op":"add_check","entity":"@item","name":"order_item_quantity_check","expr":"quantity > 0"},
        ]}),
    )
    .await;
    client.cancel().await.ok();

    // The CLI reads the saved draft.
    let inspect = json_of(&databee(&dir, &["--json", "inspect"]));
    assert_eq!(inspect["ok"], true, "{inspect}");
    assert_eq!(inspect["summary"]["entities"], 5);
    assert_eq!(inspect["summary"]["types"], 1);
    let validate = databee(&dir, &["--json", "validate"]);
    assert!(validate.status.success(), "{}", json_of(&validate));
    assert_eq!(json_of(&validate)["diagnostics"], json!([]));
    let lint = databee(&dir, &["--json", "lint"]);
    assert!(lint.status.success(), "{}", json_of(&lint));

    let ddl = databee(&dir, &["generate", "ddl"]);
    assert!(
        ddl.status.success(),
        "{}",
        String::from_utf8_lossy(&ddl.stderr)
    );
    let sql = String::from_utf8(ddl.stdout).unwrap();
    for needle in [
        "CREATE TYPE \"public\".\"order_status\" AS ENUM",
        "CREATE TABLE \"public\".\"order\"",
        "CREATE TABLE \"public\".\"order_item\"",
        "FOREIGN KEY",
        "ON DELETE CASCADE",
    ] {
        assert!(sql.contains(needle), "missing `{needle}` in\n{sql}");
    }
}

fn write_changeset(dir: &Path, name: &str, value: Value) -> PathBuf {
    let path = dir.parent().unwrap().join(name);
    std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    path
}

fn revision_of(dir: &Path) -> String {
    let out = databee(dir, &["revision"]);
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn changeset_apply_dry_run_stale_and_undo_on_the_command_line() {
    let (_tmp, dir) = project();
    let base = revision_of(&dir);
    let ops = json!([
        {"op":"add_namespace","name":"public"},
        {"op":"add_entity","namespace":"public","name":"t","primary_key":["id"],
         "fields":[{"name":"id","type":int64()}]},
    ]);
    let file = write_changeset(&dir, "cs.json", json!({"base_revision": base, "ops": ops}));
    let path = file.to_str().unwrap();

    let dry = databee(&dir, &["--json", "changeset", "apply", path, "--dry-run"]);
    assert!(dry.status.success(), "{}", json_of(&dry));
    assert_eq!(json_of(&dry)["applied"], false);
    assert_eq!(revision_of(&dir), base);

    let applied = databee(&dir, &["--json", "changeset", "apply", path]);
    assert!(applied.status.success(), "{}", json_of(&applied));
    let report = json_of(&applied);
    assert_eq!(report["applied"], true);
    assert_eq!(report["revision"], revision_of(&dir).as_str());

    // The same file is stale now: exit 1, nothing written.
    let before = revision_of(&dir);
    let stale = databee(&dir, &["--json", "changeset", "apply", path]);
    assert_eq!(stale.status.code(), Some(1));
    assert_eq!(json_of(&stale)["diagnostics"][0]["rule_id"], "DB-CHG-001");
    assert_eq!(revision_of(&dir), before);

    let undo = databee(&dir, &["--json", "undo"]);
    assert!(undo.status.success(), "{}", json_of(&undo));
    assert_eq!(revision_of(&dir), base);
    let again = databee(&dir, &["--json", "undo"]);
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(json_of(&again)["diagnostics"][0]["rule_id"], "DB-CHG-003");
}

#[test]
fn undo_dry_run_reports_without_writing() {
    let (_tmp, dir) = project();
    let base = revision_of(&dir);

    let empty = databee(&dir, &["--json", "undo", "--dry-run"]);
    assert_eq!(empty.status.code(), Some(1));
    assert_eq!(json_of(&empty)["diagnostics"][0]["rule_id"], "DB-CHG-003");

    let ops = json!([
        {"op":"add_namespace","name":"public"},
        {"op":"add_entity","namespace":"public","name":"t","primary_key":["id"],
         "fields":[{"name":"id","type":int64()}]},
    ]);
    let file = write_changeset(&dir, "cs.json", json!({"base_revision": base, "ops": ops}));
    let applied = databee(&dir, &["changeset", "apply", file.to_str().unwrap()]);
    assert!(applied.status.success());
    let after = revision_of(&dir);

    let dry = databee(&dir, &["--json", "undo", "--dry-run"]);
    assert!(dry.status.success(), "{}", json_of(&dry));
    let report = json_of(&dry);
    assert_eq!(report["available"], true);
    assert_eq!(report["revision"], after.as_str());
    assert_eq!(revision_of(&dir), after);

    let undo = databee(&dir, &["--json", "undo"]);
    assert!(undo.status.success(), "{}", json_of(&undo));
    assert_eq!(revision_of(&dir), base);
}

#[test]
fn changeset_from_stdin_and_a_broken_file() {
    use std::io::Write;
    let (_tmp, dir) = project();
    let base = revision_of(&dir);
    let mut child = Command::new(env!("CARGO_BIN_EXE_databee"))
        .arg("--project")
        .arg(&dir)
        .args(["changeset", "apply", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let body = json!({"base_revision": base, "ops": [{"op":"add_namespace","name":"x"}]});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.to_string().as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());

    let file = dir.parent().unwrap().join("bad.json");
    std::fs::write(&file, r#"{"base_revision":"x","ops":[{"op":"explode"}]}"#).unwrap();
    let out = databee(&dir, &["changeset", "apply", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a valid changeset"));

    std::fs::write(
        &file,
        r#"{"base_revision":"x","ops":[{"op":"rename_entity","name":"a","new_name":"b"}]}"#,
    )
    .unwrap();
    let out = databee(&dir, &["changeset", "apply", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(
            "not a valid changeset: ops[0] (rename_entity): unknown field `name`, expected `entity` or `new_name`"
        ),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let schema = databee(&dir, &["--json", "changeset", "schema"]);
    assert!(schema.status.success());
    assert!(json_of(&schema).to_string().contains("add_foreign_key"));
}
