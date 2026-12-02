//! Reconciliation of a freshly introspected project with the stored one.
//!
//! Stage 1 (catalog reference): an object whose OID (columns: table OID and
//! `attnum`) is in the stored refs keeps its ID, even if it was renamed.
//! Stage 2 (qualified name): remaining objects with the same qualified name keep
//! their existing ID. Everything else keeps the new ID; objects that no longer
//! exist in the database are dropped and counted.

use std::collections::{BTreeMap, BTreeSet};

use databee_adapter::{CatalogRef, CatalogRefs, Introspection};
use databee_model::{Diagnostic, Entity, Field, Id, Index, IndexPart, LogicalType, Project};

#[derive(Debug)]
pub struct Reconciled {
    pub project: Project,
    pub refs: CatalogRefs,
    pub diagnostics: Vec<Diagnostic>,
    /// Objects of the stored project that no longer exist, by kind.
    pub removed: BTreeMap<&'static str, usize>,
}

type Keyed = BTreeMap<(&'static str, String), Id>;
type OidKey = (&'static str, u32, Option<i16>);

/// Objects by kind, OID and `attnum` for every ID of `keyed` that has a catalog ref.
fn by_oid(keyed: &Keyed, refs: &CatalogRefs) -> BTreeMap<OidKey, Id> {
    let kinds: BTreeMap<Id, &'static str> = keyed.iter().map(|((k, _), id)| (*id, *k)).collect();
    refs.iter()
        .filter_map(|(id, r)| {
            let kind = *kinds.get(id)?;
            // Refs written before `attnum` existed cannot tell columns apart; OID 0 is
            // "no catalog identity" (MySQL, SQLite), matched by name only.
            (r.oid != 0 && (kind != "field" || r.attnum.is_some()))
                .then_some(((kind, r.oid, r.attnum), *id))
        })
        .collect()
}

fn key(parts: &[&str]) -> String {
    parts.join("\u{1f}")
}

fn keyed(p: &Project) -> Keyed {
    let mut out = Keyed::new();
    let ns_names: BTreeMap<Id, &str> = p
        .namespaces
        .iter()
        .map(|n| (n.id, n.name.as_str()))
        .collect();
    let ns = |id: &Id| ns_names.get(id).copied().unwrap_or("");
    for n in &p.namespaces {
        out.insert(("namespace", key(&[&n.name])), n.id);
    }
    for t in &p.types {
        out.insert(("type", key(&[ns(&t.namespace), &t.name])), t.id);
    }
    for e in &p.entities {
        let en = key(&[ns(&e.namespace), &e.name]);
        out.insert(("entity", en.clone()), e.id);
        fn fields(out: &mut Keyed, prefix: &str, fs: &[Field]) {
            for f in fs {
                let k = key(&[prefix, &f.name]);
                out.insert(("field", k.clone()), f.id);
                fields(out, &k, &f.children);
            }
        }
        fields(&mut out, &en, &e.fields);
        let named = |kind, name: &str| (kind, key(&[&en, name]));
        if let Some(pk) = &e.primary_key {
            out.insert(
                named("primary key", pk.name.as_deref().unwrap_or("")),
                pk.id,
            );
        }
        for k in &e.unique_keys {
            out.insert(named("unique key", k.name.as_deref().unwrap_or("")), k.id);
        }
        for k in &e.foreign_keys {
            out.insert(named("foreign key", &k.name), k.id);
        }
        for k in &e.checks {
            out.insert(named("check", &k.name), k.id);
        }
        for k in &e.indexes {
            out.insert(named("index", &k.name), k.id);
        }
    }
    out
}

fn remap_type(ty: &mut LogicalType, m: &dyn Fn(Id) -> Id) {
    match ty {
        LogicalType::Enum { type_id } => *type_id = m(*type_id),
        LogicalType::Array { item } => remap_type(item, m),
        LogicalType::Union { variants } => variants.iter_mut().for_each(|v| remap_type(v, m)),
        _ => {}
    }
}

fn remap_field(f: &mut Field, m: &dyn Fn(Id) -> Id) {
    f.id = m(f.id);
    remap_type(&mut f.ty, m);
    f.children.iter_mut().for_each(|c| remap_field(c, m));
}

fn remap_index(i: &mut Index, m: &dyn Fn(Id) -> Id) {
    i.id = m(i.id);
    for p in &mut i.parts {
        if let IndexPart::Field(id) = p {
            *id = m(*id);
        }
    }
}

fn remap_project(p: &mut Project, m: &dyn Fn(Id) -> Id) {
    for n in &mut p.namespaces {
        n.id = m(n.id);
    }
    for t in &mut p.types {
        t.id = m(t.id);
        t.namespace = m(t.namespace);
    }
    for e in &mut p.entities {
        e.id = m(e.id);
        e.namespace = m(e.namespace);
        e.fields.iter_mut().for_each(|f| remap_field(f, m));
        let keys = e.primary_key.iter_mut().chain(e.unique_keys.iter_mut());
        for k in keys {
            k.id = m(k.id);
            k.fields.iter_mut().for_each(|f| *f = m(*f));
        }
        for k in &mut e.foreign_keys {
            k.id = m(k.id);
            k.fields.iter_mut().for_each(|f| *f = m(*f));
            k.target_entity = m(k.target_entity);
            k.target_fields.iter_mut().for_each(|f| *f = m(*f));
        }
        e.checks.iter_mut().for_each(|c| c.id = m(c.id));
        e.indexes.iter_mut().for_each(|i| remap_index(i, m));
    }
}

/// Splits `existing` into the part inside `selected` namespaces (all if `None`)
/// and the part outside, which a partial pull leaves untouched.
fn split(existing: &Project, selected: Option<&[String]>) -> (Project, Project) {
    let mut scope = existing.clone();
    let mut kept = Project::new(existing.name.clone());
    let Some(selected) = selected else {
        return (scope, kept);
    };
    let inside: std::collections::BTreeSet<Id> = existing
        .namespaces
        .iter()
        .filter(|n| selected.contains(&n.name))
        .map(|n| n.id)
        .collect();
    scope.domains = None;
    scope.namespaces.retain(|n| {
        let keep = inside.contains(&n.id);
        if !keep {
            kept.namespaces.push(n.clone());
        }
        keep
    });
    scope.types.retain(|t| {
        let keep = inside.contains(&t.namespace);
        if !keep {
            kept.types.push(t.clone());
        }
        keep
    });
    scope.entities.retain(|e| {
        let keep = inside.contains(&e.namespace);
        if !keep {
            kept.entities.push(e.clone());
        }
        keep
    });
    (scope, kept)
}

/// Merges `fresh` into the identity of `existing`. With `selected`, only those
/// namespaces are reconciled; everything else (including its catalog refs from
/// `existing_refs`) is kept as it is.
pub fn reconcile(
    existing: &Project,
    fresh: Introspection,
    selected: Option<&[String]>,
    existing_refs: &CatalogRefs,
) -> Reconciled {
    let Introspection {
        mut project,
        mut diagnostics,
        catalog_refs,
        external_foreign_keys,
    } = fresh;
    let (scope, kept) = split(existing, selected);
    let old = keyed(&scope);
    let new = keyed(&project);
    let old_by_oid = by_oid(&old, existing_refs);

    let mut map: BTreeMap<Id, Id> = BTreeMap::new();
    let mut taken: BTreeSet<Id> = BTreeSet::new();
    for (k, new_id) in &by_oid(&new, &catalog_refs) {
        if let Some(old_id) = old_by_oid.get(k) {
            map.insert(*new_id, *old_id);
            taken.insert(*old_id);
        }
    }
    for (k, new_id) in &new {
        if map.contains_key(new_id) {
            continue;
        }
        if let Some(old_id) = old.get(k).filter(|id| !taken.contains(id)) {
            map.insert(*new_id, *old_id);
            taken.insert(*old_id);
        }
    }

    let m = |id: Id| map.get(&id).copied().unwrap_or(id);
    remap_project(&mut project, &m);
    for d in &mut diagnostics {
        d.target = d.target.map(m);
    }
    let mut refs: BTreeMap<Id, CatalogRef> =
        catalog_refs.into_iter().map(|(id, r)| (m(id), r)).collect();

    // Foreign keys to tables that were not read: resolve by name against the
    // pulled namespaces and the untouched rest of the project.
    let ns_names: BTreeMap<Id, String> = project
        .namespaces
        .iter()
        .chain(&kept.namespaces)
        .map(|n| (n.id, n.name.clone()))
        .collect();
    for ext in external_foreign_keys {
        let owner = m(ext.owner);
        let mut fk = ext.foreign_key;
        let placeholder = fk.id;
        let target = project
            .entities
            .iter()
            .chain(&kept.entities)
            .find(|e| {
                e.name == ext.target_entity
                    && ns_names.get(&e.namespace) == Some(&ext.target_namespace)
            })
            .and_then(|e| {
                let ids: Option<Vec<Id>> = ext
                    .target_fields
                    .iter()
                    .map(|n| e.fields.iter().find(|f| &f.name == n).map(|f| f.id))
                    .collect();
                ids.map(|ids| (e.id, ids))
            });
        let owner_entity = project
            .entities
            .iter_mut()
            .find(|e| e.id == owner)
            .expect("external foreign keys belong to pulled entities");
        let fk_ref = refs
            .remove(&placeholder)
            .expect("external foreign keys have a catalog ref");
        let qualified = fk_ref.qualified_name.clone();
        match target {
            Some((entity, fields)) => {
                fk.fields.iter_mut().for_each(|f| *f = m(*f));
                fk.target_entity = entity;
                fk.target_fields = fields;
                let key = (
                    "foreign key",
                    key(&[
                        ns_names
                            .get(&owner_entity.namespace)
                            .map_or("", String::as_str),
                        &owner_entity.name,
                        &fk.name,
                    ]),
                );
                let by_catalog = (fk_ref.oid != 0)
                    .then(|| old_by_oid.get(&("foreign key", fk_ref.oid, None)))
                    .flatten();
                if let Some(old_id) = by_catalog.or_else(|| old.get(&key)) {
                    fk.id = *old_id;
                    taken.insert(*old_id);
                }
                refs.insert(fk.id, fk_ref);
                owner_entity.foreign_keys.push(fk);
            }
            None => {
                let mut d = Diagnostic::new(
                    "DB-INT-002",
                    databee_model::Severity::Warning,
                    format!(
                        "foreign key {qualified} references a table that is not captured; skipped"
                    ),
                );
                d.target = Some(owner_entity.namespace);
                diagnostics.push(d);
            }
        }
    }

    let mut removed: BTreeMap<&'static str, usize> = BTreeMap::new();
    for ((kind, _), id) in &old {
        if !taken.contains(id) {
            *removed.entry(*kind).or_default() += 1;
        }
    }

    // A foreign key outside the pulled namespaces must not point at something
    // this partial pull removed.
    let alive: BTreeMap<Id, &Entity> = project
        .entities
        .iter()
        .chain(&kept.entities)
        .map(|e| (e.id, e))
        .collect();
    let old_ns: BTreeMap<Id, &str> = existing
        .namespaces
        .iter()
        .map(|n| (n.id, n.name.as_str()))
        .collect();
    let old_entity = |id: Id| existing.entities.iter().find(|e| e.id == id);
    let old_name = |e: &Entity| format!("{}.{}", old_ns.get(&e.namespace).unwrap_or(&""), e.name);
    for owner in &kept.entities {
        for fk in &owner.foreign_keys {
            let gone = match alive.get(&fk.target_entity) {
                None => old_entity(fk.target_entity).map(|t| format!("table {}", old_name(t))),
                Some(target) => fk
                    .target_fields
                    .iter()
                    .find(|f| !target.fields.iter().any(|x| x.id == **f))
                    .and_then(|f| {
                        let old = old_entity(target.id)?;
                        let column = old.fields.iter().find(|x| x.id == *f)?;
                        Some(format!("column {}.{}", old_name(old), column.name))
                    }),
            };
            if let Some(gone) = gone {
                diagnostics.push(
                    Diagnostic::error(
                        "DB-INT-004",
                        format!(
                            "foreign key {}.{} references {gone}, which no longer exists in the database; \
                             run `databee pull` without --schema to refresh all namespaces",
                            old_name(owner),
                            fk.name
                        ),
                    )
                    .with_target(fk.id),
                );
            }
        }
    }

    // The database knows nothing of a `sensitive` mark; it stays with the field.
    fn sensitive_ids(fs: &[Field], out: &mut BTreeSet<Id>) {
        for f in fs {
            if f.sensitive {
                out.insert(f.id);
            }
            sensitive_ids(&f.children, out);
        }
    }
    fn mark_sensitive(fs: &mut [Field], ids: &BTreeSet<Id>) {
        for f in fs {
            f.sensitive |= ids.contains(&f.id);
            mark_sensitive(&mut f.children, ids);
        }
    }
    let mut sensitive = BTreeSet::new();
    for e in &existing.entities {
        sensitive_ids(&e.fields, &mut sensitive);
    }
    for e in &mut project.entities {
        mark_sensitive(&mut e.fields, &sensitive);
    }

    // Keep what a partial pull did not touch.
    let kept_ids: std::collections::BTreeSet<Id> = keyed(&kept).into_values().collect();
    for (id, r) in existing_refs {
        if kept_ids.contains(id) {
            refs.insert(*id, r.clone());
        }
    }
    project.namespaces.extend(kept.namespaces);
    project.types.extend(kept.types);
    project.entities.extend(kept.entities);

    project.name = existing.name.clone();
    project.format_version = existing.format_version;
    project.domains = existing.domains.clone().map(|mut overlay| {
        let alive: std::collections::BTreeSet<Id> = project.entities.iter().map(|e| e.id).collect();
        for d in &mut overlay.domains {
            d.entities.retain(|id| alive.contains(id));
        }
        overlay
    });
    project.canonicalize();

    let total: usize = removed.values().sum();
    if total > 0 {
        let detail: Vec<String> = removed.iter().map(|(k, n)| format!("{n} {k}")).collect();
        diagnostics.push(Diagnostic::new(
            "DB-INT-003",
            databee_model::Severity::Info,
            format!(
                "removed {} that no longer exist in the database ({})",
                databee_model::counted(total, "object", "objects"),
                detail.join(", ")
            ),
        ));
    }
    Reconciled {
        project,
        refs,
        diagnostics,
        removed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use databee_model::{
        Entity, EntityKind, Extensions, IdGen, IntBits, Meta, Namespace, SeqIdGen,
    };

    fn field(ids: &mut SeqIdGen, name: &str) -> Field {
        Field {
            optional: false,
            sensitive: false,
            id: ids.next_id(),
            name: name.into(),
            ty: LogicalType::Int { bits: IntBits::B32 },
            nullable: false,
            default: None,
            comment: None,
            children: vec![],
            meta: Meta::default(),
            extensions: Extensions::default(),
        }
    }

    /// One namespace `public` with one entity whose fields are `fields`.
    fn project(ids: &mut SeqIdGen, entity: &str, fields: &[&str]) -> Project {
        let mut p = Project::new("p");
        let ns = ids.next_id();
        p.namespaces.push(Namespace {
            id: ns,
            name: "public".into(),
            comment: None,
            extensions: Extensions::default(),
        });
        let fields = fields.iter().map(|n| field(ids, n)).collect();
        p.entities.push(Entity {
            id: ids.next_id(),
            namespace: ns,
            name: entity.into(),
            kind: EntityKind::Table,
            comment: None,
            fields,
            primary_key: None,
            unique_keys: vec![],
            foreign_keys: vec![],
            checks: vec![],
            indexes: vec![],
            meta: Meta::default(),
            extensions: Extensions::default(),
        });
        p
    }

    fn fresh(p: Project) -> Introspection {
        Introspection {
            project: p,
            diagnostics: vec![],
            catalog_refs: CatalogRefs::new(),
            external_foreign_keys: vec![],
        }
    }

    #[test]
    fn same_names_keep_ids_and_others_get_new_ones() {
        let mut ids = SeqIdGen::new();
        let old = project(&mut ids, "t", &["a", "b"]);
        let new = project(&mut ids, "t", &["a", "c"]);
        let new_c = new.entities[0].fields[1].id;
        let r = reconcile(&old, fresh(new), None, &CatalogRefs::new());
        let e = &r.project.entities[0];
        assert_eq!(e.id, old.entities[0].id);
        assert_eq!(r.project.namespaces[0].id, old.namespaces[0].id);
        assert_eq!(e.namespace, old.namespaces[0].id);
        assert_eq!(e.fields[0].id, old.entities[0].fields[0].id);
        assert_eq!(e.fields[1].id, new_c);
        assert_eq!(r.removed.get("field"), Some(&1));
        assert!(r.diagnostics.iter().any(|d| d.rule_id == "DB-INT-003"));
    }

    #[test]
    fn missing_entities_are_removed_and_counted() {
        let mut ids = SeqIdGen::new();
        let old = project(&mut ids, "gone", &["a"]);
        let new = project(&mut ids, "other", &["a"]);
        let r = reconcile(&old, fresh(new), None, &CatalogRefs::new());
        assert_eq!(r.project.entities.len(), 1);
        assert_eq!(r.project.entities[0].name, "other");
        assert_eq!(r.removed.get("entity"), Some(&1));
        assert_eq!(r.removed.get("field"), Some(&1));
        assert_eq!(r.removed.get("namespace"), None);
    }

    #[test]
    fn a_sensitive_mark_survives_a_pull() {
        let mut ids = SeqIdGen::new();
        let mut old = project(&mut ids, "t", &["a", "b"]);
        old.entities[0].fields[1].sensitive = true;
        let new = project(&mut ids, "t", &["a", "b"]);
        let r = reconcile(&old, fresh(new), None, &CatalogRefs::new());
        let fields = &r.project.entities[0].fields;
        assert!(!fields[0].sensitive);
        assert!(fields[1].sensitive);
    }

    #[test]
    fn identical_projects_reconcile_to_themselves() {
        let mut ids = SeqIdGen::new();
        let old = project(&mut ids, "t", &["a", "b"]);
        let new = project(&mut ids, "t", &["a", "b"]);
        let r = reconcile(&old, fresh(new), None, &CatalogRefs::new());
        assert_eq!(r.project, old);
        assert!(r.removed.is_empty());
        assert!(r.diagnostics.is_empty());
    }
}
