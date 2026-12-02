//! MongoDB index specifications as model indexes.

use databee_model::{Expr, Field, IdGen, Index, IndexPart};
use serde_json::{Map, Value, json};

use crate::extensions;
use crate::fields::find_path;

/// One entry of `listIndexes`. The key order is the order of the index parts.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexSpec {
    pub name: String,
    /// `1`, `-1`, `"text"`, `"hashed"`, `"2dsphere"`, ... per field path.
    pub keys: Vec<(String, Value)>,
    pub unique: bool,
    /// Every other property of the specification (`sparse`, `expireAfterSeconds`,
    /// `partialFilterExpression`, `collation`, `weights`, `hidden`, `v`, ...).
    pub options: Map<String, Value>,
}

fn direction_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn weight_fields(options: &Map<String, Value>) -> Vec<String> {
    options
        .get("weights")
        .and_then(Value::as_object)
        .map(|w| w.keys().cloned().collect())
        .unwrap_or_default()
}

/// The field paths of the index parts: a text index expands to its weighted fields.
fn part_paths(spec: &IndexSpec) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (path, dir) in &spec.keys {
        match path.as_str() {
            "_fts" => {
                for f in weight_fields(&spec.options) {
                    out.push((f, json!("text")));
                }
            }
            "_ftsx" => {}
            _ => out.push((path.clone(), dir.clone())),
        }
    }
    out
}

/// The name MongoDB gives an index without an explicit name.
fn default_name(parts: &[(String, Value)]) -> String {
    parts
        .iter()
        .map(|(p, d)| format!("{p}_{}", direction_text(d)))
        .collect::<Vec<_>>()
        .join("_")
}

fn kind(parts: &[(String, Value)]) -> &'static str {
    let dir_is = |d: &Value, name: &str| d.as_str() == Some(name);
    if parts.iter().any(|(_, d)| dir_is(d, "text")) {
        "text"
    } else if parts.iter().any(|(_, d)| dir_is(d, "hashed")) {
        "hashed"
    } else if parts.iter().any(|(_, d)| {
        ["2dsphere", "2d", "geoHaystack"]
            .iter()
            .any(|g| dir_is(d, g))
    }) {
        "geospatial"
    } else if parts.iter().any(|(p, _)| p.ends_with("$**")) {
        "wildcard"
    } else {
        "standard"
    }
}

/// The model index for `spec`; parts are the fields of `fields` where the path exists
/// there, else the path as an expression part.
pub fn build_index(spec: &IndexSpec, fields: &[Field], ids: &mut dyn IdGen) -> Index {
    let parts = part_paths(spec);
    let model_parts: Vec<IndexPart> = parts
        .iter()
        .map(|(path, _)| match find_path(fields, path) {
            Some(f) => IndexPart::Field(f.id),
            None => IndexPart::Expr(Expr::new(path.clone())),
        })
        .collect();

    let mut data = Map::new();
    data.insert(
        "keys".into(),
        Value::Array(parts.iter().map(|(p, d)| json!([p, d])).collect()),
    );
    data.insert("kind".into(), json!(kind(&parts)));
    let mut rest = spec.options.clone();
    let predicate = rest
        .remove("partialFilterExpression")
        .map(|p| Expr::new(serde_json::to_string(&p).expect("JSON serializes")));
    if let Some(v) = rest.remove("sparse")
        && v == Value::Bool(true)
    {
        data.insert("sparse".into(), v);
    }
    if let Some(v) = rest.remove("expireAfterSeconds") {
        data.insert("ttl_seconds".into(), v);
    }
    if let Some(v) = rest.remove("hidden")
        && v == Value::Bool(true)
    {
        data.insert("hidden".into(), v);
    }
    if let Some(v) = rest.remove("collation") {
        data.insert("collation".into(), v);
    }
    let mut text = Map::new();
    for (from, to) in [
        ("weights", "weights"),
        ("default_language", "default_language"),
        ("language_override", "language_override"),
        ("textIndexVersion", "version"),
    ] {
        if let Some(v) = rest.remove(from) {
            text.insert(to.into(), v);
        }
    }
    if !text.is_empty() {
        data.insert("text".into(), Value::Object(text));
    }
    for k in ["ns", "background"] {
        rest.remove(k);
    }
    if let Some(v) = rest.remove("v") {
        data.insert("version".into(), v);
    }
    if !rest.is_empty() {
        data.insert("options".into(), Value::Object(rest));
    }

    let name_generated = spec.name == default_name(&parts);
    Index {
        id: ids.next_id(),
        name: spec.name.clone(),
        name_generated,
        unique: spec.unique,
        parts: model_parts,
        predicate,
        extensions: extensions(data),
    }
}
