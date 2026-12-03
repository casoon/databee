//! Black-box tests of `databee validate` and `databee lint`.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn databee(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_databee"))
        .env_remove("DATABASE_URL")
        .arg("--project")
        .arg(project)
        .args(args)
        .output()
        .unwrap()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_str(&stdout(out)).unwrap_or_else(|e| panic!("{e}: {}", stdout(out)))
}

fn saved() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    databee_core::project::save(dir.path(), &fixture::project().0).unwrap();
    dir
}

fn edit_json(path: &Path, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    f(&mut v);
    fs::write(path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

#[test]
fn validate_clean_project_exits_0() {
    let dir = saved();
    let out = databee(dir.path(), &["validate"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    assert!(stdout(&out).contains("no findings"));
}

#[test]
fn validate_reports_and_fixes_a_nullable_primary_key() {
    let dir = saved();
    let customer = dir.path().join("schema/public/customer.json");
    edit_json(&customer, |v| {
        v["fields"][0]["nullable"] = Value::Bool(true)
    });

    let out = databee(dir.path(), &["validate"]);
    assert_eq!(code(&out), 1);
    let text = stdout(&out);
    assert!(text.contains("DB-VAL-005"), "{text}");
    assert!(text.contains("[fix available]"), "{text}");
    assert!(text.contains("schema/public/customer.json"), "{text}");
    assert!(text.contains("1 error, 0 warnings, 0 info"), "{text}");

    let out = databee(dir.path(), &["validate", "--fix", "--json"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    let body = json(&out);
    assert_eq!(body["ok"], true);
    assert_eq!(body["applied"].as_array().unwrap().len(), 1);
    assert_eq!(body["applied"][0]["rule_id"], "DB-VAL-005");
    assert_eq!(body["diagnostics"].as_array().unwrap().len(), 0);

    let text = fs::read_to_string(&customer).unwrap();
    assert_eq!(
        text.lines().nth(1).unwrap().trim(),
        "\"$schema\": \"https://casoon.github.io/databee/schemas/0.1/entity.schema.json\","
    );
    let out = databee(dir.path(), &["validate"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
}

#[test]
fn format_json_equals_the_global_json_flag() {
    let dir = saved();
    let a = databee(dir.path(), &["--json", "validate"]);
    let b = databee(dir.path(), &["validate", "--format", "json"]);
    assert_eq!(stdout(&a), stdout(&b));
    assert_eq!(json(&a)["ok"], true);
}

#[test]
fn broken_file_is_reported_with_exit_1_and_the_rest_is_validated() {
    let dir = saved();
    fs::write(dir.path().join("schema/public/order.json"), "{ nope").unwrap();
    let out = databee(dir.path(), &["validate", "--json"]);
    assert_eq!(code(&out), 1);
    let body = json(&out);
    let d = &body["diagnostics"][0];
    assert_eq!(d["rule_id"], "DB-FMT-003");
    assert_eq!(d["file"], "schema/public/order.json");
}

#[test]
fn validate_without_a_project_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = databee(dir.path(), &["validate"]);
    assert_eq!(code(&out), 2);
    let out = databee(dir.path(), &["lint"]);
    assert_eq!(code(&out), 2);
}

#[test]
fn init_writes_the_json_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let out = databee(dir.path(), &["init", "--name", "demo"]);
    assert_eq!(code(&out), 0);
    for kind in ["entity", "namespaces", "types", "domains"] {
        let schema = dir
            .path()
            .join(format!(".databee/schemas/{kind}.schema.json"));
        assert!(schema.is_file(), "{kind}");
    }
    let namespaces = fs::read_to_string(dir.path().join("schema/namespaces.json")).unwrap();
    assert!(
        namespaces.contains("https://casoon.github.io/databee/schemas/0.1/namespaces.schema.json")
    );
}

fn rules_of(body: &Value) -> Vec<String> {
    body["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["rule_id"].as_str().unwrap().to_owned())
        .collect()
}

/// Adds a table without primary key to the saved project.
fn add_audit_table(dir: &Path) {
    let namespace = fixture::project().0.namespaces[0].id.to_string();
    let entity = serde_json::json!({
        "id": "00000000000000000000000900",
        "namespace": namespace,
        "name": "audit",
        "kind": "table",
        "fields": [{
            "id": "00000000000000000000000901",
            "name": "event",
            "type": { "kind": "uuid" },
            "nullable": false
        }]
    });
    fs::write(
        dir.join("schema/public/audit.json"),
        serde_json::to_string_pretty(&entity).unwrap(),
    )
    .unwrap();
}

fn set_manifest(dir: &Path, extra: &str) {
    fs::write(
        dir.join("project.toml"),
        format!("format_version = 1\nname = \"orders\"\n{extra}"),
    )
    .unwrap();
}

#[test]
fn lint_reports_infos_but_passes_by_default() {
    let dir = saved();
    let out = databee(dir.path(), &["lint"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    assert!(stdout(&out).contains("PG005"), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("0 errors, 0 warnings, 1 info"),
        "{}",
        stdout(&out)
    );
    let out = databee(dir.path(), &["lint", "--fail-on", "info"]);
    assert_eq!(code(&out), 1);
    let out = databee(dir.path(), &["lint", "--fail-on", "warning"]);
    assert_eq!(code(&out), 0);
}

#[test]
fn fail_on_from_project_toml_is_used() {
    let dir = saved();
    add_audit_table(dir.path());
    assert_eq!(code(&databee(dir.path(), &["lint"])), 0);
    set_manifest(dir.path(), "\n[lint]\nfail_on = \"warning\"\n");
    let out = databee(dir.path(), &["lint", "--json"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json(&out)["ok"], false);
    // the command line wins over the file
    let out = databee(dir.path(), &["lint", "--fail-on", "error"]);
    assert_eq!(code(&out), 0);
}

#[test]
fn lint_fix_adds_an_index_for_an_unindexed_foreign_key() {
    let dir = saved();
    let order = dir.path().join("schema/public/order.json");
    edit_json(&order, |v| {
        v.as_object_mut().unwrap().remove("indexes");
    });
    let out = databee(dir.path(), &["lint", "--json"]);
    let body = json(&out);
    assert!(rules_of(&body).contains(&"PG002".to_owned()), "{body}");

    let out = databee(dir.path(), &["lint", "--fix", "--json"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    let body = json(&out);
    assert_eq!(body["applied"].as_array().unwrap().len(), 1);
    assert_eq!(body["applied"][0]["rule_id"], "PG002");
    assert!(!rules_of(&body).contains(&"PG002".to_owned()));

    let text = fs::read_to_string(&order).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let customer_ref = &v["fields"][1]["id"];
    assert_eq!(v["indexes"].as_array().unwrap().len(), 1);
    assert_eq!(v["indexes"][0]["name"], "order_customer_id_idx");
    assert_eq!(&v["indexes"][0]["parts"][0]["field"], customer_ref);
    assert_eq!(code(&databee(dir.path(), &["validate"])), 0);
}

#[test]
fn applied_fixes_carry_no_fix_available_suffix() {
    let dir = saved();
    let order = dir.path().join("schema/public/order.json");
    edit_json(&order, |v| {
        v.as_object_mut().unwrap().remove("indexes");
    });
    let out = databee(dir.path(), &["lint", "--fix"]);
    let text = stdout(&out);
    let applied: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.contains("Applied fixes"))
        .take(2)
        .collect();
    assert!(applied[0].contains("Applied fixes (1)"), "{text}");
    assert!(applied[1].contains("PG002"), "{text}");
    assert!(!applied[1].contains("[fix available]"), "{text}");
}

#[test]
fn suppression_with_reason_silences_pg001_and_without_reason_is_reported() {
    let dir = saved();
    add_audit_table(dir.path());
    let body = json(&databee(dir.path(), &["lint", "--json"]));
    assert!(rules_of(&body).contains(&"PG001".to_owned()), "{body}");

    let suppress = |reason: &str| {
        format!(
            "\n[[lint.suppress]]\nrule = \"PG001\"\ntarget = \"00000000000000000000000900\"\n{reason}"
        )
    };
    set_manifest(dir.path(), &suppress("reason = \"legacy audit table\"\n"));
    let body = json(&databee(dir.path(), &["lint", "--json"]));
    let rules = rules_of(&body);
    assert!(!rules.contains(&"PG001".to_owned()), "{body}");
    assert!(!rules.contains(&"DB-LINT-001".to_owned()), "{body}");

    set_manifest(dir.path(), &suppress(""));
    let body = json(&databee(dir.path(), &["lint", "--json"]));
    let rules = rules_of(&body);
    assert!(!rules.contains(&"PG001".to_owned()), "{body}");
    assert!(rules.contains(&"DB-LINT-001".to_owned()), "{body}");
}

#[test]
fn severity_off_in_project_toml_disables_a_rule() {
    let dir = saved();
    set_manifest(dir.path(), "\n[lint.severity]\nPG005 = \"off\"\n");
    let body = json(&databee(dir.path(), &["lint", "--json"]));
    assert!(rules_of(&body).is_empty(), "{body}");
}

/// The subset of the SARIF 2.1.0 schema that matters for consumers.
fn sarif_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "required": ["version", "runs"],
        "properties": {
            "version": { "const": "2.1.0" },
            "runs": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["tool", "results"],
                    "properties": {
                        "tool": {
                            "type": "object",
                            "required": ["driver"],
                            "properties": { "driver": {
                                "type": "object",
                                "required": ["name", "rules"],
                                "properties": {
                                    "name": { "type": "string" },
                                    "rules": { "type": "array", "items": {
                                        "type": "object",
                                        "required": ["id", "shortDescription"],
                                        "properties": {
                                            "id": { "type": "string" },
                                            "shortDescription": {
                                                "type": "object",
                                                "required": ["text"]
                                            }
                                        }
                                    } }
                                }
                            } }
                        },
                        "results": { "type": "array", "items": {
                            "type": "object",
                            "required": ["ruleId", "level", "message"],
                            "properties": {
                                "ruleId": { "type": "string" },
                                "ruleIndex": { "type": "integer", "minimum": 0 },
                                "level": { "enum": ["none", "note", "warning", "error"] },
                                "message": { "type": "object", "required": ["text"] },
                                "locations": { "type": "array", "items": {
                                    "type": "object",
                                    "properties": {
                                        "physicalLocation": {
                                            "type": "object",
                                            "required": ["artifactLocation"]
                                        },
                                        "logicalLocations": { "type": "array", "items": {
                                            "type": "object",
                                            "required": ["fullyQualifiedName"]
                                        } }
                                    }
                                } }
                            }
                        } }
                    }
                }
            }
        }
    })
}

#[test]
fn sarif_output_is_structurally_valid_and_lists_rules() {
    let dir = saved();
    add_audit_table(dir.path());
    let out = databee(dir.path(), &["lint", "--format", "sarif"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    let sarif = json(&out);
    let validator = jsonschema::validator_for(&sarif_schema()).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&sarif)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}\n{sarif}");

    assert_eq!(sarif["version"], "2.1.0");
    let run = &sarif["runs"][0];
    let rules: Vec<&str> = run["tool"]["driver"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    for id in [
        "PG001",
        "PG002",
        "PG003",
        "PG005",
        "PG006",
        "PG014",
        "PG017",
        "DB-LINT-001",
    ] {
        assert!(rules.contains(&id), "{id} missing in {rules:?}");
    }
    let results = run["results"].as_array().unwrap();
    let pg001 = results.iter().find(|r| r["ruleId"] == "PG001").unwrap();
    assert_eq!(pg001["level"], "warning");
    assert_eq!(
        run["tool"]["driver"]["rules"][pg001["ruleIndex"].as_u64().unwrap() as usize]["id"],
        "PG001"
    );
    let location = &pg001["locations"][0];
    assert_eq!(
        location["physicalLocation"]["artifactLocation"]["uri"],
        "schema/public/audit.json"
    );
    assert_eq!(location["logicalLocations"][0]["fullyQualifiedName"], "$");
    assert!(
        results
            .iter()
            .any(|r| r["ruleId"] == "PG005" && r["level"] == "note")
    );
}

#[test]
fn validate_can_emit_sarif_too() {
    let dir = saved();
    let customer = dir.path().join("schema/public/customer.json");
    edit_json(&customer, |v| {
        v["fields"][0]["nullable"] = Value::Bool(true)
    });
    let out = databee(dir.path(), &["validate", "--format", "sarif"]);
    assert_eq!(code(&out), 1);
    let sarif = json(&out);
    assert_eq!(sarif["version"], "2.1.0");
    let result = &sarif["runs"][0]["results"][0];
    assert_eq!(result["ruleId"], "DB-VAL-005");
    assert_eq!(result["level"], "error");
    assert_eq!(
        result["locations"][0]["logicalLocations"][0]["fullyQualifiedName"],
        "$.fields[0].nullable"
    );
}

#[test]
fn color_always_styles_text_but_never_machine_output() {
    let dir = saved();
    let out = databee(dir.path(), &["--color", "always", "lint"]);
    assert!(stdout(&out).contains('\x1b'), "{}", stdout(&out));
    let plain = databee(dir.path(), &["--color", "never", "lint"]);
    assert!(!stdout(&plain).contains('\x1b'));
    assert!(stdout(&plain).contains("0 errors, 0 warnings, 1 info"));

    for args in [
        &["--color", "always", "--json", "lint"][..],
        &["--color", "always", "lint", "--format", "json"],
        &["--color", "always", "lint", "--format", "sarif"],
        &["--color", "always", "generate", "ddl"],
    ] {
        let out = databee(dir.path(), args);
        assert!(!stdout(&out).contains('\x1b'), "{args:?}");
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains('\x1b'),
            "{args:?}"
        );
    }
}
