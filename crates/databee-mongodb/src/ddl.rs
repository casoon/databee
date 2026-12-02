//! The `mongosh` script of a project: one `createCollection` with a `$jsonSchema` validator
//! and one `createIndex` per index, in a fixed order (namespaces, collections and indexes by
//! name). Pure: the same model always gives the same script. The script is also available as a
//! plan of commands (`script_plan`), which the live tests run through the driver.
//!
//! The validator comes from the fields of the model: `bsonType` (a list for unions, with
//! `null` for a nullable field), `required` only for fields that are not `optional`,
//! `properties` recursively for nested objects, `items` for arrays, `enum` and `maxLength`.
//! What a verbatim validator of a pulled collection says beyond that (ranges, patterns,
//! `anyOf`, ...) is not generated and reported as `DB-DDL-011`.

use std::collections::BTreeSet;

use databee_adapter::{DdlArtifact, Statement};
use databee_model::{
    Diagnostic, Dialect, Entity, EntityKind, Field, Id, Index, IndexPart, LogicalType, Project,
    Severity, TypeKind,
};
use serde_json::{Map, Value};

/// A keyword of the validator of a collection that the script does not generate.
pub const VALIDATOR_RULE: &str = "DB-DDL-011";
/// An index the script does not create.
pub const INDEX_RULE: &str = "DB-DDL-012";
/// A field without a BSON type: the validator leaves it unconstrained.
pub const TYPE_RULE: &str = "DB-DDL-013";
/// The validator is built from fields inferred from a sample of documents.
pub const INFERRED_RULE: &str = "DB-DDL-014";

/// Ordered JSON, so the output does not depend on how `serde_json` orders object keys.
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Obj(Vec<(String, J)>),
    Arr(Vec<J>),
    Lit(Value),
}

impl J {
    fn str(s: impl Into<String>) -> J {
        J::Lit(Value::String(s.into()))
    }

    /// Any value, with the keys of every object sorted.
    pub fn from_value(v: &Value) -> J {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                J::Obj(
                    keys.into_iter()
                        .map(|k| (k.clone(), J::from_value(&m[k])))
                        .collect(),
                )
            }
            Value::Array(a) => J::Arr(a.iter().map(J::from_value).collect()),
            other => J::Lit(other.clone()),
        }
    }

    /// The value (objects in insertion order only if `serde_json` keeps it).
    pub fn to_value(&self) -> Value {
        match self {
            J::Obj(kv) => {
                let mut m = Map::new();
                for (k, v) in kv {
                    m.insert(k.clone(), v.to_value());
                }
                Value::Object(m)
            }
            J::Arr(a) => Value::Array(a.iter().map(J::to_value).collect()),
            J::Lit(v) => v.clone(),
        }
    }

    /// Indented text, two spaces per level.
    pub fn render(&self, level: usize) -> String {
        let pad = "  ".repeat(level + 1);
        let end = "  ".repeat(level);
        match self {
            J::Obj(kv) if kv.is_empty() => "{}".to_owned(),
            J::Obj(kv) => {
                let items: Vec<String> = kv
                    .iter()
                    .map(|(k, v)| {
                        format!(
                            "{pad}{}: {}",
                            serde_json::to_string(k).expect("string"),
                            v.render(level + 1)
                        )
                    })
                    .collect();
                format!("{{\n{}\n{end}}}", items.join(",\n"))
            }
            J::Arr(a) if a.iter().all(|x| matches!(x, J::Lit(_))) => format!(
                "[{}]",
                a.iter().map(|x| x.render(0)).collect::<Vec<_>>().join(", ")
            ),
            J::Arr(a) if a.is_empty() => "[]".to_owned(),
            J::Arr(a) => {
                let items: Vec<String> = a
                    .iter()
                    .map(|v| format!("{pad}{}", v.render(level + 1)))
                    .collect();
                format!("[\n{}\n{end}]", items.join(",\n"))
            }
            J::Lit(v) => serde_json::to_string(v).expect("value"),
        }
    }
}

/// One index of the script.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexPlan {
    /// Field path and direction (`1`, `-1`, `"text"`, `"hashed"`, `"2dsphere"`), in order.
    pub keys: Vec<(String, Value)>,
    /// `name`, `unique`, `sparse`, ... in a fixed order.
    pub options: J,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CollectionPlan {
    pub name: String,
    /// The options of `createCollection` (`validator`, `capped`, ...).
    pub options: J,
    pub indexes: Vec<IndexPlan>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamespacePlan {
    pub database: String,
    pub collections: Vec<CollectionPlan>,
}

fn warn(rule: &str, message: String, target: Id) -> Diagnostic {
    Diagnostic::new(rule, Severity::Warning, message).with_target(target)
}

/// The names of the BSON types of a field type; `None` if the type says nothing.
fn bson_names(ty: &LogicalType, bson: Option<&str>) -> Option<Vec<String>> {
    let from_text = |text: &str| -> Option<Vec<String>> {
        if text.is_empty() || text == "unknown" {
            return None;
        }
        let names: Vec<String> = text
            .split('|')
            .map(|n| {
                if n.starts_with("array<") {
                    "array".to_owned()
                } else if n == "uuid" {
                    "binData".to_owned()
                } else {
                    n.to_owned()
                }
            })
            .collect();
        Some(names)
    };
    match ty {
        LogicalType::Native | LogicalType::Union { .. } => {
            bson.and_then(from_text).or_else(|| match ty {
                LogicalType::Union { variants } => {
                    let mut all = Vec::new();
                    for v in variants {
                        all.extend(bson_names(v, None)?);
                    }
                    Some(all)
                }
                _ => None,
            })
        }
        LogicalType::Text { .. } => Some(vec!["string".into()]),
        LogicalType::Bool => Some(vec!["bool".into()]),
        LogicalType::Int { bits } => Some(vec![
            if u8::from(*bits) == 64 { "long" } else { "int" }.into(),
        ]),
        LogicalType::Decimal { .. } => Some(vec!["decimal".into()]),
        LogicalType::Float { .. } => Some(vec!["double".into()]),
        LogicalType::Bytes | LogicalType::Uuid => Some(vec!["binData".into()]),
        LogicalType::Date | LogicalType::Timestamp { .. } => Some(vec!["date".into()]),
        LogicalType::Time { .. } | LogicalType::Interval => Some(vec!["string".into()]),
        LogicalType::Object => Some(vec!["object".into()]),
        LogicalType::Array { .. } => Some(vec!["array".into()]),
        LogicalType::Json | LogicalType::Enum { .. } => match ty {
            LogicalType::Enum { .. } => Some(vec!["string".into()]),
            _ => None,
        },
    }
}

fn ext_of(f: &Field) -> Option<&Map<String, Value>> {
    f.extensions
        .0
        .get("mongodb")
        .and_then(|e| e.data.as_object())
}

fn bson_of(f: &Field) -> Option<&str> {
    ext_of(f)
        .and_then(|m| m.get("bson_type"))
        .and_then(Value::as_str)
}

fn type_value(mut names: Vec<String>) -> J {
    names.sort();
    names.dedup();
    if names.len() == 1 {
        J::str(names.remove(0))
    } else {
        J::Arr(names.into_iter().map(J::str).collect())
    }
}

struct Gen<'a> {
    project: &'a Project,
    diagnostics: Vec<Diagnostic>,
    entity: &'a Entity,
}

impl Gen<'_> {
    fn enum_values(&self, f: &Field) -> Option<Vec<String>> {
        if let Some(v) = ext_of(f)
            .and_then(|m| m.get("enum"))
            .and_then(Value::as_array)
        {
            return Some(
                v.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect(),
            );
        }
        if let LogicalType::Enum { type_id } = &f.ty {
            return self
                .project
                .types
                .iter()
                .find(|t| t.id == *type_id)
                .and_then(|t| match &t.kind {
                    TypeKind::Enum { values } => Some(values.clone()),
                    TypeKind::Domain { .. } => None,
                });
        }
        None
    }

    /// The schema of an object with these fields.
    fn object_schema(&mut self, fields: &[Field], top: bool, path: &str) -> Vec<(String, J)> {
        let mut required: Vec<J> = Vec::new();
        let mut props: Vec<(String, J)> = Vec::new();
        for f in fields {
            if top && f.name == "_id" && is_default_id(f) {
                continue;
            }
            if !f.optional && !(top && f.name == "_id") {
                required.push(J::str(f.name.clone()));
            }
            let p = format!("{path}{}", f.name);
            props.push((f.name.clone(), self.property(f, &p)));
        }
        let mut out = Vec::new();
        if !required.is_empty() {
            out.push(("required".to_owned(), J::Arr(required)));
        }
        out.push(("properties".to_owned(), J::Obj(props)));
        out
    }

    fn item_schema(&mut self, f: &Field, item: &LogicalType, path: &str) -> Option<J> {
        match item {
            LogicalType::Object => {
                let mut kv = vec![("bsonType".to_owned(), J::str("object"))];
                if !f.children.is_empty() {
                    kv.extend(self.object_schema(&f.children, false, &format!("{path}.")));
                }
                Some(J::Obj(kv))
            }
            other => {
                let inner = bson_of(f)
                    .and_then(|b| b.strip_prefix("array<").and_then(|s| s.strip_suffix('>')));
                let names = bson_names(other, inner)?;
                Some(J::Obj(vec![("bsonType".to_owned(), type_value(names))]))
            }
        }
    }

    fn property(&mut self, f: &Field, path: &str) -> J {
        let mut kv: Vec<(String, J)> = Vec::new();
        let names = bson_names(&f.ty, bson_of(f));
        let enum_values = self.enum_values(f);
        match names {
            Some(mut n) => {
                if f.nullable {
                    n.push("null".to_owned());
                }
                kv.push(("bsonType".to_owned(), type_value(n)));
            }
            None => {
                self.diagnostics.push(Diagnostic::new(
                    TYPE_RULE,
                    Severity::Info,
                    format!(
                        "{}: field `{path}` has no BSON type in the model; the validator leaves it unconstrained",
                        self.entity.name
                    ),
                ).with_target(f.id));
            }
        }
        if let Some(c) = &f.comment {
            kv.push(("description".to_owned(), J::str(c.clone())));
        }
        if let Some(values) = enum_values {
            let mut items: Vec<J> = values.into_iter().map(J::str).collect();
            if f.nullable {
                items.push(J::Lit(Value::Null));
            }
            kv.push(("enum".to_owned(), J::Arr(items)));
        }
        if let LogicalType::Text { max_len: Some(n) } = &f.ty {
            kv.push(("maxLength".to_owned(), J::Lit(Value::from(*n))));
        }
        let has_object = matches!(f.ty, LogicalType::Object)
            || matches!(&f.ty, LogicalType::Union { variants } if variants.contains(&LogicalType::Object));
        if has_object && !f.children.is_empty() {
            kv.extend(self.object_schema(&f.children, false, &format!("{path}.")));
        }
        if let LogicalType::Array { item } = &f.ty
            && let Some(items) = self.item_schema(f, item, path)
        {
            kv.push(("items".to_owned(), items));
        }
        J::Obj(kv)
    }
}

/// An `_id` the server creates itself needs no property.
fn is_default_id(f: &Field) -> bool {
    matches!(f.ty, LogicalType::Native) && bson_of(f) == Some("objectId")
}

fn collection_options(g: &mut Gen<'_>, e: &Entity) -> J {
    let ext = e
        .extensions
        .0
        .get("mongodb")
        .and_then(|x| x.data.as_object());
    let mut kv: Vec<(String, J)> = Vec::new();
    // Options of the collection itself (capped, time series, collation, ...) come first.
    if let Some(o) = ext
        .and_then(|m| m.get("options"))
        .and_then(Value::as_object)
    {
        let mut keys: Vec<&String> = o.keys().collect();
        keys.sort();
        for k in keys {
            if k != "validator" && k != "validationLevel" && k != "validationAction" {
                kv.push((k.clone(), J::from_value(&o[k])));
            }
        }
    }
    let inferred = {
        fn count(fields: &[Field]) -> usize {
            fields
                .iter()
                .map(|f| {
                    usize::from(f.meta.origin == databee_model::Origin::Inferred)
                        + count(&f.children)
                })
                .sum()
        }
        count(&e.fields)
    };
    if inferred > 0 {
        g.diagnostics.push(warn(
            INFERRED_RULE,
            format!(
                "{}: the validator is built from {inferred} field(s) inferred from a sample of documents, with the required fields the sample showed; check them before the collection receives other data",
                e.name
            ),
            e.id,
        ));
    }
    let mut schema = vec![("bsonType".to_owned(), J::str("object"))];
    schema.extend(g.object_schema(&e.fields, true, ""));
    let has_fields = e
        .fields
        .iter()
        .any(|f| !(f.name == "_id" && is_default_id(f)));
    if has_fields {
        kv.push((
            "validator".to_owned(),
            J::Obj(vec![("$jsonSchema".to_owned(), J::Obj(schema))]),
        ));
        for key in ["validation_level", "validation_action"] {
            if let Some(v) = ext.and_then(|m| m.get(key)).and_then(Value::as_str) {
                let name = if key == "validation_level" {
                    "validationLevel"
                } else {
                    "validationAction"
                };
                kv.push((name.to_owned(), J::str(v)));
            }
        }
    }
    // Keywords of a verbatim validator that the generated one does not state.
    if let Some(v) = ext
        .and_then(|m| m.get("validator"))
        .and_then(|v| v.get("$jsonSchema"))
        .and_then(Value::as_object)
    {
        const GENERATED: [&str; 4] = ["bsonType", "required", "properties", "description"];
        let extra = unsupported_keywords(v, &GENERATED, "");
        if !extra.is_empty() {
            g.diagnostics.push(warn(
                VALIDATOR_RULE,
                format!(
                    "{}: the validator of the pulled collection uses keywords the script does not generate: {}",
                    e.name,
                    extra.join(", ")
                ),
                e.id,
            ));
        }
    }
    J::Obj(kv)
}

fn unsupported_keywords(schema: &Map<String, Value>, known: &[&str], path: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for (k, v) in schema {
        match k.as_str() {
            "properties" => {
                if let Some(props) = v.as_object() {
                    for (name, p) in props {
                        if let Some(po) = p.as_object() {
                            let mut sub: Vec<String> = unsupported_keywords(
                                po,
                                &[
                                    "bsonType",
                                    "required",
                                    "properties",
                                    "description",
                                    "items",
                                    "enum",
                                    "maxLength",
                                ],
                                &format!("{path}{name}."),
                            );
                            out.extend(sub.drain(..));
                        }
                    }
                }
            }
            "items" => {
                if let Some(po) = v.as_object() {
                    out.extend(unsupported_keywords(
                        po,
                        &[
                            "bsonType",
                            "required",
                            "properties",
                            "description",
                            "items",
                            "enum",
                            "maxLength",
                        ],
                        path,
                    ));
                }
            }
            k if known.contains(&k) => {}
            other => {
                out.insert(format!("{path}{other}"));
            }
        }
    }
    out.into_iter().collect()
}

fn field_paths(fields: &[Field]) -> std::collections::BTreeMap<Id, String> {
    fn walk(fields: &[Field], prefix: &str, out: &mut std::collections::BTreeMap<Id, String>) {
        for f in fields {
            let p = if prefix.is_empty() {
                f.name.clone()
            } else {
                format!("{prefix}.{}", f.name)
            };
            out.insert(f.id, p.clone());
            walk(&f.children, &p, out);
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(fields, "", &mut out);
    out
}

fn index_plan(
    g: &mut Gen<'_>,
    e: &Entity,
    ix: &Index,
    paths: &std::collections::BTreeMap<Id, String>,
) -> Option<IndexPlan> {
    let ext = ix
        .extensions
        .0
        .get("mongodb")
        .and_then(|x| x.data.as_object());
    let skip = |g: &mut Gen<'_>, why: &str| {
        g.diagnostics.push(warn(
            INDEX_RULE,
            format!("{}: index `{}` is not created: {why}", e.name, ix.name),
            ix.id,
        ));
    };
    // Keys: as pulled, else from the parts.
    let mut keys: Vec<(String, Value)> = Vec::new();
    if let Some(list) = ext.and_then(|m| m.get("keys")).and_then(Value::as_array) {
        for k in list {
            let (Some(path), Some(dir)) = (k.get(0).and_then(Value::as_str), k.get(1)) else {
                skip(g, "its key list is malformed");
                return None;
            };
            keys.push((path.to_owned(), dir.clone()));
        }
    }
    let kind = ext
        .and_then(|m| m.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("standard");
    let derived = keys.is_empty() || (keys.len() != ix.parts.len() && kind == "standard");
    if derived {
        keys.clear();
        let desc: Vec<bool> = ext
            .and_then(|m| m.get("desc"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|d| d.as_bool() == Some(true)).collect())
            .unwrap_or_default();
        for (i, p) in ix.parts.iter().enumerate() {
            match p {
                IndexPart::Field(id) => match paths.get(id) {
                    Some(path) => {
                        let dir: Value = match kind {
                            "hashed" => "hashed".into(),
                            "text" => "text".into(),
                            _ if desc.get(i) == Some(&true) => (-1).into(),
                            _ => 1.into(),
                        };
                        keys.push((path.clone(), dir));
                    }
                    None => {
                        skip(g, "one of its fields is not in the collection");
                        return None;
                    }
                },
                IndexPart::Expr(_) => {
                    skip(g, "MongoDB indexes fields, not expressions");
                    return None;
                }
            }
        }
    }
    if keys.is_empty() {
        skip(g, "it has no fields");
        return None;
    }
    let mut kv: Vec<(String, J)> = vec![("name".to_owned(), J::str(ix.name.clone()))];
    if ix.unique {
        kv.push(("unique".to_owned(), J::Lit(true.into())));
    }
    if ext.and_then(|m| m.get("sparse")).and_then(Value::as_bool) == Some(true) {
        kv.push(("sparse".to_owned(), J::Lit(true.into())));
    }
    if let Some(t) = ext.and_then(|m| m.get("ttl_seconds")) {
        kv.push(("expireAfterSeconds".to_owned(), J::from_value(t)));
    }
    if let Some(p) = &ix.predicate {
        match serde_json::from_str::<Value>(p.canonical.as_deref().unwrap_or(&p.source)) {
            Ok(v) => kv.push(("partialFilterExpression".to_owned(), J::from_value(&v))),
            Err(_) => {
                skip(g, "its partial filter is not a JSON document");
                return None;
            }
        }
    }
    if ext.and_then(|m| m.get("hidden")).and_then(Value::as_bool) == Some(true) {
        kv.push(("hidden".to_owned(), J::Lit(true.into())));
    }
    if let Some(c) = ext.and_then(|m| m.get("collation")) {
        kv.push(("collation".to_owned(), J::from_value(c)));
    }
    if let Some(t) = ext.and_then(|m| m.get("text")).and_then(Value::as_object) {
        if let Some(w) = t.get("weights") {
            kv.push(("weights".to_owned(), J::from_value(w)));
        }
        if let Some(l) = t.get("default_language") {
            kv.push(("default_language".to_owned(), J::from_value(l)));
        }
        if let Some(l) = t.get("language_override") {
            kv.push(("language_override".to_owned(), J::from_value(l)));
        }
    }
    if let Some(o) = ext
        .and_then(|m| m.get("options"))
        .and_then(Value::as_object)
    {
        let mut names: Vec<&String> = o.keys().collect();
        names.sort();
        for k in names {
            if !kv.iter().any(|(n, _)| n == k) {
                kv.push((k.clone(), J::from_value(&o[k])));
            }
        }
    }
    Some(IndexPlan {
        keys,
        options: J::Obj(kv),
    })
}

/// The commands of the script as data.
pub fn script_plan(
    project: &Project,
) -> Result<(Vec<NamespacePlan>, Vec<Diagnostic>), Vec<Diagnostic>> {
    if project.dialect != Dialect::Mongodb {
        return Err(vec![Diagnostic::error(
            "DB-DDL-010",
            format!(
                "a {} project has tables, not collections: transform it into a MongoDB model first (`databee transform --to mongodb`)",
                project.dialect
            ),
        )]);
    }
    let mut diagnostics = Vec::new();
    let mut spaces: Vec<NamespacePlan> = Vec::new();
    let mut namespaces: Vec<&databee_model::Namespace> = project.namespaces.iter().collect();
    namespaces.sort_by(|a, b| a.name.cmp(&b.name));
    for ns in namespaces {
        let mut entities: Vec<&Entity> = project
            .entities
            .iter()
            .filter(|e| e.namespace == ns.id && e.kind == EntityKind::Collection)
            .collect();
        entities.sort_by(|a, b| a.name.cmp(&b.name));
        let mut collections = Vec::new();
        for e in entities {
            let mut g = Gen {
                project,
                diagnostics: Vec::new(),
                entity: e,
            };
            let options = collection_options(&mut g, e);
            let paths = field_paths(&e.fields);
            let mut ixs: Vec<&Index> = e.indexes.iter().collect();
            ixs.sort_by(|a, b| a.name.cmp(&b.name));
            let mut indexes = Vec::new();
            for ix in ixs {
                if let Some(p) = index_plan(&mut g, e, ix, &paths) {
                    indexes.push(p);
                }
            }
            diagnostics.extend(g.diagnostics);
            collections.push(CollectionPlan {
                name: e.name.clone(),
                options,
                indexes,
            });
        }
        spaces.push(NamespacePlan {
            database: ns.name.clone(),
            collections,
        });
    }
    Ok((spaces, diagnostics))
}

/// One command of the script as the server takes it (`create`, `createIndexes`).
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Create {
        database: String,
        collection: String,
        /// `validator`, `capped`, ...
        options: Value,
    },
    CreateIndex {
        database: String,
        collection: String,
        /// Field and direction in order; the order of a compound index.
        keys: Vec<(String, Value)>,
        /// `name`, `unique`, ...
        options: Value,
    },
}

/// The commands of the script, for running it through a driver.
pub fn script_commands(spaces: &[NamespacePlan]) -> Vec<Command> {
    let mut out = Vec::new();
    for ns in spaces {
        for c in &ns.collections {
            out.push(Command::Create {
                database: ns.database.clone(),
                collection: c.name.clone(),
                options: c.options.to_value(),
            });
            for ix in &c.indexes {
                out.push(Command::CreateIndex {
                    database: ns.database.clone(),
                    collection: c.name.clone(),
                    keys: ix.keys.clone(),
                    options: ix.options.to_value(),
                });
            }
        }
    }
    out
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s).expect("string")
}

/// The `mongosh` script. Statements are `db = db.getSiblingDB(…)`, `db.createCollection(…)`
/// and `db.getCollection(…).createIndex(…)`.
pub fn emit_script(project: &Project) -> Result<DdlArtifact, Vec<Diagnostic>> {
    let (spaces, diagnostics) = script_plan(project)?;
    let mut statements = Vec::new();
    let ids: std::collections::BTreeMap<(&str, &str), Id> = project
        .entities
        .iter()
        .filter_map(|e| {
            project
                .namespaces
                .iter()
                .find(|n| n.id == e.namespace)
                .map(|n| ((n.name.as_str(), e.name.as_str()), e.id))
        })
        .collect();
    for ns in &spaces {
        if ns.collections.is_empty() {
            continue;
        }
        statements.push(Statement {
            sql: format!("db = db.getSiblingDB({})", js_string(&ns.database)),
            object: project
                .namespaces
                .iter()
                .find(|n| n.name == ns.database)
                .map(|n| n.id),
        });
        for c in &ns.collections {
            let object = ids.get(&(ns.database.as_str(), c.name.as_str())).copied();
            statements.push(Statement {
                sql: format!(
                    "db.createCollection({}, {})",
                    js_string(&c.name),
                    c.options.render(0)
                ),
                object,
            });
            for ix in &c.indexes {
                let keys = J::Obj(
                    ix.keys
                        .iter()
                        .map(|(k, v)| (k.clone(), J::Lit(v.clone())))
                        .collect(),
                );
                statements.push(Statement {
                    sql: format!(
                        "db.getCollection({}).createIndex({}, {})",
                        js_string(&c.name),
                        keys.render(0),
                        ix.options.render(0)
                    ),
                    object,
                });
            }
        }
    }
    Ok(DdlArtifact {
        statements,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_renders_with_a_fixed_layout() {
        let j = J::Obj(vec![
            ("b".into(), J::Arr(vec![J::str("x"), J::str("y")])),
            ("a".into(), J::Obj(vec![])),
            (
                "c".into(),
                J::Arr(vec![J::Obj(vec![("k".into(), J::Lit(1.into()))])]),
            ),
        ]);
        assert_eq!(
            j.render(0),
            "{\n  \"b\": [\"x\", \"y\"],\n  \"a\": {},\n  \"c\": [\n    {\n      \"k\": 1\n    }\n  ]\n}"
        );
    }

    #[test]
    fn from_value_sorts_the_keys() {
        let v: Value = serde_json::from_str(r#"{"z":1,"a":{"y":2,"b":3}}"#).unwrap();
        assert_eq!(
            J::from_value(&v).render(0),
            "{\n  \"a\": {\n    \"b\": 3,\n    \"y\": 2\n  },\n  \"z\": 1\n}"
        );
    }

    #[test]
    fn type_lists_are_sorted_and_single_types_are_strings() {
        assert_eq!(type_value(vec!["int".into()]).render(0), "\"int\"");
        assert_eq!(
            type_value(vec!["string".into(), "int".into(), "null".into()]).render(0),
            "[\"int\", \"null\", \"string\"]"
        );
    }
}
