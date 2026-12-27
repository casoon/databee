//! Applying operations to a project in memory.

use std::collections::BTreeMap;

use databee_model::{
    Check, Diagnostic, Entity, EntityKind, Expr, Extensions, Field, ForeignKey, Id, IdGen, Index,
    IndexPart, Key, LogicalType, Meta, Namespace, Project, RefAction, TypeDef, TypeKind,
};
use serde_json::{Value, json};

use crate::ops::{FieldSpec, IndexPartSpec, Op, TypeSpec};
use crate::{INVALID_OPERATION, UNRESOLVED_REFERENCE};

/// Result of applying all operations.
#[derive(Clone, Debug)]
pub struct Applied {
    pub project: Project,
    /// Label (without `@`) to the ID of the object it names.
    pub labels: BTreeMap<String, Id>,
}

/// Applies `ops` in order to a copy of `project`. If any operation fails, no project is
/// returned and the diagnostics of all failing operations are reported together.
pub fn apply_ops(
    project: &Project,
    ops: &[Op],
    ids: &mut dyn IdGen,
) -> Result<Applied, Vec<Diagnostic>> {
    let mut a = Applier {
        project: project.clone(),
        ids,
        labels: BTreeMap::new(),
        diags: Vec::new(),
        op: 0,
    };
    for (i, op) in ops.iter().enumerate() {
        a.op = i;
        let _ = a.apply(op);
    }
    if a.diags.is_empty() {
        Ok(Applied {
            project: a.project,
            labels: a.labels,
        })
    } else {
        Err(a.diags)
    }
}

/// An error was recorded in `Applier::diags`.
type R<T> = Result<T, ()>;

struct Applier<'a> {
    project: Project,
    ids: &'a mut dyn IdGen,
    labels: BTreeMap<String, Id>,
    diags: Vec<Diagnostic>,
    op: usize,
}

enum Parsed<'s> {
    Label(&'s str),
    Id(Id),
    Name(&'s str),
}

fn parse(s: &str) -> Parsed<'_> {
    if let Some(label) = s.strip_prefix('@') {
        Parsed::Label(label)
    } else if s.len() == 26
        && let Ok(id) = s.parse::<Id>()
    {
        Parsed::Id(id)
    } else {
        Parsed::Name(s)
    }
}

impl Applier<'_> {
    fn unresolved(&mut self, param: &str, reference: &str, why: &str) -> R<()> {
        let d = Diagnostic::error(
            UNRESOLVED_REFERENCE,
            format!("ops[{}].{param}: `{reference}` {why}", self.op),
        )
        .with_json_path(format!("/ops/{}/{param}", self.op));
        self.diags.push(d);
        Err(())
    }

    fn invalid<T>(&mut self, message: impl std::fmt::Display) -> R<T> {
        let d = Diagnostic::error(INVALID_OPERATION, format!("ops[{}]: {message}", self.op))
            .with_json_path(format!("/ops/{}", self.op));
        self.diags.push(d);
        Err(())
    }

    /// Records the result of a lookup under the parameter name.
    fn found<T>(&mut self, param: &str, reference: &str, r: Result<T, String>) -> R<T> {
        match r {
            Ok(v) => Ok(v),
            Err(why) => {
                let _ = self.unresolved(param, reference, &why);
                Err(())
            }
        }
    }

    fn define(&mut self, label: &Option<String>, id: Id) -> R<()> {
        let Some(label) = label else { return Ok(()) };
        let valid = !label.is_empty()
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid {
            return self.invalid(format!(
                "invalid ref `{label}`; use letters, digits, `_` and `-`"
            ));
        }
        if self.labels.insert(label.clone(), id).is_some() {
            return self.invalid(format!("ref `{label}` is defined twice"));
        }
        Ok(())
    }

    // ---- lookups -------------------------------------------------------------------------

    fn ns_name(&self, id: Id) -> &str {
        self.project
            .namespaces
            .iter()
            .find(|n| n.id == id)
            .map_or("?", |n| n.name.as_str())
    }

    fn qualified(&self, e: &Entity) -> String {
        format!("{}.{}", self.ns_name(e.namespace), e.name)
    }

    fn label_id(&self, label: &str) -> Result<Id, String> {
        self.labels
            .get(label)
            .copied()
            .ok_or_else(|| format!("is not defined by an earlier operation (`@{label}`)"))
    }

    fn find_ns(&self, s: &str) -> Result<usize, String> {
        let position = |id: Id| self.project.namespaces.iter().position(|n| n.id == id);
        match parse(s) {
            Parsed::Label(l) => {
                position(self.label_id(l)?).ok_or_else(|| "is not a namespace".to_owned())
            }
            Parsed::Id(id) => position(id).ok_or_else(|| "is not a namespace".to_owned()),
            Parsed::Name(n) => position_unique(
                self.project
                    .namespaces
                    .iter()
                    .enumerate()
                    .filter(|(_, ns)| ns.name == n)
                    .map(|(i, _)| i),
                "namespace",
            ),
        }
    }

    fn find_entity(&self, s: &str) -> Result<usize, String> {
        let position = |id: Id| self.project.entities.iter().position(|e| e.id == id);
        match parse(s) {
            Parsed::Label(l) => {
                position(self.label_id(l)?).ok_or_else(|| "is not an entity".to_owned())
            }
            Parsed::Id(id) => position(id).ok_or_else(|| "is not an entity".to_owned()),
            Parsed::Name(n) => {
                let qualified = self
                    .project
                    .entities
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| self.qualified(e) == n)
                    .map(|(i, _)| i);
                match position_unique(qualified, "entity") {
                    Err(why) if why.starts_with("does not exist") && !n.contains('.') => {
                        position_unique(
                            self.project
                                .entities
                                .iter()
                                .enumerate()
                                .filter(|(_, e)| e.name == n)
                                .map(|(i, _)| i),
                            "entity",
                        )
                    }
                    other => other,
                }
            }
        }
    }

    fn find_enum(&self, s: &str) -> Result<usize, String> {
        let is_enum = |t: &TypeDef| matches!(t.kind, TypeKind::Enum { .. });
        let position = |id: Id| {
            self.project
                .types
                .iter()
                .position(|t| t.id == id && is_enum(t))
        };
        match parse(s) {
            Parsed::Label(l) => {
                position(self.label_id(l)?).ok_or_else(|| "is not an enum".to_owned())
            }
            Parsed::Id(id) => position(id).ok_or_else(|| "is not an enum".to_owned()),
            Parsed::Name(n) => {
                let candidates = || {
                    self.project
                        .types
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| is_enum(t))
                };
                let qualified = candidates()
                    .filter(|(_, t)| format!("{}.{}", self.ns_name(t.namespace), t.name) == n)
                    .map(|(i, _)| i);
                match position_unique(qualified, "enum") {
                    Err(why) if why.starts_with("does not exist") && !n.contains('.') => {
                        position_unique(
                            candidates().filter(|(_, t)| t.name == n).map(|(i, _)| i),
                            "enum",
                        )
                    }
                    other => other,
                }
            }
        }
    }

    /// A field of entity `ei`: name, ID or label.
    fn field_in(&self, ei: usize, s: &str) -> Result<usize, String> {
        let fields = &self.project.entities[ei].fields;
        match parse(s) {
            Parsed::Label(l) => {
                let id = self.label_id(l)?;
                fields
                    .iter()
                    .position(|f| f.id == id)
                    .ok_or_else(|| "is not a field of this entity".to_owned())
            }
            Parsed::Id(id) => fields
                .iter()
                .position(|f| f.id == id)
                .ok_or_else(|| "is not a field of this entity".to_owned()),
            Parsed::Name(n) => position_unique(
                fields
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.name == n)
                    .map(|(i, _)| i),
                "field",
            )
            .map_err(|why| {
                if why.starts_with("does not exist") {
                    format!(
                        "does not exist in `{}`",
                        self.qualified(&self.project.entities[ei])
                    )
                } else {
                    why
                }
            }),
        }
    }

    /// A field anywhere: `namespace.entity.field`, `entity.field`, ID or label.
    fn find_field(&self, s: &str) -> Result<(usize, usize), String> {
        let by_id = |id: Id| {
            self.project
                .entities
                .iter()
                .enumerate()
                .find_map(|(ei, e)| e.fields.iter().position(|f| f.id == id).map(|fi| (ei, fi)))
        };
        match parse(s) {
            Parsed::Label(l) => by_id(self.label_id(l)?).ok_or_else(|| "is not a field".to_owned()),
            Parsed::Id(id) => by_id(id).ok_or_else(|| "is not a field".to_owned()),
            Parsed::Name(n) => {
                let (entity, field) = n.rsplit_once('.').ok_or_else(|| {
                    "is not a qualified field name (`namespace.entity.field`)".to_owned()
                })?;
                let ei = self.find_entity(entity)?;
                Ok((ei, self.field_in(ei, field)?))
            }
        }
    }

    /// The IDs of the named fields of entity `ei`; reports every name that does not resolve.
    fn field_ids(&mut self, param: &str, ei: usize, names: &[String]) -> R<Vec<Id>> {
        let mut ids = Vec::new();
        let mut failed = false;
        for (i, n) in names.iter().enumerate() {
            match self.field_in(ei, n) {
                Ok(fi) => ids.push(self.project.entities[ei].fields[fi].id),
                Err(why) => {
                    failed = true;
                    let d = Diagnostic::error(
                        UNRESOLVED_REFERENCE,
                        format!("ops[{}].{param}[{i}]: field `{n}` {why}", self.op),
                    )
                    .with_json_path(format!("/ops/{}/{param}/{i}", self.op));
                    self.diags.push(d);
                }
            }
        }
        if failed { Err(()) } else { Ok(ids) }
    }

    fn names_of(&self, ei: usize, ids: &[Id]) -> Vec<String> {
        ids.iter()
            .filter_map(|id| {
                self.project.entities[ei]
                    .fields
                    .iter()
                    .find(|f| f.id == *id)
                    .map(|f| f.name.clone())
            })
            .collect()
    }

    /// Position of the item that `s` (name, ID or label) denotes.
    fn pick(&self, s: &str, items: &[(Id, &str)], what: &str) -> Result<usize, String> {
        match parse(s) {
            Parsed::Label(l) => {
                let id = self.label_id(l)?;
                items
                    .iter()
                    .position(|(i, _)| *i == id)
                    .ok_or_else(|| format!("is not {} {what} of this entity", article(what)))
            }
            Parsed::Id(id) => items
                .iter()
                .position(|(i, _)| *i == id)
                .ok_or_else(|| format!("is not {} {what} of this entity", article(what))),
            Parsed::Name(n) => position_unique(
                items
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, name))| *name == n)
                    .map(|(i, _)| i),
                what,
            ),
        }
    }

    // ---- building ------------------------------------------------------------------------

    fn resolve_type(&mut self, spec: &TypeSpec) -> R<LogicalType> {
        let mut value = spec.0.clone();
        if let Err((reference, why)) = self.resolve_enums(&mut value) {
            return self
                .unresolved("type", &reference, &why)
                .map(|()| unreachable!());
        }
        match serde_json::from_value::<LogicalType>(value) {
            Ok(ty) => Ok(ty),
            Err(e) => self.invalid(format!("invalid type: {e}")),
        }
    }

    /// Replaces enum references in `type_id` by IDs.
    fn resolve_enums(&self, value: &mut Value) -> Result<(), (String, String)> {
        let Value::Object(map) = value else {
            return Ok(());
        };
        match map.get("kind").and_then(Value::as_str) {
            Some("enum") => {
                if let Some(Value::String(reference)) = map.get("type_id").cloned() {
                    let ti = self
                        .find_enum(&reference)
                        .map_err(|why| (reference.clone(), why))?;
                    map.insert(
                        "type_id".to_owned(),
                        json!(self.project.types[ti].id.to_string()),
                    );
                }
            }
            Some("array") => {
                if let Some(item) = map.get_mut("item") {
                    self.resolve_enums(item)?;
                }
            }
            Some("union") => {
                if let Some(Value::Array(variants)) = map.get_mut("variants") {
                    for v in variants {
                        self.resolve_enums(v)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn build_field(&mut self, spec: &FieldSpec) -> R<Field> {
        let ty = self.resolve_type(&spec.ty)?;
        let field = Field {
            optional: false,
            sensitive: spec.sensitive,
            id: self.ids.next_id(),
            name: spec.name.clone(),
            ty,
            nullable: spec.nullable,
            default: spec.default.as_deref().map(Expr::new),
            comment: spec.comment.clone(),
            children: Vec::new(),
            meta: Meta::default(),
            extensions: Extensions::default(),
        };
        self.define(&spec.label, field.id)?;
        Ok(field)
    }

    fn entity_name(&self, ei: usize) -> String {
        self.project.entities[ei].name.clone()
    }

    fn apply(&mut self, op: &Op) -> R<()> {
        match op {
            Op::AddNamespace {
                name,
                comment,
                label,
            } => {
                let ns = Namespace {
                    id: self.ids.next_id(),
                    name: name.clone(),
                    comment: comment.clone(),
                    extensions: Extensions::default(),
                };
                self.define(label, ns.id)?;
                self.project.namespaces.push(ns);
            }
            Op::AddEntity {
                namespace,
                name,
                fields,
                primary_key,
                comment,
                label,
            } => {
                let r = self.find_ns(namespace);
                let ni = self.found("namespace", namespace, r)?;
                let mut built = Vec::new();
                let mut failed = false;
                for spec in fields {
                    match self.build_field(spec) {
                        Ok(f) => built.push(f),
                        Err(()) => failed = true,
                    }
                }
                if failed {
                    return Err(());
                }
                let mut entity = Entity {
                    id: self.ids.next_id(),
                    namespace: self.project.namespaces[ni].id,
                    name: name.clone(),
                    kind: EntityKind::Table,
                    comment: comment.clone(),
                    fields: built,
                    primary_key: None,
                    unique_keys: vec![],
                    foreign_keys: vec![],
                    checks: vec![],
                    indexes: vec![],
                    meta: Meta::default(),
                    extensions: Extensions::default(),
                };
                if !primary_key.is_empty() {
                    let mut ids = Vec::new();
                    for n in primary_key {
                        match entity.fields.iter().find(|f| f.name == *n) {
                            Some(f) => ids.push(f.id),
                            None => {
                                let _ = self.unresolved(
                                    "primary_key",
                                    n,
                                    "is not a field of the new entity",
                                );
                            }
                        }
                    }
                    if ids.len() != primary_key.len() {
                        return Err(());
                    }
                    entity.primary_key = Some(Key {
                        id: self.ids.next_id(),
                        name: Some(format!("{name}_pkey")),
                        name_generated: false,
                        fields: ids,
                        extensions: Extensions::default(),
                    });
                }
                self.define(label, entity.id)?;
                self.project.entities.push(entity);
            }
            Op::RenameEntity { entity, new_name } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                self.project.entities[ei].name = new_name.clone();
            }
            Op::DropEntity { entity } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let removed = self.project.entities.remove(ei);
                if let Some(overlay) = &mut self.project.domains {
                    for d in &mut overlay.domains {
                        d.entities.retain(|id| *id != removed.id);
                    }
                }
            }
            Op::AddField { entity, field } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r);
                let built = self.build_field(field);
                let (ei, built) = (ei?, built?);
                self.project.entities[ei].fields.push(built);
            }
            Op::AlterField {
                field,
                ty,
                nullable,
                default,
                comment,
                sensitive,
            } => {
                let r = self.find_field(field);
                let (ei, fi) = self.found("field", field, r)?;
                let ty = match ty {
                    Some(t) => Some(self.resolve_type(t)?),
                    None => None,
                };
                let f = &mut self.project.entities[ei].fields[fi];
                if let Some(ty) = ty {
                    if f.ty != ty {
                        forget_native_type(&mut f.extensions, &ty);
                    }
                    f.ty = ty;
                }
                if let Some(n) = nullable {
                    f.nullable = *n;
                }
                if let Some(d) = default {
                    f.default = d.as_deref().map(Expr::new);
                }
                if let Some(c) = comment {
                    f.comment = c.clone();
                }
                if let Some(s) = sensitive {
                    f.sensitive = *s;
                }
            }
            Op::RenameField { field, new_name } => {
                let r = self.find_field(field);
                let (ei, fi) = self.found("field", field, r)?;
                self.project.entities[ei].fields[fi].name = new_name.clone();
            }
            Op::DropField { field } => {
                let r = self.find_field(field);
                let (ei, fi) = self.found("field", field, r)?;
                self.project.entities[ei].fields.remove(fi);
            }
            Op::SetPrimaryKey { entity, fields } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let ids = self.field_ids("fields", ei, fields)?;
                let name = format!("{}_pkey", self.entity_name(ei));
                let new_id = self.ids.next_id();
                let e = &mut self.project.entities[ei];
                e.primary_key = if ids.is_empty() {
                    None
                } else if let Some(mut pk) = e.primary_key.take() {
                    pk.fields = ids;
                    Some(pk)
                } else {
                    Some(Key {
                        id: new_id,
                        name: Some(name),
                        name_generated: false,
                        fields: ids,
                        extensions: Extensions::default(),
                    })
                };
            }
            Op::AddUnique {
                entity,
                fields,
                name,
                label,
            } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let ids = self.field_ids("fields", ei, fields)?;
                if ids.is_empty() {
                    return self.invalid("a unique key needs at least one field");
                }
                let name = name.clone().unwrap_or_else(|| {
                    format!(
                        "{}_{}_key",
                        self.entity_name(ei),
                        self.names_of(ei, &ids).join("_")
                    )
                });
                let key = Key {
                    id: self.ids.next_id(),
                    name: Some(name),
                    name_generated: false,
                    fields: ids,
                    extensions: Extensions::default(),
                };
                self.define(label, key.id)?;
                self.project.entities[ei].unique_keys.push(key);
            }
            Op::DropUnique { entity, unique } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let items: Vec<(Id, &str)> = self.project.entities[ei]
                    .unique_keys
                    .iter()
                    .map(|k| (k.id, k.name.as_deref().unwrap_or("")))
                    .collect();
                let r = self.pick(unique, &items, "unique key");
                let ki = self.found("unique", unique, r)?;
                self.project.entities[ei].unique_keys.remove(ki);
            }
            Op::AddForeignKey {
                entity,
                fields,
                target_entity,
                target_fields,
                name,
                on_delete,
                on_update,
                label,
            } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r);
                let r = self.find_entity(target_entity);
                let ti = self.found("target_entity", target_entity, r);
                let (ei, ti) = (ei?, ti?);
                let source = self.field_ids("fields", ei, fields)?;
                let target = match target_fields {
                    Some(names) => self.field_ids("target_fields", ti, names)?,
                    None => match &self.project.entities[ti].primary_key {
                        Some(pk) => pk.fields.clone(),
                        None => {
                            return self.invalid(format!(
                                "`{target_entity}` has no primary key; give target_fields"
                            ));
                        }
                    },
                };
                let name = name.clone().unwrap_or_else(|| {
                    format!(
                        "{}_{}_fkey",
                        self.entity_name(ei),
                        self.names_of(ei, &source).join("_")
                    )
                });
                let fk = ForeignKey {
                    meta: Default::default(),
                    id: self.ids.next_id(),
                    name,
                    name_generated: false,
                    fields: source,
                    target_entity: self.project.entities[ti].id,
                    target_fields: target,
                    on_delete: on_delete.unwrap_or(RefAction::NoAction),
                    on_update: on_update.unwrap_or(RefAction::NoAction),
                    extensions: Extensions::default(),
                };
                self.define(label, fk.id)?;
                self.project.entities[ei].foreign_keys.push(fk);
            }
            Op::DropForeignKey {
                entity,
                foreign_key,
            } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let items: Vec<(Id, &str)> = self.project.entities[ei]
                    .foreign_keys
                    .iter()
                    .map(|k| (k.id, k.name.as_str()))
                    .collect();
                let r = self.pick(foreign_key, &items, "foreign key");
                let ki = self.found("foreign_key", foreign_key, r)?;
                self.project.entities[ei].foreign_keys.remove(ki);
            }
            Op::AddIndex {
                entity,
                parts,
                name,
                unique,
                predicate,
                label,
            } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                if parts.is_empty() {
                    return self.invalid("an index needs at least one part");
                }
                let mut built = Vec::new();
                let mut words = Vec::new();
                let mut failed = false;
                for part in parts {
                    match part {
                        IndexPartSpec::Field(f) => match self.field_in(ei, f) {
                            Ok(fi) => {
                                let field = &self.project.entities[ei].fields[fi];
                                words.push(field.name.clone());
                                built.push(IndexPart::Field(field.id));
                            }
                            Err(why) => {
                                failed = true;
                                let _ = self.unresolved("parts", f, &why);
                            }
                        },
                        IndexPartSpec::Expr { expr } => {
                            words.push("expr".to_owned());
                            built.push(IndexPart::Expr(Expr::new(expr.as_str())));
                        }
                    }
                }
                if failed {
                    return Err(());
                }
                let name = name
                    .clone()
                    .unwrap_or_else(|| format!("{}_{}_idx", self.entity_name(ei), words.join("_")));
                let index = Index {
                    id: self.ids.next_id(),
                    name,
                    name_generated: false,
                    unique: *unique,
                    parts: built,
                    predicate: predicate.as_deref().map(Expr::new),
                    extensions: Extensions::default(),
                };
                self.define(label, index.id)?;
                self.project.entities[ei].indexes.push(index);
            }
            Op::DropIndex { entity, index } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let items: Vec<(Id, &str)> = self.project.entities[ei]
                    .indexes
                    .iter()
                    .map(|k| (k.id, k.name.as_str()))
                    .collect();
                let r = self.pick(index, &items, "index");
                let ii = self.found("index", index, r)?;
                self.project.entities[ei].indexes.remove(ii);
            }
            Op::AddCheck {
                entity,
                name,
                expr,
                label,
            } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let check = Check {
                    id: self.ids.next_id(),
                    name: name.clone(),
                    name_generated: false,
                    expr: Expr::new(expr.as_str()),
                    extensions: Extensions::default(),
                };
                self.define(label, check.id)?;
                self.project.entities[ei].checks.push(check);
            }
            Op::DropCheck { entity, check } => {
                let r = self.find_entity(entity);
                let ei = self.found("entity", entity, r)?;
                let items: Vec<(Id, &str)> = self.project.entities[ei]
                    .checks
                    .iter()
                    .map(|k| (k.id, k.name.as_str()))
                    .collect();
                let r = self.pick(check, &items, "check");
                let ci = self.found("check", check, r)?;
                self.project.entities[ei].checks.remove(ci);
            }
            Op::SetComment { target, comment } => {
                if let Ok(ei) = self.find_entity(target) {
                    self.project.entities[ei].comment = comment.clone();
                } else if let Ok((ei, fi)) = self.find_field(target) {
                    self.project.entities[ei].fields[fi].comment = comment.clone();
                } else if let Ok(ni) = self.find_ns(target) {
                    self.project.namespaces[ni].comment = comment.clone();
                } else {
                    return self.unresolved(
                        "target",
                        target,
                        "is not a namespace, entity or field",
                    );
                }
            }
            Op::AddEnum {
                namespace,
                name,
                values,
                label,
            } => {
                let r = self.find_ns(namespace);
                let ni = self.found("namespace", namespace, r)?;
                let def = TypeDef {
                    id: self.ids.next_id(),
                    namespace: self.project.namespaces[ni].id,
                    name: name.clone(),
                    kind: TypeKind::Enum {
                        values: values.clone(),
                    },
                    extensions: Extensions::default(),
                };
                self.define(label, def.id)?;
                self.project.types.push(def);
            }
            Op::AlterEnumValues { enum_type, values } => {
                let r = self.find_enum(enum_type);
                let ti = self.found("enum", enum_type, r)?;
                self.project.types[ti].kind = TypeKind::Enum {
                    values: values.clone(),
                };
            }
        }
        Ok(())
    }
}

/// Removes what the dialect extensions of a field say about its previous type; the emitters
/// would prefer it to the logical type `new`.
fn forget_native_type(extensions: &mut Extensions, new: &LogicalType) {
    let textual = matches!(new, LogicalType::Text { .. } | LogicalType::Enum { .. });
    extensions.0.retain(|dialect, ext| {
        let keys: &[&str] = match dialect.as_str() {
            "postgres" => &["type", "item", "precision"],
            "mysql" => &["type", "unsigned", "zerofill", "values"],
            "mssql" => &["type"],
            "sqlite" => &["type", "affinity"],
            "mongodb" => &["bson_type", "enum"],
            _ => &[],
        };
        let Value::Object(data) = &mut ext.data else {
            return true;
        };
        for key in keys {
            data.remove(*key);
        }
        if !textual {
            data.remove("charset");
            data.remove("collation");
        }
        !data.is_empty()
    });
}

/// The single index in `candidates`, or why there is not exactly one.
fn position_unique(
    mut candidates: impl Iterator<Item = usize>,
    what: &str,
) -> Result<usize, String> {
    let first = candidates
        .next()
        .ok_or_else(|| format!("does not exist as {} {what}", article(what)))?;
    if candidates.next().is_some() {
        return Err(format!(
            "is ambiguous: more than one {what} matches, qualify it"
        ));
    }
    Ok(first)
}

fn article(noun: &str) -> &'static str {
    if noun.starts_with(['a', 'e', 'i', 'o']) {
        "an"
    } else {
        "a"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Changeset, revision};
    use databee_model::SeqIdGen;

    fn ops(json: serde_json::Value) -> Vec<Op> {
        serde_json::from_value(json).unwrap()
    }

    fn base() -> Project {
        let mut p = Project::new("t");
        let mut ids = SeqIdGen::new();
        let a = apply_ops(
            &p,
            &ops(json!([{"op":"add_namespace","name":"public"}])),
            &mut ids,
        )
        .unwrap();
        p = a.project;
        p
    }

    #[test]
    fn builds_entities_with_labels_and_foreign_keys() {
        let mut ids = SeqIdGen::new();
        let applied = apply_ops(
            &base(),
            &ops(json!([
                {"op":"add_enum","namespace":"public","name":"status","values":["a","b"],"ref":"status"},
                {"op":"add_entity","namespace":"public","name":"customer","ref":"customer",
                 "fields":[{"name":"id","type":{"kind":"int","bits":64},"ref":"customer_id"}],
                 "primary_key":["id"]},
                {"op":"add_entity","namespace":"public","name":"order",
                 "fields":[{"name":"id","type":{"kind":"int","bits":64}},
                           {"name":"customer_id","type":{"kind":"int","bits":64}},
                           {"name":"state","type":{"kind":"enum","type_id":"@status"}}],
                 "primary_key":["id"]},
                {"op":"add_foreign_key","entity":"public.order","fields":["customer_id"],
                 "target_entity":"@customer","ref":"fk"},
            ])),
            &mut ids,
        )
        .unwrap();
        assert_eq!(applied.labels.len(), 4);
        let order = applied
            .project
            .entities
            .iter()
            .find(|e| e.name == "order")
            .unwrap();
        assert_eq!(order.foreign_keys[0].name, "order_customer_id_fkey");
        assert_eq!(order.foreign_keys[0].id, applied.labels["fk"]);
        assert!(
            matches!(order.fields[2].ty, LogicalType::Enum { type_id } if type_id == applied.labels["status"])
        );
    }

    #[test]
    fn reports_all_unresolved_references_together() {
        let mut ids = SeqIdGen::new();
        let errs = apply_ops(
            &base(),
            &ops(json!([
                {"op":"drop_entity","entity":"public.nope"},
                {"op":"add_field","entity":"@missing","field":{"name":"x","type":{"kind":"bool"}}},
                {"op":"add_entity","namespace":"public","name":"t","fields":[],"primary_key":["id"]},
            ])),
            &mut ids,
        )
        .unwrap_err();
        assert_eq!(errs.len(), 3);
        assert!(errs.iter().all(|d| d.rule_id == UNRESOLVED_REFERENCE));
    }

    #[test]
    fn parse_names_the_operation_of_an_invalid_changeset() {
        let err = Changeset::parse(
            r#"{"base_revision":"r","ops":[{"op":"add_namespace","name":"a"},
                {"op":"rename_entity","name":"x","new_name":"y"}]}"#,
        )
        .unwrap_err();
        assert_eq!(
            err,
            "ops[1] (rename_entity): unknown field `name`, expected `entity` or `new_name`"
        );
        let err = Changeset::parse(r#"{"base_revision":"r"}"#).unwrap_err();
        assert_eq!(err, "missing field `ops`");
        assert!(Changeset::parse("{").unwrap_err().contains("line 1"));
    }

    #[test]
    fn unresolved_messages_read_correctly() {
        let mut ids = SeqIdGen::new();
        let first = apply_ops(
            &base(),
            &ops(json!([
                {"op":"add_entity","namespace":"public","name":"book",
                 "fields":[{"name":"id","type":{"kind":"int","bits":64}}],
                 "primary_key":["id"]},
            ])),
            &mut ids,
        )
        .unwrap();
        let errs = apply_ops(
            &first.project,
            &ops(json!([
                {"op":"drop_entity","entity":"public.author"},
                {"op":"drop_index","entity":"public.book","index":"nope"},
                {"op":"alter_enum_values","enum":"public.nope","values":["a"]},
                {"op":"add_unique","entity":"public.book","fields":["id","isbn"]},
                {"op":"drop_check","entity":"public.book","check":"c"},
                {"op":"drop_foreign_key","entity":"public.book","foreign_key":"f"},
                {"op":"drop_unique","entity":"public.book","unique":"u"},
            ])),
            &mut ids,
        )
        .unwrap_err();
        let messages: Vec<&str> = errs.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "ops[0].entity: `public.author` does not exist as an entity",
                "ops[1].index: `nope` does not exist as an index",
                "ops[2].enum: `public.nope` does not exist as an enum",
                "ops[3].fields[1]: field `isbn` does not exist in `public.book`",
                "ops[4].check: `c` does not exist as a check",
                "ops[5].foreign_key: `f` does not exist as a foreign key",
                "ops[6].unique: `u` does not exist as a unique key",
            ]
        );
        assert_eq!(errs[3].json_path.as_deref(), Some("/ops/3/fields/1"));
    }

    #[test]
    fn invalid_type_and_duplicate_label_are_invalid_operations() {
        let mut ids = SeqIdGen::new();
        let errs = apply_ops(
            &base(),
            &ops(json!([
                {"op":"add_namespace","name":"a","ref":"x"},
                {"op":"add_namespace","name":"b","ref":"x"},
                {"op":"add_entity","namespace":"a","name":"t",
                 "fields":[{"name":"f","type":{"kind":"int","bits":17}}]},
            ])),
            &mut ids,
        )
        .unwrap_err();
        assert_eq!(errs.len(), 2);
        assert!(errs.iter().all(|d| d.rule_id == INVALID_OPERATION));
    }

    #[test]
    fn rename_keeps_ids_and_alter_clears_defaults() {
        let mut ids = SeqIdGen::new();
        let first = apply_ops(
            &base(),
            &ops(json!([
                {"op":"add_entity","namespace":"public","name":"t","ref":"t",
                 "fields":[{"name":"a","type":{"kind":"text"},"default":"'x'","comment":"c"}]},
            ])),
            &mut ids,
        )
        .unwrap();
        let before = first.project.entities[0].clone();
        let second = apply_ops(
            &first.project,
            &ops(json!([
                {"op":"rename_entity","entity":"public.t","new_name":"u"},
                {"op":"rename_field","field":"public.u.a","new_name":"b"},
                {"op":"alter_field","field":"public.u.b","default":null,"nullable":true},
            ])),
            &mut ids,
        )
        .unwrap();
        let after = &second.project.entities[0];
        assert_eq!(
            (after.id, after.fields[0].id),
            (before.id, before.fields[0].id)
        );
        assert_eq!(after.name, "u");
        assert!(after.fields[0].default.is_none() && after.fields[0].nullable);
        assert_eq!(after.fields[0].comment.as_deref(), Some("c"));
    }

    /// The `postgres` data of the only field after `alter`, starting from `ty` and `data`.
    fn altered_data(ty: Value, data: Value, alter: Value) -> Option<Value> {
        let mut ids = SeqIdGen::new();
        let mut first = apply_ops(
            &base(),
            &ops(json!([
                {"op":"add_entity","namespace":"public","name":"t",
                 "fields":[{"name":"a","type":ty}]},
            ])),
            &mut ids,
        )
        .unwrap()
        .project;
        first.entities[0].fields[0].extensions.0.insert(
            "postgres".to_owned(),
            databee_model::Extension { version: 1, data },
        );
        let mut op = alter;
        op["op"] = json!("alter_field");
        op["field"] = json!("public.t.a");
        let second = apply_ops(&first, &ops(json!([op])), &mut ids).unwrap();
        second.project.entities[0].fields[0]
            .extensions
            .0
            .get("postgres")
            .map(|e| e.data.clone())
    }

    #[test]
    fn alter_type_drops_the_native_type_and_keeps_the_rest() {
        let text = json!({"kind":"text","max_len":3});
        let int = json!({"kind":"int","bits":32});
        let data = altered_data(
            text.clone(),
            json!({"type":"character(3)","identity":"always"}),
            json!({"type":int}),
        );
        assert_eq!(data, Some(json!({"identity":"always"})));
        let data = altered_data(text, json!({"type":"character(3)"}), json!({"type":int}));
        assert_eq!(data, None);
        let data = altered_data(
            json!({"kind":"array","item":{"kind":"text","max_len":3}}),
            json!({"item":{"type":"character(3)"}}),
            json!({"type":{"kind":"array","item":int}}),
        );
        assert_eq!(data, None);
    }

    #[test]
    fn alter_without_a_type_change_keeps_the_extension() {
        let text = json!({"kind":"text","max_len":3});
        let ext = json!({"type":"character(3)","collation":"C"});
        for alter in [json!({"type":text}), json!({"nullable":true})] {
            assert_eq!(
                altered_data(text.clone(), ext.clone(), alter),
                Some(ext.clone())
            );
        }
    }

    #[test]
    fn alter_type_keeps_collation_only_for_text_and_enum() {
        let text = json!({"kind":"text","max_len":3});
        let ext = json!({"type":"character(3)","collation":"C"});
        let data = altered_data(text.clone(), ext.clone(), json!({"type":{"kind":"text"}}));
        assert_eq!(data, Some(json!({"collation":"C"})));
        let int = json!({"type":{"kind":"int","bits":32}});
        assert_eq!(altered_data(text, ext, int), None);
    }

    #[test]
    fn revision_follows_content_not_order_of_creation() {
        let a = base();
        assert_eq!(revision(&a).unwrap(), revision(&a.clone()).unwrap());
        let mut ids = SeqIdGen::new();
        let b = apply_ops(
            &a,
            &ops(json!([{"op":"add_namespace","name":"x"}])),
            &mut ids,
        )
        .unwrap()
        .project;
        assert_ne!(revision(&a).unwrap(), revision(&b).unwrap());
    }

    #[test]
    fn changeset_schema_and_defaults() {
        let c: Changeset = serde_json::from_value(json!({"base_revision":"x","ops":[]})).unwrap();
        assert!(!c.dry_run);
        assert!(
            serde_json::from_value::<Changeset>(json!({"base_revision":"x","ops":[],"x":1}))
                .is_err()
        );
        let schema = schemars::schema_for!(Changeset);
        assert!(
            serde_json::to_string(&schema)
                .unwrap()
                .contains("add_foreign_key")
        );
    }
}
