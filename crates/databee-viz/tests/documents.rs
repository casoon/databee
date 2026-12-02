//! The JSON Schema of a MongoDB project describes the documents of the `ndjson` export.

use std::fs;
use std::path::{Path, PathBuf};

use databee_model::{Files, Project, RelativePath, from_files};
use databee_viz::to_json_schemas;
use serde_json::Value;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn read_dir(root: &Path, dir: &Path, files: &mut Files) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            read_dir(root, &path, files);
        } else if path.extension().is_some_and(|e| e == "json") {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            files.insert(RelativePath::new(rel), fs::read_to_string(&path).unwrap());
        }
    }
}

fn shop() -> Project {
    let root = fixture("shop_mongodb_model");
    let mut files = Files::new();
    files.insert(
        RelativePath::new("project.toml"),
        fs::read_to_string(root.join("project.toml")).unwrap(),
    );
    read_dir(&root, &root.join("schema"), &mut files);
    from_files(&files).unwrap().project
}

#[test]
fn the_documents_of_the_shop_fit_their_schemas() {
    let p = shop();
    let (files, losses) = to_json_schemas(&p);
    // Every BSON type of the shop has an Extended JSON form.
    assert!(losses.is_empty(), "{losses:?}");
    for (collection, ndjson) in [
        ("customers", "customers.ndjson"),
        ("orders", "orders.ndjson"),
        ("products", "products.ndjson"),
        ("sessions", "sessions.ndjson"),
    ] {
        let file = files
            .iter()
            .find(|f| f.name.ends_with(&format!(".{collection}.schema.json")))
            .unwrap();
        let schema: Value = serde_json::from_str(&file.content).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let text = fs::read_to_string(fixture("shop_mongodb").join(ndjson)).unwrap();
        for (n, line) in text.lines().enumerate() {
            let doc: Value = serde_json::from_str(line).unwrap();
            let errors: Vec<String> = validator.iter_errors(&doc).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{collection} line {}: {errors:?}", n + 1);
        }
    }
}

#[test]
fn an_object_id_is_described_as_the_oid_form_of_the_export() {
    let p = shop();
    let (files, _) = to_json_schemas(&p);
    let orders = files
        .iter()
        .find(|f| f.name.ends_with(".orders.schema.json"))
        .unwrap();
    let schema: Value = serde_json::from_str(&orders.content).unwrap();
    let id = &schema["properties"]["_id"];
    assert_eq!(id["properties"]["$oid"]["type"], "string");
    assert_eq!(id["required"][0], "$oid");
    let placed = &schema["properties"]["placed_at"];
    assert!(placed["properties"]["$date"].is_object());
    assert!(
        schema.get("additionalProperties").is_none(),
        "a sample is not a closed schema"
    );
    let validator = jsonschema::validator_for(&schema).unwrap();
    // A plain string is not an ObjectId in the export.
    let plain: Value = serde_json::json!({"_id": "d00000000000000000000001"});
    assert!(!validator.is_valid(&plain));
}
