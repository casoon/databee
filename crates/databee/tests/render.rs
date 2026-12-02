//! `visualize render` as a black box; no database needed.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
#[path = "../../databee-render/tests/common/xml.rs"]
mod xml;

use std::path::Path;
use std::process::{Command, Output};

use databee_model::*;
use fixture::*;
use serde_json::Value;

fn databee(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .env("DATABEE_NO_OPEN", "1")
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn fixture_project(root: &Path) -> String {
    let dir = root.join("p").to_str().unwrap().to_owned();
    assert!(
        databee(&["--project", &dir, "init", "--name", "orders"])
            .status
            .success()
    );
    let (project, _) = project();
    databee_core::project::save(Path::new(&dir), &project).unwrap();
    dir
}

fn read(dir: &str, file: &str) -> String {
    std::fs::read_to_string(Path::new(dir).join(file)).unwrap()
}

#[test]
fn renders_a_well_formed_svg_to_the_default_path_twice_with_the_same_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let out = databee(&["--project", &dir, "--json", "visualize", "render"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let body: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(body["view"], "erd");
    assert_eq!(body["manifest"]["view"], "erd");
    let svg = read(&dir, "diagrams/erd.svg");
    assert_eq!(body["manifest"]["output_hash"].as_str().unwrap().len(), 64);
    let root = xml::parse(&svg).unwrap();
    let names: Vec<_> = root
        .by_class("entity")
        .iter()
        .filter_map(|n| n.attr("data-name").map(str::to_owned))
        .collect();
    assert_eq!(names, ["customer", "order"]);
    let again = databee(&["--project", &dir, "visualize", "render", "--open"]);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    assert_eq!(read(&dir, "diagrams/erd.svg"), svg);
}

#[test]
fn html_theme_and_output_options_apply() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let target = tmp.path().join("out.html");
    let out = databee(&[
        "--project",
        &dir,
        "visualize",
        "render",
        "--view",
        "overview",
        "--format",
        "html",
        "--theme",
        "dark",
        "--output",
        target.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let page = std::fs::read_to_string(&target).unwrap();
    assert!(page.starts_with("<!doctype html>"));
    assert!(page.contains("<h2 id=\"entities\">"));
    assert!(page.contains("#0d1117"), "dark palette");
    assert!(!Path::new(&dir).join("diagrams").exists());
}

#[test]
fn diff_marks_the_changes_since_the_newest_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    assert!(
        databee(&["--project", &dir, "snapshot", "before"])
            .status
            .success()
    );
    let mut loaded = databee_core::project::open(Path::new(&dir))
        .unwrap()
        .project;
    let mut ids = SeqIdGen::new();
    for _ in 0..500 {
        ids.next_id();
    }
    let order = loaded
        .entities
        .iter_mut()
        .find(|e| e.name == "order")
        .unwrap();
    order
        .fields
        .push(field(&mut ids, "note", LogicalType::Text { max_len: None }));
    loaded
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap()
        .name = "client".into();
    loaded.canonicalize();
    databee_core::project::save(Path::new(&dir), &loaded).unwrap();
    let out = databee(&["--project", &dir, "visualize", "render", "--view", "diff"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let root = xml::parse(&read(&dir, "diagrams/diff.svg")).unwrap();
    let client = root.find_class("entity", "data-name", "client");
    assert_eq!(client.attr("data-change"), Some("renamed"));
    let added: Vec<_> = root
        .by_class("column")
        .into_iter()
        .filter(|c| c.attr("data-change") == Some("added"))
        .collect();
    assert_eq!(added.len(), 1);
    assert!(added[0].texts().contains(&"note"));
}

#[test]
fn focus_needs_an_entity_and_warns_about_an_unknown_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let out = databee(&["--project", &dir, "visualize", "render", "--view", "focus"]);
    assert_eq!(out.status.code(), Some(2));
    let out = databee(&[
        "--project",
        &dir,
        "visualize",
        "render",
        "--view",
        "focus",
        "--entity",
        "order",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let root = xml::parse(&read(&dir, "diagrams/focus.svg")).unwrap();
    assert_eq!(root.by_class("entity").len(), 2);
    let out = databee(&[
        "--project",
        &dir,
        "--json",
        "visualize",
        "render",
        "--view",
        "focus",
        "--entity",
        "nope",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).contains("DB-RND-003"));
}

#[test]
fn diff_without_a_snapshot_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let out = databee(&["--project", &dir, "visualize", "render", "--view", "diff"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("no snapshot"));
}

#[test]
fn token_overrides_from_the_manifest_apply() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let manifest = Path::new(&dir).join("project.toml");
    let mut text = std::fs::read_to_string(&manifest).unwrap();
    text.push_str("\n[render.tokens]\naccent = \"#ff0000\"\n");
    std::fs::write(&manifest, text).unwrap();
    let out = databee(&["--project", &dir, "visualize", "render"]);
    assert_eq!(out.status.code(), Some(0), "{}", text_of(&out));
    assert!(read(&dir, "diagrams/erd.svg").contains("--databee-accent:#ff0000"));
}

fn text_of(out: &Output) -> String {
    text(&out.stderr)
}

#[test]
fn a_200_table_schema_warns_in_erd_and_renders_as_overview() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fixture_project(tmp.path());
    let mut loaded = databee_core::project::open(Path::new(&dir))
        .unwrap()
        .project;
    let mut ids = SeqIdGen::new();
    for _ in 0..1000 {
        ids.next_id();
    }
    let public = loaded.namespaces[0].id;
    let int64 = LogicalType::Int { bits: IntBits::B64 };
    for i in 0..200 {
        let f = field(&mut ids, "id", int64.clone());
        loaded
            .entities
            .push(entity(&mut ids, public, &format!("t{i:03}"), vec![f]));
    }
    loaded.canonicalize();
    databee_core::project::save(Path::new(&dir), &loaded).unwrap();
    let out = databee(&["--project", &dir, "--json", "visualize", "render"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("DB-RND-002"));
    let out = databee(&[
        "--project",
        &dir,
        "--json",
        "visualize",
        "render",
        "--view",
        "overview",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!text(&out.stdout).contains("DB-RND-002"));
    xml::parse(&read(&dir, "diagrams/overview.svg")).unwrap();
}
