//! Assembles the model from what the live layer read: collections with their options,
//! validators, indexes and sampled structure, and the reference probes.

use std::collections::BTreeMap;

use databee_adapter::{CatalogRef, CatalogRefs, Introspection};
use databee_model::{
    Diagnostic, Entity, EntityKind, Field, ForeignKey, Id, IdGen, Key, Meta, Namespace, Origin,
    Project, Severity,
};
use serde_json::{Map, Value, json};

use crate::fields::{Cx, build_top, find_path};
use crate::indexes::{IndexSpec, build_index};
use crate::stats::ObjStats;
use crate::validator::{self, DeclField};
use crate::{GAP_RULE, SAMPLE_RULE, SampleMode, extensions};

/// A field becomes an inferred reference to a collection if at least this share of its
/// distinct `ObjectId` values is the `_id` of a document there.
pub const MIN_REFERENCE_HIT_RATIO: f64 = 0.8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CollectionKind {
    Collection,
    Timeseries,
}

impl CollectionKind {
    fn as_str(&self) -> &'static str {
        match self {
            CollectionKind::Collection => "collection",
            CollectionKind::Timeseries => "timeseries",
        }
    }
}

/// What the sample of one collection amounts to.
#[derive(Clone, Debug)]
pub struct Sample {
    pub requested: usize,
    pub mode: SampleMode,
    /// Documents read.
    pub sampled: u64,
    /// The sample is the whole collection.
    pub whole: bool,
    pub stats: ObjStats,
}

#[derive(Clone, Debug)]
pub struct CollectionInput {
    pub name: String,
    pub kind: CollectionKind,
    /// Creation options: `capped`, `size`, `max`, `collation`, `timeseries`, ...
    pub options: Map<String, Value>,
    pub validator: Option<Value>,
    pub validation_level: Option<String>,
    pub validation_action: Option<String>,
    pub indexes: Vec<IndexSpec>,
    pub sample: Sample,
    pub sharded: bool,
}

#[derive(Clone, Debug)]
pub struct DatabaseInput {
    pub name: String,
    pub collections: Vec<CollectionInput>,
    /// Views, which are not captured.
    pub views: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ServerInfo {
    pub version: String,
    /// `standalone`, `replica_set` or `sharded`.
    pub topology: String,
}

/// How many of the distinct `ObjectId` values of a field are the `_id` of a document in
/// `target` (`db.collection`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceHits {
    pub target: String,
    pub hits: usize,
    pub probed: usize,
}

/// Probe results by (`db.collection`, field path).
pub type References = BTreeMap<(String, String), Vec<ReferenceHits>>;

fn gap(rule: &str, severity: Severity, message: String, target: Id) -> Diagnostic {
    Diagnostic::new(rule, severity, message).with_target(target)
}

fn round3(x: f64) -> f32 {
    ((x * 1000.0).round() / 1000.0) as f32
}

pub fn build(
    name: &str,
    server: &ServerInfo,
    databases: &[DatabaseInput],
    references: &References,
    ids: &mut dyn IdGen,
) -> Introspection {
    let mut project = Project::new(name);
    project.dialect = databee_model::Dialect::Mongodb;
    let mut info = Map::new();
    info.insert("version".into(), json!(server.version));
    info.insert("topology".into(), json!(server.topology));
    project.extensions = extensions(info);

    let mut diagnostics = Vec::new();
    let mut refs = CatalogRefs::new();
    let mut entity_ids: BTreeMap<String, (Id, Id)> = BTreeMap::new();

    let mut databases: Vec<&DatabaseInput> = databases.iter().collect();
    databases.sort_by(|a, b| a.name.cmp(&b.name));
    for db in databases {
        let ns_id = ids.next_id();
        refs.insert(
            ns_id,
            CatalogRef {
                oid: 0,
                qualified_name: db.name.clone(),
                attnum: None,
            },
        );
        project.namespaces.push(Namespace {
            id: ns_id,
            name: db.name.clone(),
            comment: None,
            extensions: Default::default(),
        });
        for view in &db.views {
            diagnostics.push(gap(
                GAP_RULE,
                Severity::Warning,
                format!("view {}.{view} is not captured", db.name),
                ns_id,
            ));
        }
        let mut collections: Vec<&CollectionInput> = db.collections.iter().collect();
        collections.sort_by(|a, b| a.name.cmp(&b.name));
        for c in collections {
            let qualified = format!("{}.{}", db.name, c.name);
            let entity = build_entity(ns_id, &qualified, c, ids, &mut diagnostics);
            refs.insert(
                entity.id,
                CatalogRef {
                    oid: 0,
                    qualified_name: qualified.clone(),
                    attnum: None,
                },
            );
            let id_field = entity.fields[0].id;
            entity_ids.insert(qualified, (entity.id, id_field));
            project.entities.push(entity);
        }
    }

    // Inferred references.
    for ((source, path), hits) in references {
        let Some(best) = best_target(hits) else {
            continue;
        };
        let (Some((_, _)), Some((target_entity, target_id))) = (
            entity_ids.get(source),
            entity_ids.get(&best.target).copied(),
        ) else {
            continue;
        };
        let Some(owner) = project
            .entities
            .iter_mut()
            .find(|e| entity_ids.get(source).is_some_and(|(id, _)| *id == e.id))
        else {
            continue;
        };
        let Some(field_id) = find_path(&owner.fields, path).map(|f| f.id) else {
            continue;
        };
        let ratio = best.hits as f64 / best.probed as f64;
        let rationale = format!(
            "{} of {} distinct ObjectId values ({:.1} %) are the _id of a document in {}",
            best.hits,
            best.probed,
            ratio * 100.0,
            best.target
        );
        let mut data = Map::new();
        data.insert("kind".into(), json!("reference"));
        data.insert("target".into(), json!(best.target));
        data.insert("hits".into(), json!(best.hits));
        data.insert("distinct".into(), json!(best.probed));
        data.insert("rationale".into(), json!(rationale));
        let collection = source.split_once('.').map_or(source.as_str(), |(_, c)| c);
        owner.foreign_keys.push(ForeignKey {
            id: ids.next_id(),
            name: format!("ref_{collection}_{}", path.replace('.', "_")),
            name_generated: true,
            fields: vec![field_id],
            target_entity,
            target_fields: vec![target_id],
            on_delete: Default::default(),
            on_update: Default::default(),
            meta: Meta {
                origin: Origin::Inferred,
                confidence: Some(round3(ratio)),
            },
            extensions: extensions(data),
        });
    }

    project.canonicalize();
    Introspection {
        project,
        diagnostics,
        catalog_refs: refs,
        external_foreign_keys: Vec::new(),
    }
}

/// The target with the highest hit ratio at or above the threshold.
fn best_target(hits: &[ReferenceHits]) -> Option<&ReferenceHits> {
    hits.iter()
        .filter(|h| {
            h.probed > 0 && h.hits > 0 && h.hits as f64 / h.probed as f64 >= MIN_REFERENCE_HIT_RATIO
        })
        .max_by(|a, b| {
            let ra = a.hits as f64 / a.probed as f64;
            let rb = b.hits as f64 / b.probed as f64;
            ra.partial_cmp(&rb)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.hits.cmp(&b.hits))
                .then(b.target.cmp(&a.target))
        })
}

fn build_entity(
    ns_id: Id,
    qualified: &str,
    c: &CollectionInput,
    ids: &mut dyn IdGen,
    diagnostics: &mut Vec<Diagnostic>,
) -> Entity {
    let entity_id = ids.next_id();

    let declared = c.validator.as_ref().and_then(validator::parse);
    if let (Some(v), None) = (&c.validator, &declared)
        && v.as_object().is_some_and(|o| !o.is_empty())
    {
        diagnostics.push(gap(
                GAP_RULE,
                Severity::Warning,
                format!(
                    "validator of {qualified} is not a $jsonSchema; it is kept verbatim and no fields are derived from it"
                ),
                entity_id,
            ));
    }
    if let Some(d) = &declared
        && !d.uninterpreted.is_empty()
    {
        diagnostics.push(gap(
            GAP_RULE,
            Severity::Warning,
            format!(
                "validator of {qualified} uses {} (not interpreted; kept verbatim)",
                d.uninterpreted.join(", ")
            ),
            entity_id,
        ));
    }
    if c.sharded {
        diagnostics.push(gap(
            GAP_RULE,
            Severity::Warning,
            format!("collection {qualified} is sharded; the shard key and the chunk distribution are not captured"),
            entity_id,
        ));
    }
    if !c.sample.whole {
        diagnostics.push(gap(
            SAMPLE_RULE,
            Severity::Info,
            format!(
                "{qualified}: fields were inferred from a sample of {} documents ({}), not from the whole collection",
                c.sample.sampled,
                c.sample.mode.as_str()
            ),
            entity_id,
        ));
    }

    let decl_fields: &[DeclField] = declared.as_ref().map_or(&[], |d| &d.fields);
    let fields: Vec<Field> = {
        let mut cx = Cx {
            ids,
            diagnostics,
            whole: c.sample.whole,
            entity: qualified.to_owned(),
            entity_id,
        };
        build_top(&mut cx, decl_fields, &c.sample.stats)
    };
    let id_field = fields[0].id;
    let indexes = c
        .indexes
        .iter()
        .filter(|i| i.name != "_id_")
        .map(|i| build_index(i, &fields, ids))
        .collect();

    let mut data = Map::new();
    data.insert("collection_type".into(), json!(c.kind.as_str()));
    if !c.options.is_empty() {
        data.insert("options".into(), Value::Object(c.options.clone()));
    }
    if let Some(v) = &c.validator {
        data.insert("validator".into(), v.clone());
    }
    if let Some(v) = &c.validation_level {
        data.insert("validation_level".into(), json!(v));
    }
    if let Some(v) = &c.validation_action {
        data.insert("validation_action".into(), json!(v));
    }
    data.insert(
        "sample".into(),
        json!({
            "mode": c.sample.mode.as_str(),
            "requested": c.sample.requested,
            "sampled": c.sample.sampled,
            "whole_collection": c.sample.whole,
        }),
    );

    Entity {
        id: entity_id,
        namespace: ns_id,
        name: c.name.clone(),
        kind: EntityKind::Collection,
        comment: None,
        fields,
        primary_key: Some(Key {
            id: ids.next_id(),
            name: None,
            name_generated: false,
            fields: vec![id_field],
            extensions: Default::default(),
        }),
        unique_keys: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        indexes,
        meta: Meta::default(),
        extensions: extensions(data),
    }
}
