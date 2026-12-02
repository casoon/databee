//! JSON Schema and data dictionary exports.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
#[path = "../../databee-codegen/tests/common/zoo.rs"]
mod zoo;

use databee_model::{Diagnostic, Severity};
use databee_viz::{to_dictionary, to_json_schemas};
use fixture::*;
use serde_json::{Value, json};

#[test]
fn json_schema_of_the_fixture() {
    let (p, _) = project();
    let (files, losses) = to_json_schemas(&p);
    // The only loss: the check constraint of `order`.
    assert_eq!(losses.len(), 1, "{losses:?}");
    assert_eq!(losses[0].json_path.as_deref(), Some("$.checks[0]"));
    let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        names,
        ["public.customer.schema.json", "public.order.schema.json"]
    );
    for f in &files {
        insta::assert_snapshot!(f.name.clone(), f.content);
    }
}

#[test]
fn json_schema_of_the_type_zoo_reports_what_it_cannot_carry() {
    let p = zoo::zoo();
    let (files, losses) = to_json_schemas(&p);
    assert_eq!(files.len(), p.entities.len());
    for l in &losses {
        assert_eq!(l.rule_id, "DB-EXP-003");
        assert_eq!(l.severity, Severity::Warning);
        assert!(l.file.as_deref().unwrap().starts_with("schema/"), "{l:?}");
        assert!(l.json_path.as_deref().unwrap().starts_with("$."), "{l:?}");
    }
    insta::assert_snapshot!(
        "zoo_losses",
        losses
            .iter()
            .map(|d: &Diagnostic| format!(
                "{} {} {}: {}",
                d.rule_id,
                d.file.as_deref().unwrap(),
                d.json_path.as_deref().unwrap(),
                d.message
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
    // Every file is a valid Draft 2020-12 schema.
    for f in &files {
        let schema: Value = serde_json::from_str(&f.content).unwrap();
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        jsonschema::meta::validate(&schema).unwrap_or_else(|e| panic!("{}: {e}", f.name));
    }
}

#[test]
fn rows_of_the_ndjson_export_validate_against_their_schema() {
    let (p, _) = project();
    let (files, _) = to_json_schemas(&p);
    let customer = files.iter().find(|f| f.name.contains("customer")).unwrap();
    let schema: Value = serde_json::from_str(&customer.content).unwrap();
    let v = jsonschema::validator_for(&schema).unwrap();
    let props = schema["properties"].as_object().unwrap();
    let mut row = serde_json::Map::new();
    for (name, s) in props {
        let ty = s["type"].clone();
        let has = |t: &str| ty == json!(t) || ty.as_array().is_some_and(|a| a.contains(&json!(t)));
        row.insert(
            name.clone(),
            if has("integer") {
                json!(1)
            } else if has("string") {
                json!("x")
            } else {
                Value::Null
            },
        );
    }
    assert!(v.is_valid(&Value::Object(row.clone())), "{row:?}");
    row.remove("id");
    assert!(
        !v.is_valid(&Value::Object(row)),
        "required comes from the nullability"
    );
}

#[test]
fn dictionary_of_the_fixture() {
    let (p, _) = project();
    let d = to_dictionary(&p, None);
    insta::assert_snapshot!("dictionary_md", d.markdown);
    assert!(d.html.starts_with("<!doctype html>"));
    assert!(d.html.contains("<h3>public.order</h3>"));
    assert!(!d.html.contains("Findings"));
}

#[test]
fn dictionary_escapes_and_lists_findings_on_request() {
    let mut p = zoo::zoo();
    p.entities[0].comment = Some("a | b <script>alert(1)</script>".to_owned());
    let finding = Diagnostic::new("PG001", Severity::Warning, "table without a primary key");
    let d = to_dictionary(&p, Some(&[finding]));
    assert!(d.markdown.contains("## Findings"));
    assert!(d.markdown.contains("| PG001 | warning |"));
    assert!(!d.html.contains("<script>"), "html must be escaped");
    assert!(d.html.contains("&lt;script&gt;"));
    let clean = to_dictionary(&p, Some(&[]));
    assert!(clean.markdown.contains("validate and lint report nothing"));
    insta::assert_snapshot!(
        "dictionary_zoo_md",
        to_dictionary(&zoo::zoo(), None).markdown
    );
}
