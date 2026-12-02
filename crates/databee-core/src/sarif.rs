//! SARIF 2.1.0 output for validation and lint findings.

use databee_model::{Diagnostic, Severity};
use serde_json::{Value, json};

fn level(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "note",
    }
}

/// Builds a SARIF log with one run. `rules` lists the rules of the tool as
/// (id, description); rules that occur in `diagnostics` but are missing there
/// are added so that every result resolves to a rule.
pub fn render(rules: &[(&str, &str)], diagnostics: &[Diagnostic]) -> Value {
    let mut catalog: Vec<(String, String)> = rules
        .iter()
        .map(|(id, text)| ((*id).to_owned(), (*text).to_owned()))
        .collect();
    for d in diagnostics {
        if !catalog.iter().any(|(id, _)| *id == d.rule_id) {
            catalog.push((d.rule_id.clone(), d.rule_id.clone()));
        }
    }

    let results: Vec<Value> = diagnostics
        .iter()
        .map(|d| {
            let index = catalog
                .iter()
                .position(|(id, _)| *id == d.rule_id)
                .expect("catalog contains every reported rule");
            let mut result = json!({
                "ruleId": d.rule_id,
                "ruleIndex": index,
                "level": level(d.severity),
                "message": { "text": d.message },
            });
            let mut location = serde_json::Map::new();
            if let Some(file) = &d.file {
                location.insert(
                    "physicalLocation".into(),
                    json!({ "artifactLocation": { "uri": file } }),
                );
            }
            if let Some(path) = &d.json_path {
                location.insert(
                    "logicalLocations".into(),
                    json!([{ "kind": "member", "fullyQualifiedName": path }]),
                );
            }
            if !location.is_empty() {
                result["locations"] = json!([Value::Object(location)]);
            }
            if let Some(target) = d.target {
                result["properties"] = json!({ "target": target.to_string() });
            }
            result
        })
        .collect();

    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "databee",
                    "version": env!("CARGO_PKG_VERSION"),
                    "rules": catalog
                        .iter()
                        .map(|(id, text)| json!({
                            "id": id,
                            "shortDescription": { "text": text },
                        }))
                        .collect::<Vec<_>>(),
                }
            },
            "results": results,
        }],
    })
}
