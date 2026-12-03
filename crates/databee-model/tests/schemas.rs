#[path = "common/fixture.rs"]
mod fixture;

use databee_model::*;
use fixture::*;

fn validator(files: &Files, kind: &str) -> jsonschema::Validator {
    let text = &files[&RelativePath::new(format!(".databee/schemas/{kind}.schema.json"))];
    jsonschema::validator_for(&serde_json::from_str(text).unwrap()).unwrap()
}

fn with_domain(mut project: Project) -> Project {
    let mut ids = SeqIdGen::new();
    for _ in 0..500 {
        ids.next_id();
    }
    let entity_ids: Vec<Id> = project.entities.iter().map(|e| e.id).collect();
    project.domains = Some(DomainOverlay {
        domains: vec![Domain {
            id: ids.next_id(),
            name: "sales".into(),
            description: Some("Sales".into()),
            entities: entity_ids,
        }],
    });
    project
}

#[test]
fn fixture_files_are_valid_against_generated_schemas() {
    let (project, _) = project();
    let files = to_files(&with_domain(project)).unwrap();
    let mut checked = 0;
    for (path, text) in &files {
        let kind = match path.as_str() {
            NAMESPACES_PATH => "namespaces",
            TYPES_PATH => "types",
            DOMAINS_PATH => "domains",
            _ if is_entity_file(path) => "entity",
            _ => continue,
        };
        let instance: serde_json::Value = serde_json::from_str(text).unwrap();
        let errors: Vec<String> = validator(&files, kind)
            .iter_errors(&instance)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{path}: {errors:?}");
        checked += 1;
    }
    assert_eq!(checked, 5);
}

#[test]
fn schema_rejects_invalid_entities() {
    let (project, _) = project();
    let files = to_files(&project).unwrap();
    let v = validator(&files, "entity");
    let ns = "00000000000000000000000001";
    assert!(
        v.is_valid(&serde_json::json!({ "id": ns, "namespace": ns, "name": "x", "kind": "table" }))
    );
    assert!(!v.is_valid(&serde_json::json!({ "id": ns, "namespace": ns, "name": "x" })));
    assert!(!v.is_valid(
        &serde_json::json!({ "id": "nope", "namespace": ns, "name": "x", "kind": "table" })
    ));
}

#[test]
fn schema_reference_is_the_first_key_and_published() {
    let (project, _) = project();
    let files = to_files(&with_domain(project)).unwrap();
    let expect = [
        (
            "schema/public/order.json",
            "https://casoon.github.io/databee/schemas/0.1/entity.schema.json",
        ),
        (
            "schema/namespaces.json",
            "https://casoon.github.io/databee/schemas/0.1/namespaces.schema.json",
        ),
        (
            "schema/types.json",
            "https://casoon.github.io/databee/schemas/0.1/types.schema.json",
        ),
        (
            "schema/domains.json",
            "https://casoon.github.io/databee/schemas/0.1/domains.schema.json",
        ),
    ];
    for (path, reference) in expect {
        let text = &files[&RelativePath::new(path)];
        let second_line = text.lines().nth(1).unwrap().trim();
        assert_eq!(
            second_line,
            format!("\"$schema\": \"{reference}\","),
            "{path}"
        );
    }
}

#[test]
fn files_without_schema_reference_and_bare_arrays_still_load() {
    let (project, _) = project();
    let mut files = to_files(&project).unwrap();
    for path in ["schema/public/order.json", "schema/public/customer.json"] {
        let p = RelativePath::new(path);
        let mut v: serde_json::Value = serde_json::from_str(&files[&p]).unwrap();
        v.as_object_mut().unwrap().remove("$schema").unwrap();
        files.insert(p, serde_json::to_string_pretty(&v).unwrap());
    }
    let ns: serde_json::Value =
        serde_json::from_str(&files[&RelativePath::new(NAMESPACES_PATH)]).unwrap();
    files.insert(
        RelativePath::new(NAMESPACES_PATH),
        serde_json::to_string(&ns["namespaces"]).unwrap(),
    );
    let loaded = from_files(&files).unwrap();
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.project, project);
}

#[test]
fn broken_wrapped_list_reports_a_precise_path() {
    let (project, _) = project();
    let mut files = to_files(&project).unwrap();
    files.insert(
        RelativePath::new(TYPES_PATH),
        r#"{ "types": [ { "id": "x" } ] }"#.into(),
    );
    let loaded = from_files(&files).unwrap();
    let d = &loaded.diagnostics[0];
    assert_eq!(d.file.as_deref(), Some(TYPES_PATH));
    assert!(
        d.json_path.as_deref().unwrap().starts_with("$.types[0]"),
        "{d:?}"
    );
}

/// `$schema` points to the page; the files there must be the schemas of this version.
/// After a change to a project file type, `DATABEE_WRITE_SCHEMAS=1` writes them again.
#[test]
fn published_schemas_match_this_version() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../site/public/schemas")
        .join(schema_version());
    let write = std::env::var_os("DATABEE_WRITE_SCHEMAS").is_some();
    for (path, text) in schema_files() {
        let file = dir.join(path.as_str().rsplit('/').next().unwrap());
        if write {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&file, &text).unwrap();
        }
        let published = std::fs::read_to_string(&file).unwrap_or_default();
        assert!(
            published == text,
            "{} is out of date; run DATABEE_WRITE_SCHEMAS=1 cargo test -p databee-model --test schemas",
            file.display()
        );
    }
}
