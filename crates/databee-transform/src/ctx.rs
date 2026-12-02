//! Shared state of a transformation: where an object is, which decision applies, the
//! conversions found so far.

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{
    Decisions, Dialect, Entity, EntityPaths, Expr, Extension, Extensions, Field, Id, Mapping,
    Project,
};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::report::{self, Class, Conversion, Report};
use crate::rules::ValueRule;
use crate::{DataPlan, Transformed};

/// The value rules of one column.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ColumnRules {
    pub entity: Id,
    pub field: Id,
    /// `namespace.table` and column name in the source.
    pub table: String,
    pub column: String,
    pub rules: Vec<ValueRule>,
}

/// An identity column whose sequence the transfer sets to the maximum value of the column.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SequenceSync {
    pub entity: Id,
    pub field: Id,
    pub table: String,
    pub column: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IdMapEntry {
    /// `None` for an object created by the transformation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Id>,
    /// `None` for a source object that is not in the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Id>,
    pub kind: &'static str,
    pub name: String,
}

pub(crate) fn derive_id(from: Id, what: &str) -> Id {
    let mut h = Sha256::new();
    h.update(from.to_string().as_bytes());
    h.update(b"/");
    h.update(what.as_bytes());
    let digest = h.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Id::from_ulid(ulid::Ulid::from(u128::from_be_bytes(bytes)))
}

/// Where a conversion happens.
#[derive(Clone, Debug, Default)]
pub(crate) struct At {
    pub object: String,
    pub file: Option<String>,
    pub json_path: Option<String>,
    pub id: Option<Id>,
}

impl At {
    pub fn aspect(&self, aspect: &str) -> At {
        At {
            object: format!("{}#{aspect}", self.object),
            ..self.clone()
        }
    }
}

pub(crate) struct Ctx<'a> {
    pub src: &'a Project,
    pub source: Dialect,
    pub target: Dialect,
    pub mapping: &'a Mapping,
    ns: BTreeMap<Id, &'a str>,
    paths: EntityPaths,
    pub out: Vec<Conversion>,
    pub rules: Vec<ColumnRules>,
    pub sequences: Vec<SequenceSync>,
    /// PostgreSQL extensions the target needs.
    pub pg_extensions: BTreeSet<String>,
    /// Non-deterministic collations the target needs: name to locale.
    pub pg_collations: BTreeMap<String, String>,
    pub used_columns: BTreeSet<String>,
    pub used_expressions: BTreeSet<String>,
    /// SQL Server: lower-case names of the text and `bit` columns of the table being converted.
    pub text_columns: BTreeSet<String>,
    pub bool_columns: BTreeSet<String>,
}

impl<'a> Ctx<'a> {
    pub fn new(src: &'a Project, target: Dialect, mapping: &'a Mapping) -> Ctx<'a> {
        Ctx {
            src,
            source: src.dialect,
            target,
            mapping,
            ns: src
                .namespaces
                .iter()
                .map(|n| (n.id, n.name.as_str()))
                .collect(),
            paths: EntityPaths::new(src),
            out: Vec::new(),
            rules: Vec::new(),
            sequences: Vec::new(),
            pg_extensions: BTreeSet::new(),
            pg_collations: BTreeMap::new(),
            used_columns: BTreeSet::new(),
            used_expressions: BTreeSet::new(),
            text_columns: BTreeSet::new(),
            bool_columns: BTreeSet::new(),
        }
    }

    pub fn ns_name(&self, id: Id) -> &'a str {
        self.ns.get(&id).copied().unwrap_or("")
    }

    pub fn table_name(&self, e: &Entity) -> String {
        format!("{}.{}", self.ns_name(e.namespace), e.name)
    }

    pub fn at_table(&self, e: &Entity) -> At {
        At {
            object: self.table_name(e),
            file: self.paths.get(e.id).map(str::to_owned),
            json_path: None,
            id: Some(e.id),
        }
    }

    fn at_child(&self, e: &Entity, name: &str, list: &str, i: usize, id: Id) -> At {
        At {
            object: format!("{}.{name}", self.table_name(e)),
            file: self.paths.get(e.id).map(str::to_owned),
            json_path: Some(format!("/{list}/{i}")),
            id: Some(id),
        }
    }

    pub fn at_field(&self, e: &Entity, i: usize) -> At {
        let f = &e.fields[i];
        self.at_child(e, &f.name, "fields", i, f.id)
    }

    pub fn at_unique(&self, e: &Entity, i: usize) -> At {
        let k = &e.unique_keys[i];
        self.at_child(
            e,
            k.name.as_deref().unwrap_or("unique"),
            "unique_keys",
            i,
            k.id,
        )
    }

    pub fn at_foreign_key(&self, e: &Entity, i: usize) -> At {
        let k = &e.foreign_keys[i];
        self.at_child(e, &k.name, "foreign_keys", i, k.id)
    }

    pub fn at_check(&self, e: &Entity, i: usize) -> At {
        let k = &e.checks[i];
        self.at_child(e, &k.name, "checks", i, k.id)
    }

    pub fn at_index(&self, e: &Entity, i: usize) -> At {
        let k = &e.indexes[i];
        self.at_child(e, &k.name, "indexes", i, k.id)
    }

    /// Adds a conversion and returns it for further settings.
    pub fn note(
        &mut self,
        code: &'static str,
        class: Class,
        at: &At,
        message: impl Into<String>,
    ) -> &mut Conversion {
        self.out.push(Conversion {
            code,
            class,
            object: at.object.clone(),
            message: message.into(),
            file: at.file.clone(),
            json_path: at.json_path.clone(),
            target: at.id,
            decision: None,
            options: Vec::new(),
            original: None,
            recommendation: None,
        });
        self.out.last_mut().expect("just pushed")
    }

    /// The value of a decision for a column (its entry, else the defaults).
    pub fn decide<T>(
        &mut self,
        ns: &str,
        table: &str,
        column: &str,
        pick: impl Fn(&Decisions) -> Option<T>,
    ) -> Option<T> {
        for key in [
            format!("{ns}.{table}.{column}"),
            format!("{table}.{column}"),
        ] {
            if let Some(d) = self.mapping.columns.get(&key) {
                self.used_columns.insert(key);
                if let Some(v) = pick(d) {
                    return Some(v);
                }
            }
        }
        pick(&self.mapping.defaults)
    }

    /// The decision for the column of `e` at index `fi`.
    pub fn decide_field<T>(
        &mut self,
        e: &Entity,
        f: &Field,
        pick: impl Fn(&Decisions) -> Option<T>,
    ) -> Option<T> {
        let ns = self.ns_name(e.namespace);
        self.decide(ns, &e.name, &f.name, pick)
    }

    pub fn rules_for(&mut self, e: &Entity, f: &Field, rules: Vec<ValueRule>) {
        if rules.is_empty() {
            return;
        }
        self.rules.push(ColumnRules {
            entity: e.id,
            field: f.id,
            table: self.table_name(e),
            column: f.name.clone(),
            rules,
        });
    }

    /// A hand-written expression for the conversion at `at`.
    pub fn expression_decision(
        &mut self,
        at: &At,
    ) -> Option<&'a databee_model::ExpressionDecision> {
        let d = self.mapping.expressions.get(&at.object)?;
        self.used_expressions.insert(at.object.clone());
        Some(d)
    }

    /// Entries of the mapping that matched nothing.
    pub fn unused_mapping(&mut self) {
        let columns: Vec<String> = self
            .mapping
            .columns
            .keys()
            .filter(|k| !self.used_columns.contains(*k))
            .cloned()
            .collect();
        for key in columns {
            let at = At {
                object: format!("mappings: columns.{key}"),
                ..At::default()
            };
            self.note(
                report::MAPPING,
                Class::Unsupported,
                &at,
                "the entry matches no column of the source model and is ignored",
            );
        }
        let exprs: Vec<String> = self
            .mapping
            .expressions
            .keys()
            .filter(|k| !self.used_expressions.contains(*k))
            .cloned()
            .collect();
        for key in exprs {
            let at = At {
                object: format!("mappings: expressions.{key}"),
                ..At::default()
            };
            self.note(
                report::MAPPING,
                Class::Unsupported,
                &at,
                "the entry matches no expression that needs a decision and is ignored",
            );
        }
    }
}

/// The data of the extension `dialect` of an object; empty if there is none.
pub(crate) fn ext_data(ext: &Extensions, dialect: Dialect) -> Map<String, Value> {
    ext.0
        .get(dialect.as_str())
        .and_then(|e| e.data.as_object())
        .cloned()
        .unwrap_or_default()
}

/// An `Extensions` with `data` as the extension of `dialect`; empty if `data` is.
pub(crate) fn ext_of(dialect: Dialect, data: Map<String, Value>) -> Extensions {
    let mut map = BTreeMap::new();
    if !data.is_empty() {
        map.insert(
            dialect.as_str().to_owned(),
            Extension {
                version: 1,
                data: Value::Object(data),
            },
        );
    }
    Extensions(map)
}

pub(crate) fn expr_text(e: &Expr) -> &str {
    e.canonical.as_deref().unwrap_or(&e.source)
}

pub(crate) fn quote_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Source and target are the same dialect: nothing to transform.
pub(crate) fn same_dialect(source: &Project, target: Dialect) -> Transformed {
    let conversion = Conversion {
        code: report::SAME_DIALECT,
        class: Class::Unsupported,
        object: source.name.clone(),
        message: format!("the model is already a {target} model"),
        file: None,
        json_path: None,
        target: None,
        decision: None,
        options: Vec::new(),
        original: None,
        recommendation: None,
    };
    Transformed {
        project: source.clone(),
        report: Report::new(source.dialect, target, vec![conversion]),
        data: DataPlan::default(),
    }
}

/// A transformation between a document model and a relational one needs decisions the
/// mapping does not know yet: nothing is derived, and the report says so.
pub(crate) fn document_model(source: &Project, target: Dialect) -> Transformed {
    let conversion = Conversion {
        code: report::UNSUPPORTED,
        class: Class::Unsupported,
        object: source.name.clone(),
        message: format!(
            "transforming a {} model into a {target} model is not available: nested fields, unions and arrays need explicit decisions",
            source.dialect
        ),
        file: None,
        json_path: None,
        target: None,
        decision: None,
        options: Vec::new(),
        original: None,
        recommendation: None,
    };
    Transformed {
        project: source.clone(),
        report: Report::new(source.dialect, target, vec![conversion]),
        data: DataPlan::default(),
    }
}

/// Every object of the project with its ID, kind and qualified name.
fn objects(p: &Project) -> Vec<(Id, &'static str, String)> {
    let mut out = Vec::new();
    let ns: BTreeMap<Id, &str> = p
        .namespaces
        .iter()
        .map(|n| (n.id, n.name.as_str()))
        .collect();
    let name = |id: Id| ns.get(&id).copied().unwrap_or("");
    for n in &p.namespaces {
        out.push((n.id, "namespace", n.name.clone()));
    }
    for t in &p.types {
        out.push((t.id, "type", format!("{}.{}", name(t.namespace), t.name)));
    }
    fn fields(out: &mut Vec<(Id, &'static str, String)>, prefix: &str, list: &[Field]) {
        for f in list {
            let path = format!("{prefix}.{}", f.name);
            out.push((f.id, "field", path.clone()));
            fields(out, &path, &f.children);
        }
    }
    for e in &p.entities {
        let t = format!("{}.{}", name(e.namespace), e.name);
        out.push((e.id, "entity", t.clone()));
        fields(&mut out, &t, &e.fields);
        for k in e.primary_key.iter().chain(&e.unique_keys) {
            out.push((
                k.id,
                "key",
                format!("{t}.{}", k.name.as_deref().unwrap_or("key")),
            ));
        }
        for k in &e.foreign_keys {
            out.push((k.id, "foreign_key", format!("{t}.{}", k.name)));
        }
        for k in &e.checks {
            out.push((k.id, "check", format!("{t}.{}", k.name)));
        }
        for k in &e.indexes {
            out.push((k.id, "index", format!("{t}.{}", k.name)));
        }
    }
    out
}

/// Maps the IDs of the source to those of the target.
pub(crate) fn id_map(src: &Project, tgt: &Project) -> Vec<IdMapEntry> {
    let source = objects(src);
    let target = objects(tgt);
    let target_ids: BTreeSet<Id> = target.iter().map(|o| o.0).collect();
    let source_ids: BTreeSet<Id> = source.iter().map(|o| o.0).collect();
    let mut out: Vec<IdMapEntry> = source
        .iter()
        .map(|(id, kind, name)| IdMapEntry {
            source: Some(*id),
            target: target_ids.contains(id).then_some(*id),
            kind,
            name: name.clone(),
        })
        .collect();
    out.extend(
        target
            .iter()
            .filter(|(id, _, _)| !source_ids.contains(id))
            .map(|(id, kind, name)| IdMapEntry {
                source: None,
                target: Some(*id),
                kind,
                name: name.clone(),
            }),
    );
    out.sort_by(|a, b| (a.source.or(a.target), a.kind).cmp(&(b.source.or(b.target), b.kind)));
    out
}
