//! ID based diff: what changed between two stages of the same model.
//!
//! Objects are matched by model ID. Constraints and indexes whose IDs differ
//! (an offline model against a pulled one) are matched by name, and by
//! structure if either name is generated. A removed and an added table (or
//! column) that look alike become a `PossibleRename`; that is a decision for a
//! human, never an automatic rename. Nested fields (children of object types)
//! are not compared, since PostgreSQL has no such columns.

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{
    Check, Entity, EntityKind, Field, ForeignKey, Id, Index, IndexPart, Key, Project, TypeDef,
    TypeKind,
};

use crate::{Names, Props, expr, ext_props, render_type};

/// Table or column pairs of removed and added objects with at least this
/// similarity are reported as `PossibleRename`.
pub const RENAME_THRESHOLD: f64 = 0.7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectKind {
    Namespace,
    Type,
    Entity,
    Field,
    PrimaryKey,
    UniqueKey,
    ForeignKey,
    Check,
    Index,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Add,
    Remove,
    Rename {
        from: String,
        to: String,
    },
    Modify {
        path: String,
        old: Option<String>,
        new: Option<String>,
    },
    /// A removed and an added object that look alike. `Change::object` is `removed`.
    PossibleRename {
        removed: Id,
        added: Id,
        score: f64,
    },
}

impl Op {
    fn rank(&self) -> u8 {
        match self {
            Op::Add => 0,
            Op::Remove => 1,
            Op::Rename { .. } => 2,
            Op::Modify { .. } => 3,
            Op::PossibleRename { .. } => 4,
        }
    }
}

/// `object` is the ID in the old project, except for `Add` (ID in the new project).
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub object: Id,
    pub kind: ObjectKind,
    pub op: Op,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangeSet {
    pub changes: Vec<Change>,
    /// Matched objects of all kinds: ID in the old project to ID in the new one.
    pub matches: BTreeMap<Id, Id>,
}

impl ChangeSet {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter()
    }

    /// The counterpart in the new project of an object of the old project.
    pub fn counterpart(&self, old: Id) -> Option<Id> {
        self.matches.get(&old).copied()
    }
}

/// Pairs that are known to be the same object although their IDs differ
/// (confirmed renames); `(old, new)`.
#[derive(Clone, Debug, Default)]
pub struct Forced {
    pub entities: Vec<(Id, Id)>,
    pub fields: Vec<(Id, Id)>,
}

/// Changes from `old` to `new`.
pub fn diff(old: &Project, new: &Project) -> ChangeSet {
    diff_with(old, new, &Forced::default())
}

/// Like `diff`, with confirmed renames treated as the same object.
pub fn diff_with(old: &Project, new: &Project, forced: &Forced) -> ChangeSet {
    let mut cx = Cx {
        on: Names::of(old),
        nn: Names::of(new),
        out: ChangeSet::default(),
    };
    cx.namespaces(old, new);
    cx.types(old, new);
    cx.entities(old, new, forced);
    cx.out.changes.sort_by(|a, b| {
        (a.kind, a.op.rank(), a.object, path(&a.op)).cmp(&(
            b.kind,
            b.op.rank(),
            b.object,
            path(&b.op),
        ))
    });
    cx.out
}

fn path(op: &Op) -> &str {
    match op {
        Op::Modify { path, .. } => path,
        _ => "",
    }
}

/// How ids and names are written into comparable properties.
struct Render<'a> {
    names: &'a Names,
    /// Translates old IDs to new ones; `None` writes IDs as they are.
    translate: Option<&'a BTreeMap<Id, Id>>,
}

impl Render<'_> {
    fn id(&self, id: &Id) -> String {
        match self.translate {
            Some(m) => m
                .get(id)
                .map_or_else(|| format!("?{id}"), ToString::to_string),
            None => id.to_string(),
        }
    }

    /// Fields, entities and namespaces: names for display, IDs for comparison.
    fn field(&self, id: &Id) -> String {
        if self.names.fields.is_empty() {
            self.id(id)
        } else {
            self.names.field(id)
        }
    }

    fn fields(&self, ids: &[Id]) -> String {
        let v: Vec<String> = ids.iter().map(|i| self.field(i)).collect();
        format!("({})", v.join(", "))
    }

    fn entity(&self, id: &Id) -> String {
        if self.names.entities.is_empty() {
            self.id(id)
        } else {
            self.names.entity(id)
        }
    }

    fn ty(&self, ty: &databee_model::LogicalType) -> String {
        render_type(ty, self.names)
    }
}

trait Item {
    fn id(&self) -> Id;
    fn name(&self) -> String;
    fn generated(&self) -> bool;
    /// All properties but the name.
    fn props(&self, r: &Render) -> Props;
}

impl Item for Key {
    fn id(&self) -> Id {
        self.id
    }
    fn name(&self) -> String {
        self.name.clone().unwrap_or_default()
    }
    fn generated(&self) -> bool {
        self.name_generated
    }
    fn props(&self, r: &Render) -> Props {
        let mut p = Props::new();
        p.insert("columns".into(), r.fields(&self.fields));
        ext_props(&mut p, &self.extensions, &[]);
        p
    }
}

impl Item for ForeignKey {
    fn id(&self) -> Id {
        self.id
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn generated(&self) -> bool {
        self.name_generated
    }
    fn props(&self, r: &Render) -> Props {
        let mut p = Props::new();
        p.insert("columns".into(), r.fields(&self.fields));
        p.insert("references".into(), r.entity(&self.target_entity));
        p.insert("target_columns".into(), r.fields(&self.target_fields));
        p.insert("on_delete".into(), format!("{:?}", self.on_delete));
        p.insert("on_update".into(), format!("{:?}", self.on_update));
        if self.meta.origin == databee_model::Origin::Inferred {
            p.insert("origin".into(), "inferred".into());
        }
        ext_props(&mut p, &self.extensions, &[]);
        p
    }
}

impl Item for Check {
    fn id(&self) -> Id {
        self.id
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn generated(&self) -> bool {
        self.name_generated
    }
    fn props(&self, _: &Render) -> Props {
        let mut p = Props::new();
        p.insert("expr".into(), expr(&self.expr));
        ext_props(&mut p, &self.extensions, &[]);
        p
    }
}

impl Item for Index {
    fn id(&self) -> Id {
        self.id
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn generated(&self) -> bool {
        self.name_generated
    }
    fn props(&self, r: &Render) -> Props {
        let parts: Vec<String> = self
            .parts
            .iter()
            .map(|p| match p {
                IndexPart::Field(id) => r.field(id),
                IndexPart::Expr(e) => format!("expr:{}", expr(e)),
            })
            .collect();
        let mut p = Props::new();
        p.insert("unique".into(), self.unique.to_string());
        p.insert("parts".into(), format!("({})", parts.join(", ")));
        if let Some(pred) = &self.predicate {
            p.insert("predicate".into(), expr(pred));
        }
        ext_props(&mut p, &self.extensions, &["definition"]);
        p
    }
}

fn field_props(f: &Field, r: &Render) -> Props {
    let mut p = Props::new();
    p.insert("type".into(), r.ty(&f.ty));
    p.insert("nullable".into(), f.nullable.to_string());
    if f.optional {
        p.insert("optional".into(), "true".into());
    }
    if f.sensitive {
        p.insert("sensitive".into(), "true".into());
    }
    if let Some(d) = &f.default {
        p.insert("default".into(), expr(d));
    }
    if let Some(c) = &f.comment {
        p.insert("comment".into(), c.clone());
    }
    ext_props(&mut p, &f.extensions, &[]);
    p
}

fn entity_props(e: &Entity, n: &Names) -> Props {
    let mut p = Props::new();
    p.insert("kind".into(), format!("{:?}", e.kind));
    p.insert(
        "namespace".into(),
        n.namespaces
            .get(&e.namespace)
            .cloned()
            .unwrap_or_else(|| e.namespace.to_string()),
    );
    if let Some(c) = &e.comment {
        p.insert("comment".into(), c.clone());
    }
    ext_props(&mut p, &e.extensions, &[]);
    p
}

fn type_props(t: &TypeDef, n: &Names) -> Props {
    let mut p = Props::new();
    match &t.kind {
        TypeKind::Enum { values } => {
            p.insert("kind".into(), "enum".into());
            p.insert("values".into(), format!("{values:?}"));
        }
        TypeKind::Domain { base, check } => {
            p.insert("kind".into(), "domain".into());
            p.insert("base".into(), render_type(base, n));
            if let Some(c) = check {
                p.insert("check".into(), expr(c));
            }
        }
    }
    p.insert(
        "namespace".into(),
        n.namespaces
            .get(&t.namespace)
            .cloned()
            .unwrap_or_else(|| t.namespace.to_string()),
    );
    ext_props(&mut p, &t.extensions, &[]);
    p
}

struct Cx {
    on: Names,
    nn: Names,
    out: ChangeSet,
}

struct Paired {
    pairs: Vec<(usize, usize)>,
    removed: Vec<usize>,
    added: Vec<usize>,
}

impl Cx {
    fn push(&mut self, object: Id, kind: ObjectKind, op: Op) {
        self.out.changes.push(Change { object, kind, op });
    }

    fn modify_props(
        &mut self,
        kind: ObjectKind,
        object: Id,
        (ko, kn): (&Props, &Props),
        (do_, dn): (&Props, &Props),
    ) {
        let keys: BTreeSet<&String> = ko.keys().chain(kn.keys()).collect();
        for k in keys {
            if ko.get(k) != kn.get(k) {
                self.push(
                    object,
                    kind,
                    Op::Modify {
                        path: k.clone(),
                        old: do_.get(k).cloned(),
                        new: dn.get(k).cloned(),
                    },
                );
            }
        }
    }

    fn namespaces(&mut self, old: &Project, new: &Project) {
        let new_by_id: BTreeMap<Id, _> = new.namespaces.iter().map(|n| (n.id, n)).collect();
        let mut seen = BTreeSet::new();
        for o in &old.namespaces {
            let Some(n) = new_by_id.get(&o.id) else {
                self.push(o.id, ObjectKind::Namespace, Op::Remove);
                continue;
            };
            seen.insert(n.id);
            self.out.matches.insert(o.id, n.id);
            if o.name != n.name {
                self.push(
                    o.id,
                    ObjectKind::Namespace,
                    Op::Rename {
                        from: o.name.clone(),
                        to: n.name.clone(),
                    },
                );
            }
            let props = |ns: &databee_model::Namespace| {
                let mut p = Props::new();
                if let Some(c) = &ns.comment {
                    p.insert("comment".into(), c.clone());
                }
                ext_props(&mut p, &ns.extensions, &[]);
                p
            };
            let (po, pn) = (props(o), props(n));
            self.modify_props(ObjectKind::Namespace, o.id, (&po, &pn), (&po, &pn));
        }
        for n in &new.namespaces {
            if !seen.contains(&n.id) {
                self.push(n.id, ObjectKind::Namespace, Op::Add);
            }
        }
    }

    fn types(&mut self, old: &Project, new: &Project) {
        let new_by_id: BTreeMap<Id, &TypeDef> = new.types.iter().map(|t| (t.id, t)).collect();
        let mut seen = BTreeSet::new();
        let key = Names::default();
        for o in &old.types {
            let Some(n) = new_by_id.get(&o.id) else {
                self.push(o.id, ObjectKind::Type, Op::Remove);
                continue;
            };
            seen.insert(n.id);
            self.out.matches.insert(o.id, n.id);
            if o.name != n.name {
                self.push(
                    o.id,
                    ObjectKind::Type,
                    Op::Rename {
                        from: o.name.clone(),
                        to: n.name.clone(),
                    },
                );
            }
            self.modify_props(
                ObjectKind::Type,
                o.id,
                (&type_props(o, &key), &type_props(n, &key)),
                (&type_props(o, &self.on), &type_props(n, &self.nn)),
            );
        }
        for n in &new.types {
            if !seen.contains(&n.id) {
                self.push(n.id, ObjectKind::Type, Op::Add);
            }
        }
    }

    fn entities(&mut self, old: &Project, new: &Project, forced: &Forced) {
        let old_by_id: BTreeMap<Id, &Entity> = old.entities.iter().map(|e| (e.id, e)).collect();
        let new_by_id: BTreeMap<Id, &Entity> = new.entities.iter().map(|e| (e.id, e)).collect();
        let mut pairs: Vec<(&Entity, &Entity)> = Vec::new();
        let mut used_new = BTreeSet::new();
        for (id, o) in &old_by_id {
            if let Some(n) = new_by_id.get(id) {
                pairs.push((o, n));
                used_new.insert(n.id);
            }
        }
        for (o, n) in &forced.entities {
            if let (Some(o), Some(n)) = (old_by_id.get(o), new_by_id.get(n))
                && !self.out.matches.contains_key(&o.id)
                && !pairs.iter().any(|(po, _)| po.id == o.id)
                && !used_new.contains(&n.id)
            {
                pairs.push((o, n));
                used_new.insert(n.id);
            }
        }
        let matched_old: BTreeSet<Id> = pairs.iter().map(|(o, _)| o.id).collect();
        let removed: Vec<&Entity> = old
            .entities
            .iter()
            .filter(|e| !matched_old.contains(&e.id))
            .collect();
        let added: Vec<&Entity> = new
            .entities
            .iter()
            .filter(|e| !used_new.contains(&e.id))
            .collect();
        for e in &removed {
            self.push(e.id, ObjectKind::Entity, Op::Remove);
        }
        for e in &added {
            self.push(e.id, ObjectKind::Entity, Op::Add);
        }
        self.possible_entity_renames(&removed, &added);

        for (o, n) in &pairs {
            self.out.matches.insert(o.id, n.id);
        }
        for (o, n) in &pairs {
            self.entity_and_fields(o, n, forced);
        }
        for (o, n) in &pairs {
            self.constraints(o, n);
        }
    }

    fn possible_entity_renames(&mut self, removed: &[&Entity], added: &[&Entity]) {
        let signature = |e: &Entity| -> BTreeSet<(String, String)> {
            e.fields
                .iter()
                .map(|f| (f.name.clone(), render_type(&f.ty, &Names::default())))
                .collect()
        };
        let mut candidates = Vec::new();
        for r in removed.iter().filter(|e| e.kind == EntityKind::Table) {
            for a in added
                .iter()
                .filter(|e| e.kind == EntityKind::Table && e.namespace == r.namespace)
            {
                let score = jaccard(&signature(r), &signature(a));
                if score >= RENAME_THRESHOLD {
                    candidates.push((score, r.id, a.id));
                }
            }
        }
        self.greedy_possible(ObjectKind::Entity, candidates);
    }

    /// Best score first; every object takes part in at most one pair.
    fn greedy_possible(&mut self, kind: ObjectKind, mut candidates: Vec<(f64, Id, Id)>) {
        candidates.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .expect("scores are numbers")
                .then(a.1.cmp(&b.1))
                .then(a.2.cmp(&b.2))
        });
        let (mut used_r, mut used_a) = (BTreeSet::new(), BTreeSet::new());
        for (score, r, a) in candidates {
            if used_r.contains(&r) || used_a.contains(&a) {
                continue;
            }
            used_r.insert(r);
            used_a.insert(a);
            self.push(
                r,
                kind,
                Op::PossibleRename {
                    removed: r,
                    added: a,
                    score,
                },
            );
        }
    }

    fn entity_and_fields(&mut self, o: &Entity, n: &Entity, forced: &Forced) {
        if o.name != n.name {
            self.push(
                o.id,
                ObjectKind::Entity,
                Op::Rename {
                    from: o.name.clone(),
                    to: n.name.clone(),
                },
            );
        }
        let key = Names::default();
        self.modify_props(
            ObjectKind::Entity,
            o.id,
            (&entity_props(o, &key), &entity_props(n, &key)),
            (&entity_props(o, &self.on), &entity_props(n, &self.nn)),
        );

        let new_by_id: BTreeMap<Id, &Field> = n.fields.iter().map(|f| (f.id, f)).collect();
        let mut pairs: Vec<(&Field, &Field)> = Vec::new();
        let mut used_new = BTreeSet::new();
        for f in &o.fields {
            if let Some(nf) = new_by_id.get(&f.id) {
                pairs.push((f, nf));
                used_new.insert(nf.id);
            }
        }
        for (fo, fnw) in &forced.fields {
            let of = o.fields.iter().find(|f| f.id == *fo);
            if let (Some(of), Some(nf)) = (of, new_by_id.get(fnw))
                && !pairs.iter().any(|(p, _)| p.id == of.id)
                && !used_new.contains(&nf.id)
            {
                pairs.push((of, nf));
                used_new.insert(nf.id);
            }
        }
        // A confirmed table rename (the table was dropped and created again, so its
        // columns have new IDs): columns with the same name are the same column.
        if forced.entities.iter().any(|(fo, _)| *fo == o.id) {
            for f in &o.fields {
                if pairs.iter().any(|(p, _)| p.id == f.id) {
                    continue;
                }
                if let Some(nf) = n
                    .fields
                    .iter()
                    .find(|x| x.name == f.name && !used_new.contains(&x.id))
                {
                    pairs.push((f, nf));
                    used_new.insert(nf.id);
                }
            }
        }
        let matched_old: BTreeSet<Id> = pairs.iter().map(|(f, _)| f.id).collect();
        let removed: Vec<&Field> = o
            .fields
            .iter()
            .filter(|f| !matched_old.contains(&f.id))
            .collect();
        let added: Vec<&Field> = n
            .fields
            .iter()
            .filter(|f| !used_new.contains(&f.id))
            .collect();
        for f in &removed {
            self.push(f.id, ObjectKind::Field, Op::Remove);
        }
        for f in &added {
            self.push(f.id, ObjectKind::Field, Op::Add);
        }
        // One removed and one added column of the same type look like a rename.
        let by_type = |fs: &[&Field]| {
            let mut m: BTreeMap<String, Vec<Id>> = BTreeMap::new();
            for f in fs {
                m.entry(render_type(&f.ty, &key)).or_default().push(f.id);
            }
            m
        };
        let (rm, ad) = (by_type(&removed), by_type(&added));
        let candidates: Vec<(f64, Id, Id)> = rm
            .iter()
            .filter_map(|(ty, r)| match (r.as_slice(), ad.get(ty)?.as_slice()) {
                ([r], [a]) => Some((1.0, *r, *a)),
                _ => None,
            })
            .collect();
        self.greedy_possible(ObjectKind::Field, candidates);

        for (of, nf) in pairs {
            self.out.matches.insert(of.id, nf.id);
            if of.name != nf.name {
                self.push(
                    of.id,
                    ObjectKind::Field,
                    Op::Rename {
                        from: of.name.clone(),
                        to: nf.name.clone(),
                    },
                );
            }
            let (rk, rn) = (
                Render {
                    names: &key,
                    translate: None,
                },
                Render {
                    names: &self.on,
                    translate: None,
                },
            );
            let rnn = Render {
                names: &self.nn,
                translate: None,
            };
            let (ko, kn) = (field_props(of, &rk), field_props(nf, &rk));
            let (d_o, d_n) = (field_props(of, &rn), field_props(nf, &rnn));
            self.modify_props(ObjectKind::Field, of.id, (&ko, &kn), (&d_o, &d_n));
        }
    }

    fn constraints(&mut self, o: &Entity, n: &Entity) {
        fn refs<T>(v: &[T]) -> Vec<&T> {
            v.iter().collect()
        }
        self.items(
            ObjectKind::PrimaryKey,
            &o.primary_key.iter().collect::<Vec<_>>(),
            &n.primary_key.iter().collect::<Vec<_>>(),
            true,
        );
        self.items(
            ObjectKind::UniqueKey,
            &refs(&o.unique_keys),
            &refs(&n.unique_keys),
            false,
        );
        self.items(
            ObjectKind::ForeignKey,
            &refs(&o.foreign_keys),
            &refs(&n.foreign_keys),
            false,
        );
        self.items(ObjectKind::Check, &refs(&o.checks), &refs(&n.checks), false);
        self.items(
            ObjectKind::Index,
            &refs(&o.indexes),
            &refs(&n.indexes),
            false,
        );
    }

    fn items<T: Item>(&mut self, kind: ObjectKind, old: &[&T], new: &[&T], single: bool) {
        let none = Names::default();
        let (paired, keys, displays) = {
            let key_old = Render {
                names: &none,
                translate: Some(&self.out.matches),
            };
            let key_new = Render {
                names: &none,
                translate: None,
            };
            let sig_old: Vec<String> = old.iter().map(|i| signature(&i.props(&key_old))).collect();
            let sig_new: Vec<String> = new.iter().map(|i| signature(&i.props(&key_new))).collect();
            let paired = if single && old.len() == 1 && new.len() == 1 {
                Paired {
                    pairs: vec![(0, 0)],
                    removed: vec![],
                    added: vec![],
                }
            } else {
                pair(old, new, &sig_old, &sig_new)
            };
            let disp_old = Render {
                names: &self.on,
                translate: None,
            };
            let disp_new = Render {
                names: &self.nn,
                translate: None,
            };
            let keys: Vec<(Props, Props)> = paired
                .pairs
                .iter()
                .map(|&(i, j)| (old[i].props(&key_old), new[j].props(&key_new)))
                .collect();
            let displays: Vec<(Props, Props)> = paired
                .pairs
                .iter()
                .map(|&(i, j)| (old[i].props(&disp_old), new[j].props(&disp_new)))
                .collect();
            (paired, keys, displays)
        };
        for &i in &paired.removed {
            self.push(old[i].id(), kind, Op::Remove);
        }
        for &j in &paired.added {
            self.push(new[j].id(), kind, Op::Add);
        }
        for (idx, &(i, j)) in paired.pairs.iter().enumerate() {
            let (o, n) = (old[i], new[j]);
            self.out.matches.insert(o.id(), n.id());
            if o.name() != n.name() && !o.generated() && !n.generated() {
                self.push(
                    o.id(),
                    kind,
                    Op::Rename {
                        from: o.name(),
                        to: n.name(),
                    },
                );
            }
            let (ko, kn) = &keys[idx];
            let (dop, dnp) = &displays[idx];
            self.modify_props(kind, o.id(), (ko, kn), (dop, dnp));
        }
    }
}

/// Order of passes: same ID, same name, then same structure if either name is generated.
fn pair<T: Item>(old: &[&T], new: &[&T], sig_old: &[String], sig_new: &[String]) -> Paired {
    let mut pairs = Vec::new();
    let mut used_old = BTreeSet::new();
    let mut used_new = BTreeSet::new();
    for (i, o) in old.iter().enumerate() {
        if let Some(j) = new.iter().position(|n| n.id() == o.id()) {
            pairs.push((i, j));
            used_old.insert(i);
            used_new.insert(j);
        }
    }
    for pass in 0..2 {
        for (i, o) in old.iter().enumerate() {
            if used_old.contains(&i) {
                continue;
            }
            let found = new.iter().enumerate().position(|(j, n)| {
                !used_new.contains(&j)
                    && if pass == 0 {
                        !o.name().is_empty() && o.name() == n.name()
                    } else {
                        (o.generated() || n.generated()) && sig_old[i] == sig_new[j]
                    }
            });
            if let Some(j) = found {
                pairs.push((i, j));
                used_old.insert(i);
                used_new.insert(j);
            }
        }
    }
    pairs.sort();
    Paired {
        removed: (0..old.len()).filter(|i| !used_old.contains(i)).collect(),
        added: (0..new.len()).filter(|j| !used_new.contains(j)).collect(),
        pairs,
    }
}

fn signature(p: &Props) -> String {
    p.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(";")
}

fn jaccard<T: Ord>(a: &BTreeSet<T>, b: &BTreeSet<T>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / union as f64
}
