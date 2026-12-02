//! Builds the model fields of a collection from the sampled structure and the fields the
//! validator declares.
//!
//! A field is `optional` unless the validator requires it (`declared`) or it is present in
//! every sampled instance of its parent and the sample is large enough to mean something
//! (`inferred`, see `REQUIRED_MIN_SAMPLE`). Absent and `null` are kept apart: `optional`
//! says the field may be missing, `nullable` says it may hold an explicit `null`.

use std::collections::BTreeMap;

use databee_model::{Diagnostic, Field, Id, IdGen, IntBits, LogicalType, Meta, Origin, Severity};
use serde_json::{Map, json};

use crate::stats::{FieldStats, ObjStats, ValueStats};
use crate::validator::DeclField;
use crate::{GAP_RULE, extensions};

/// A field is only inferred as required when at least this many instances of its parent
/// were sampled, or the whole collection was.
pub const REQUIRED_MIN_SAMPLE: u64 = 100;
/// Objects nested deeper than this are not expanded.
pub const MAX_DEPTH: usize = 12;

/// A set of BSON type names; arrays carry the types of their elements.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TypeSet {
    pub names: Vec<String>,
    pub elements: Option<Box<TypeSet>>,
}

impl TypeSet {
    fn from_values(vs: &ValueStats) -> TypeSet {
        let mut names: Vec<String> = Vec::new();
        for t in vs.types.keys().filter(|t| **t != "null") {
            if *t == "binData" {
                if vs.binary_subtypes.contains(&4) {
                    names.push("uuid".to_owned());
                }
                if vs.binary_subtypes.iter().any(|s| *s != 4) {
                    names.push("binData".to_owned());
                }
            } else {
                names.push((*t).to_owned());
            }
        }
        names.sort();
        let elements = vs
            .array
            .as_ref()
            .map(|a| Box::new(TypeSet::from_values(&a.elements)));
        TypeSet { names, elements }
    }

    fn from_declared(d: &DeclField, observed: Option<&ValueStats>) -> TypeSet {
        let mut names: Vec<String> = d.types.iter().filter(|t| *t != "null").cloned().collect();
        names.sort();
        let elements = if names.iter().any(|n| n == "array") {
            Some(Box::new(match d.element_types() {
                Some(i) => TypeSet::from_declared(
                    i,
                    observed.and_then(|o| o.array.as_ref()).map(|a| &a.elements),
                ),
                None => observed
                    .and_then(|o| o.array.as_ref())
                    .map(|a| TypeSet::from_values(&a.elements))
                    .unwrap_or_default(),
            }))
        } else {
            None
        };
        TypeSet { names, elements }
    }

    /// `string`, `int|string`, `array<objectId>`; `unknown` if nothing is known.
    pub fn describe(&self) -> String {
        if self.names.is_empty() {
            return "unknown".to_owned();
        }
        self.names
            .iter()
            .map(|n| match (n.as_str(), &self.elements) {
                ("array", Some(e)) => format!("array<{}>", e.describe()),
                _ => n.clone(),
            })
            .collect::<Vec<_>>()
            .join("|")
    }

    pub fn logical(&self) -> LogicalType {
        let mut variants: Vec<LogicalType> = Vec::new();
        for n in &self.names {
            let t = match n.as_str() {
                "string" => LogicalType::Text { max_len: None },
                "int" => LogicalType::Int { bits: IntBits::B32 },
                "long" => LogicalType::Int { bits: IntBits::B64 },
                "double" => LogicalType::Float { bits: 64 },
                "bool" => LogicalType::Bool,
                "date" => LogicalType::Timestamp { tz: true },
                "uuid" => LogicalType::Uuid,
                "binData" => LogicalType::Bytes,
                "object" => LogicalType::Object,
                "array" => LogicalType::Array {
                    item: Box::new(
                        self.elements
                            .as_ref()
                            .map_or(LogicalType::Native, |e| e.logical()),
                    ),
                },
                _ => LogicalType::Native,
            };
            if !variants.contains(&t) {
                variants.push(t);
            }
        }
        match variants.len() {
            0 => LogicalType::Native,
            1 => variants.remove(0),
            _ => LogicalType::Union { variants },
        }
    }
}

pub struct Cx<'a> {
    pub ids: &'a mut dyn IdGen,
    pub diagnostics: &'a mut Vec<Diagnostic>,
    /// The whole collection was sampled.
    pub whole: bool,
    /// `ns.collection`, for messages.
    pub entity: String,
    pub entity_id: Id,
}

fn round3(x: f64) -> f32 {
    ((x * 1000.0).round() / 1000.0) as f32
}

/// The fields of the documents of a collection: `_id` first, then the sampled fields in
/// order of first appearance, then the declared ones that were never seen.
pub fn build_top(cx: &mut Cx<'_>, declared: &[DeclField], stats: &ObjStats) -> Vec<Field> {
    object_fields(cx, declared, Some(stats), "sampled documents", "", 0, true)
}

fn object_fields(
    cx: &mut Cx<'_>,
    declared: &[DeclField],
    stats: Option<&ObjStats>,
    unit: &str,
    path: &str,
    depth: usize,
    top: bool,
) -> Vec<Field> {
    let instances = stats.map_or(0, |s| s.instances);
    let mut names: Vec<String> = Vec::new();
    if top {
        names.push("_id".to_owned());
    }
    if let Some(s) = stats {
        for (n, _) in &s.fields {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        if s.overflow {
            cx.diagnostics.push(
                Diagnostic::new(
                    GAP_RULE,
                    Severity::Warning,
                    format!(
                        "{}: object `{}` has more than {} distinct keys; further keys are not captured (dynamic keys?)",
                        cx.entity,
                        if path.is_empty() { "<document>" } else { path },
                        crate::stats::MAX_KEYS
                    ),
                )
                .with_target(cx.entity_id),
            );
        }
    }
    for d in declared {
        if !names.contains(&d.name) {
            names.push(d.name.clone());
        }
    }
    names
        .into_iter()
        .map(|name| {
            let d = declared.iter().find(|d| d.name == name);
            let f = stats.and_then(|s| s.field(&name));
            let field_path = if path.is_empty() {
                name.clone()
            } else {
                format!("{path}.{name}")
            };
            one_field(
                cx,
                &name,
                d,
                f,
                instances,
                unit,
                &field_path,
                depth,
                top && name == "_id",
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn one_field(
    cx: &mut Cx<'_>,
    name: &str,
    d: Option<&DeclField>,
    f: Option<&FieldStats>,
    of: u64,
    unit: &str,
    path: &str,
    depth: usize,
    is_id: bool,
) -> Field {
    let values = f.map(|f| &f.values);
    let present = f.map_or(0, |f| f.present);

    let declared_types = d.filter(|d| !d.types.is_empty());
    let set = match (declared_types, values) {
        (Some(d), v) => TypeSet::from_declared(d, v),
        (None, Some(v)) => TypeSet::from_values(v),
        (None, None) => TypeSet::default(),
    };
    let set = if is_id && set.names.is_empty() {
        TypeSet {
            names: vec!["objectId".to_owned()],
            elements: None,
        }
    } else {
        set
    };
    let nullable = match declared_types {
        Some(d) => d.types.iter().any(|t| t == "null"),
        None => values.is_some_and(|v| v.types.contains_key("null")),
    };

    // Presence: required by the validator, inferred from a sample that says so, or optional.
    let sample_text = if of > 0 {
        format!("present in {present}/{of} {unit}")
    } else {
        "not seen in the sample".to_owned()
    };
    let (optional, requirement, rationale) = if is_id {
        (false, "primary key", "every document has an _id".to_owned())
    } else if let Some(d) = d {
        if d.required {
            (
                false,
                "declared",
                format!("required by the validator; {sample_text}"),
            )
        } else {
            (
                true,
                "optional",
                format!("not required by the validator; {sample_text}"),
            )
        }
    } else if of > 0 && present == of && (cx.whole || of >= REQUIRED_MIN_SAMPLE) {
        let how = if cx.whole && of < REQUIRED_MIN_SAMPLE {
            " (whole collection)"
        } else {
            ""
        };
        (false, "inferred", format!("{sample_text}{how}"))
    } else if of > 0 && present == of {
        (
            true,
            "optional",
            format!(
                "{sample_text}, but fewer than {REQUIRED_MIN_SAMPLE} and not the whole collection"
            ),
        )
    } else {
        (true, "optional", sample_text)
    };

    let decl_children = d.map_or(&[][..], |d| d.object_properties());
    let observed_objects = values.and_then(ValueStats::all_objects);
    let mut children = Vec::new();
    let mut truncated = false;
    if observed_objects.is_some() || !decl_children.is_empty() {
        if depth + 1 >= MAX_DEPTH {
            truncated = true;
            cx.diagnostics.push(
                Diagnostic::new(
                    GAP_RULE,
                    Severity::Warning,
                    format!(
                        "{}: field `{path}` nests deeper than {MAX_DEPTH} levels; its children are not captured",
                        cx.entity
                    ),
                )
                .with_target(cx.entity_id),
            );
        } else {
            children = object_fields(
                cx,
                decl_children,
                observed_objects.as_ref(),
                &format!("sampled `{path}` objects"),
                path,
                depth + 1,
                false,
            );
        }
    }

    let mut data = Map::new();
    data.insert("bson_type".into(), json!(set.describe()));
    if let Some(v) = values {
        let types: BTreeMap<&str, u64> = v.types.iter().map(|(k, n)| (*k, *n)).collect();
        data.insert("types".into(), json!(types));
        if let Some(arrays) = &v.array {
            let items: u64 = arrays.elements.types.values().sum();
            data.insert(
                "array".into(),
                json!({"arrays": arrays.arrays, "items": items}),
            );
        }
    }
    if of > 0 && !is_id {
        data.insert("presence".into(), json!({"present": present, "of": of}));
    }
    data.insert("requirement".into(), json!(requirement));
    data.insert("rationale".into(), json!(rationale));
    if truncated {
        data.insert("truncated".into(), json!(true));
    }

    let meta = if d.is_some() || is_id {
        Meta::default()
    } else {
        let confidence = if cx.whole {
            1.0
        } else {
            present as f64 / (present as f64 + 1.0)
        };
        Meta {
            origin: Origin::Inferred,
            confidence: Some(round3(confidence)),
        }
    };

    Field {
        id: cx.ids.next_id(),
        name: name.to_owned(),
        ty: set.logical(),
        nullable,
        optional,
        sensitive: false,
        default: None,
        comment: d.and_then(|d| d.description.clone()),
        children,
        meta,
        extensions: extensions(data),
    }
}

/// The field at `path` (`a.b`), looking through arrays of objects.
pub fn find_path<'a>(fields: &'a [Field], path: &str) -> Option<&'a Field> {
    let (head, rest) = match path.split_once('.') {
        Some((h, r)) => (h, Some(r)),
        None => (path, None),
    };
    let f = fields.iter().find(|f| f.name == head)?;
    match rest {
        None => Some(f),
        Some(r) => find_path(&f.children, r),
    }
}
