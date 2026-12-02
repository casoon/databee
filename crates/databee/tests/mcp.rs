//! `databee mcp serve` over stdio, speaking JSON-RPC like a client does.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn serves_the_tools_over_stdio() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    databee_core::init(&dir, Some("orders")).unwrap();
    let (project, _) = fixture::project();
    databee_core::project::save(&dir, &project).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .args(["mcp", "serve", "--transport", "stdio", "--project"])
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut send = |msg: Value| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON-RPC: {e}: {line}"))
    };

    send(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"test","version":"0"}}}),
    );
    let init = recv();
    assert_eq!(init["id"], 1);
    assert!(
        init["result"]["capabilities"]["tools"].is_object(),
        "{init}"
    );
    send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));

    send(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let list = recv();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"schema_visualize") && names.contains(&"schema_summary"));

    send(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
        "name":"schema_visualize","arguments":{"view":"overview"}}}),
    );
    let call = recv();
    let svg = call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(svg.starts_with("<svg "), "{call}");
    assert_eq!(
        call["result"]["structuredContent"]["manifest"]["view"],
        "overview"
    );
    assert!(!Path::new(&dir).join("diagrams").exists());

    drop(send);
    child.kill().ok();
    child.wait().ok();
}

/// Tool names of `databee mcp serve` started with `extra` arguments.
fn served_tools(extra: &[&str]) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    databee_core::init(&dir, Some("orders")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .args(["mcp", "serve", "--project"])
        .arg(&dir)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut exchange = |msg: Value| -> Value {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    exchange(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"test","version":"0"}}}),
    );
    let list = exchange(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    child.kill().ok();
    child.wait().ok();
    let mut names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn profiles_select_the_tools() {
    let reader = served_tools(&[]);
    assert_eq!(reader.len(), 5);
    assert!(!reader.iter().any(|n| n == "schema_apply_changeset"));
    let both = served_tools(&["--profile", "designer", "--profile", "operator"]);
    assert!(both.iter().any(|n| n == "schema_apply_changeset"));
    assert!(both.iter().any(|n| n == "plan_apply"));
    assert!(!both.iter().any(|n| n == "generate_ddl"));
    assert!(!both.iter().any(|n| n.contains("approve")));
}
