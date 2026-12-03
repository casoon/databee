#[path = "common/fixture.rs"]
mod fixture;

use databee_model::*;
use fixture::*;
use serde_json::json;

const ORDER: &str = "schema/public/order.json";

fn patch(ops: Vec<PatchOp>) -> Fix {
    Fix::Patch {
        file: ORDER.into(),
        ops,
    }
}

fn replace(path: &str, value: serde_json::Value) -> PatchOp {
    PatchOp::Replace {
        path: path.into(),
        value,
    }
}

fn base() -> Files {
    to_files(&project().0).unwrap()
}

fn order_of(files: &Files) -> Entity {
    let text = &files[&RelativePath::new(ORDER)];
    parse_entity(ORDER, text).unwrap()
}

#[test]
fn replace_add_and_remove_are_applied_and_rendered_canonically() {
    let files = base();
    let fix = patch(vec![
        replace("/fields/2/nullable", json!(true)),
        PatchOp::Add {
            path: "/comment".into(),
            value: json!("Orders"),
        },
        PatchOp::Remove {
            path: "/checks".into(),
        },
    ]);
    let out = apply_fixes(&files, &[&fix]);
    assert_eq!(out.applied, [0]);
    assert!(out.rejected.is_empty());
    let order = order_of(&out.files);
    assert!(order.fields[2].nullable);
    assert_eq!(order.comment.as_deref(), Some("Orders"));
    assert!(order.checks.is_empty());
    // canonical form: `$schema` first, other files untouched
    let text = &out.files[&RelativePath::new(ORDER)];
    assert_eq!(
        text.lines().nth(1).unwrap().trim(),
        "\"$schema\": \"https://casoon.github.io/databee/schemas/0.1/entity.schema.json\","
    );
    assert_eq!(
        out.files[&RelativePath::new("schema/public/customer.json")],
        files[&RelativePath::new("schema/public/customer.json")]
    );
}

#[test]
fn array_insert_and_append() {
    let files = base();
    let index = |name: &str, id: &str| json!({ "id": id, "name": name, "parts": [{ "field": "00000000000000000000000005" }] });
    let fix = patch(vec![
        PatchOp::Add {
            path: "/indexes/-".into(),
            value: index("a_idx", "00000000000000000000000901"),
        },
        PatchOp::Add {
            path: "/indexes/0".into(),
            value: index("b_idx", "00000000000000000000000902"),
        },
    ]);
    let out = apply_fixes(&files, &[&fix]);
    assert_eq!(out.applied, [0], "{:?}", out.rejected);
    let names: Vec<_> = order_of(&out.files)
        .indexes
        .iter()
        .map(|i| i.name.clone())
        .collect();
    // canonical order is by name
    assert_eq!(names, ["a_idx", "b_idx", "order_customer_id_idx"]);
}

#[test]
fn failing_operation_rejects_the_whole_fix_and_changes_nothing() {
    let files = base();
    let fix = patch(vec![
        replace("/fields/0/nullable", json!(true)),
        replace("/fields/99/nullable", json!(true)),
    ]);
    let out = apply_fixes(&files, &[&fix]);
    assert!(out.applied.is_empty());
    assert_eq!(out.rejected.len(), 1);
    assert!(
        out.rejected[0].1.contains("does not exist"),
        "{:?}",
        out.rejected
    );
    assert_eq!(out.files, files);
}

#[test]
fn result_that_no_longer_parses_is_rejected() {
    let files = base();
    let fix = patch(vec![replace("/name", json!(42))]);
    let out = apply_fixes(&files, &[&fix]);
    assert_eq!(out.rejected.len(), 1);
    assert_eq!(out.files, files);
}

#[test]
fn contradicting_fixes_are_both_rejected() {
    let files = base();
    let a = patch(vec![replace("/fields/0/nullable", json!(true))]);
    let b = patch(vec![replace("/fields/0/nullable", json!(false))]);
    let d = patch(vec![replace("/fields/2/nullable", json!(true))]);
    let out = apply_fixes(&files, &[&a, &b, &d]);
    assert_eq!(out.applied, [2]);
    let rejected: Vec<_> = out.rejected.iter().map(|r| r.0).collect();
    assert_eq!(rejected, [0, 1]);
    assert!(out.rejected[0].1.contains("conflicts"));
    // a parent path conflicts with its children
    let parent = patch(vec![replace("/fields/0", json!({}))]);
    let out = apply_fixes(&files, &[&a, &parent]);
    assert_eq!(out.rejected.len(), 2);
}

#[test]
fn identical_fixes_are_applied_once() {
    let files = base();
    let a = patch(vec![replace("/fields/0/nullable", json!(true))]);
    let out = apply_fixes(&files, &[&a, &a.clone()]);
    assert_eq!(out.applied, [0, 1]);
    assert!(out.rejected.is_empty());
}

#[test]
fn appends_to_the_same_array_do_not_conflict() {
    let files = base();
    let add = |name: &str, id: &str| {
        patch(vec![PatchOp::Add {
            path: "/indexes/-".into(),
            value: json!({ "id": id, "name": name, "parts": [{ "field": "00000000000000000000000005" }] }),
        }])
    };
    let a = add("x_idx", "00000000000000000000000901");
    let b = add("y_idx", "00000000000000000000000902");
    let out = apply_fixes(&files, &[&a, &b]);
    assert_eq!(out.applied, [0, 1]);
    assert_eq!(order_of(&out.files).indexes.len(), 3);
}

#[test]
fn missing_and_unsupported_files_are_rejected() {
    let files = base();
    let missing = Fix::Patch {
        file: "schema/public/nope.json".into(),
        ops: vec![],
    };
    let manifest = Fix::Patch {
        file: MANIFEST_PATH.into(),
        ops: vec![],
    };
    let out = apply_fixes(&files, &[&missing, &manifest]);
    assert_eq!(out.rejected.len(), 2);
}

#[test]
fn patched_types_file_keeps_its_schema_reference() {
    let files = base();
    let fix = Fix::Patch {
        file: TYPES_PATH.into(),
        ops: vec![PatchOp::Add {
            path: "/types/0/values/-".into(),
            value: json!("refunded"),
        }],
    };
    let out = apply_fixes(&files, &[&fix]);
    assert_eq!(out.applied, [0], "{:?}", out.rejected);
    let loaded = from_files(&out.files).unwrap();
    assert!(loaded.diagnostics.is_empty());
    assert!(out.files[&RelativePath::new(TYPES_PATH)].contains("\"$schema\""));
}

#[test]
fn json_path_converts_to_pointer() {
    assert_eq!(
        json_path_to_pointer("$.fields[1].nullable"),
        "/fields/1/nullable"
    );
    assert_eq!(
        json_path_to_pointer("$.fields[1].children[0].name"),
        "/fields/1/children/0/name"
    );
    assert_eq!(
        json_path_to_pointer("$.indexes[0].parts[2].field"),
        "/indexes/0/parts/2/field"
    );
    assert_eq!(json_path_to_pointer("$"), "");
}

#[test]
fn fix_serializes_as_rfc6902() {
    let fix = patch(vec![replace("/a", json!(1))]);
    assert_eq!(
        serde_json::to_value(&fix).unwrap(),
        json!({ "patch": { "file": ORDER, "ops": [{ "op": "replace", "path": "/a", "value": 1 }] } })
    );
}
