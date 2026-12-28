//! `schema_get`: the model as structured data for agents and tools.

use std::collections::BTreeMap;
use std::path::Path;

use databee_model::{
    Diagnostic, Dialect, EntityKind, Field, Id, IndexPart, LogicalType, Meta, Project, RefAction,
    TypeKind,
};
use serde::Serialize;

use crate::CoreError;
use crate::changeset::{RevisionReport, revision};
use crate::ops::open_existing;

#[derive(Clone, Debug, Serialize)]
pub struct SchemaView {
    pub project: String,
    pub dialect: Dialect,
    pub revision: String,
    pub namespaces: Vec<NamespaceView>,
    pub types: Vec<TypeView>,
    pub entities: Vec<EntityView>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NamespaceView {
    pub id: Id,
    pub name: String,
    pub comment: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TypeView {
    pub id: Id,
    pub name: String,
    pub qualified_name: String,
    pub kind: &'static str,
    /// Enum values.
    pub values: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EntityView {
    pub id: Id,
    pub name: String,
    pub qualified_name: String,
    pub kind: &'static str,
    pub comment: Option<String>,
    pub fields: Vec<FieldView>,
    pub primary_key: Option<KeyView>,
    pub unique_keys: Vec<KeyView>,
    pub foreign_keys: Vec<ForeignKeyView>,
    pub checks: Vec<CheckView>,
    pub indexes: Vec<IndexView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FieldView {
    pub id: Id,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: LogicalType,
    /// The type as the diagrams spell it (`bigint`, `numeric(10,2)`, `varchar(254)`); for a
    /// MongoDB type without such a spelling, its BSON name (`objectId`, `double|int`).
    pub type_text: String,
    pub nullable: bool,
    /// The field may be absent from a document (MongoDB), as opposed to holding `null`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// The values are personal or confidential; data exports warn when they are not masked.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sensitive: bool,
    pub default: Option<String>,
    pub comment: Option<String>,
    /// Nested fields of object types.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<FieldView>,
}

/// Keys, foreign keys and index parts name a nested field by its dotted path (`items.product_id`).
#[derive(Clone, Debug, Serialize)]
pub struct KeyView {
    pub id: Id,
    pub name: Option<String>,
    pub fields: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ForeignKeyView {
    pub id: Id,
    pub name: String,
    pub fields: Vec<String>,
    pub target_entity: String,
    pub target_fields: Vec<String>,
    pub on_delete: RefAction,
    pub on_update: RefAction,
    /// Cardinality at the child (`0..1`, `0..n`) and at the parent (`1`, `0..1`), as drawn.
    pub child_cardinality: &'static str,
    pub parent_cardinality: &'static str,
    /// `inferred` with a confidence for a reference found in data; never enforced.
    #[serde(skip_serializing_if = "Meta::is_default")]
    pub meta: Meta,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckView {
    pub id: Id,
    pub name: String,
    pub expr: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct IndexView {
    pub id: Id,
    pub name: String,
    pub unique: bool,
    /// Field names, or the expression as written.
    pub parts: Vec<String>,
    pub predicate: Option<String>,
}

fn field_view(f: &Field, type_texts: &BTreeMap<Id, String>) -> FieldView {
    FieldView {
        id: f.id,
        name: f.name.clone(),
        ty: f.ty.clone(),
        type_text: type_texts.get(&f.id).cloned().unwrap_or_default(),
        nullable: f.nullable,
        optional: f.optional,
        sensitive: f.sensitive,
        default: f.default.as_ref().map(|d| d.source.clone()),
        comment: f.comment.clone(),
        children: f
            .children
            .iter()
            .map(|c| field_view(c, type_texts))
            .collect(),
    }
}

/// The dotted path of every field below `fields`, by ID.
fn field_paths(fields: &[Field], prefix: &str, out: &mut BTreeMap<Id, String>) {
    for f in fields {
        let path = format!("{prefix}{}", f.name);
        field_paths(&f.children, &format!("{path}."), out);
        out.insert(f.id, path);
    }
}

fn view(project: &Project, revision: String, diagnostics: Vec<Diagnostic>) -> SchemaView {
    let ns_name = |id: Id| {
        project
            .namespaces
            .iter()
            .find(|n| n.id == id)
            .map_or_else(|| "?".to_owned(), |n| n.name.clone())
    };
    let entity_name = |id: Id| {
        project.entities.iter().find(|e| e.id == id).map_or_else(
            || "?".to_owned(),
            |e| format!("{}.{}", ns_name(e.namespace), e.name),
        )
    };
    let mut p = project.clone();
    p.canonicalize();
    let type_texts = databee_render::field_type_texts(&p);
    let mut paths = BTreeMap::new();
    for e in &p.entities {
        field_paths(&e.fields, "", &mut paths);
    }
    let names = |ids: &[Id]| -> Vec<String> {
        ids.iter().filter_map(|id| paths.get(id).cloned()).collect()
    };
    let cardinalities = databee_render::fk_cardinalities(&p);
    SchemaView {
        project: p.name.clone(),
        dialect: p.dialect,
        revision,
        namespaces: p
            .namespaces
            .iter()
            .map(|n| NamespaceView {
                id: n.id,
                name: n.name.clone(),
                comment: n.comment.clone(),
            })
            .collect(),
        types: p
            .types
            .iter()
            .map(|t| TypeView {
                id: t.id,
                name: t.name.clone(),
                qualified_name: format!("{}.{}", ns_name(t.namespace), t.name),
                kind: match t.kind {
                    TypeKind::Enum { .. } => "enum",
                    TypeKind::Domain { .. } => "domain",
                },
                values: match &t.kind {
                    TypeKind::Enum { values } => values.clone(),
                    TypeKind::Domain { .. } => Vec::new(),
                },
            })
            .collect(),
        entities: p
            .entities
            .iter()
            .map(|e| {
                let key = |k: &databee_model::Key| KeyView {
                    id: k.id,
                    name: k.name.clone(),
                    fields: names(&k.fields),
                };
                EntityView {
                    id: e.id,
                    name: e.name.clone(),
                    qualified_name: format!("{}.{}", ns_name(e.namespace), e.name),
                    kind: match e.kind {
                        EntityKind::Table => "table",
                        EntityKind::Collection => "collection",
                    },
                    comment: e.comment.clone(),
                    fields: e
                        .fields
                        .iter()
                        .map(|f| field_view(f, &type_texts))
                        .collect(),
                    primary_key: e.primary_key.as_ref().map(key),
                    unique_keys: e.unique_keys.iter().map(key).collect(),
                    foreign_keys: e
                        .foreign_keys
                        .iter()
                        .map(|fk| ForeignKeyView {
                            id: fk.id,
                            name: fk.name.clone(),
                            fields: names(&fk.fields),
                            target_entity: entity_name(fk.target_entity),
                            target_fields: names(&fk.target_fields),
                            on_delete: fk.on_delete,
                            on_update: fk.on_update,
                            meta: fk.meta,
                            child_cardinality: cardinalities.get(&fk.id).map_or("0..n", |c| c.0),
                            parent_cardinality: cardinalities.get(&fk.id).map_or("1", |c| c.1),
                        })
                        .collect(),
                    checks: e
                        .checks
                        .iter()
                        .map(|c| CheckView {
                            id: c.id,
                            name: c.name.clone(),
                            expr: c.expr.source.clone(),
                        })
                        .collect(),
                    indexes: e
                        .indexes
                        .iter()
                        .map(|i| IndexView {
                            id: i.id,
                            name: i.name.clone(),
                            unique: i.unique,
                            parts: i
                                .parts
                                .iter()
                                .map(|part| match part {
                                    IndexPart::Field(id) => names(&[*id]).pop().unwrap_or_default(),
                                    IndexPart::Expr(x) => x.source.clone(),
                                })
                                .collect(),
                            predicate: i.predicate.as_ref().map(|x| x.source.clone()),
                        })
                        .collect(),
                }
            })
            .collect(),
        diagnostics,
    }
}

/// Entities, types and the revision of the project as structured data.
pub fn schema_get(path: &Path) -> Result<SchemaView, CoreError> {
    let loaded = open_existing(path)?;
    let RevisionReport { revision, .. } = revision(path)?;
    Ok(view(&loaded.project, revision, loaded.diagnostics))
}
