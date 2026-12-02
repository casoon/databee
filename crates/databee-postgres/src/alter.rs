//! PostgreSQL ALTER plan from the changes between two project stages. Pure:
//! no driver, no database.
//!
//! Order: foreign keys that point at changed or dropped objects go first, then
//! indexes and constraints, then columns and tables. After that come renames,
//! new schemas, types and enum values, new tables, new columns, column
//! changes, constraints, foreign keys and finally indexes. Locks are kept
//! short: indexes are built concurrently, foreign keys and checks are added
//! `NOT VALID` and validated in a step of their own, `NOT NULL` goes through a
//! validated check.

use std::collections::{BTreeMap, BTreeSet};

use databee_diff::{ChangeSet, Forced, ObjectKind, Op, diff_with};
use databee_model::{
    Diagnostic, Entity, Field, Id, Key, LogicalType, Project, Severity, TypeDef, TypeKind, to_files,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ddl::{Ctx, emit_stages, literal, pg, quote};
use crate::sequence;

pub const BACKFILL_RULE: &str = "DB-ALT-001";
pub const ENUM_RULE: &str = "DB-ALT-002";
pub const POSSIBLE_RENAME_RULE: &str = "DB-ALT-003";
pub const DRIFT_RULE: &str = "DB-ALT-004";
pub const UNSUPPORTED_RULE: &str = "DB-ALT-005";
pub const RENAME_ARG_RULE: &str = "DB-ALT-006";
/// The database differs from the source model of the plan (found by `plan apply`).
/// A new column is not last in the model, but PostgreSQL appends it (Info).
pub const APPEND_COLUMN_RULE: &str = "DB-ALT-008";
pub const PRE_DRIFT_RULE: &str = "DB-ALT-007";

/// PostgreSQL lock the step takes on the table it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockLevel {
    AccessExclusive,
    ShareUpdateExclusive,
    ShareRowExclusive,
    None,
}

impl LockLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LockLevel::AccessExclusive => "ACCESS EXCLUSIVE",
            LockLevel::ShareUpdateExclusive => "SHARE UPDATE EXCLUSIVE",
            LockLevel::ShareRowExclusive => "SHARE ROW EXCLUSIVE",
            LockLevel::None => "none",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// One statement without a trailing semicolon.
    pub sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<Id>,
    /// False if the statement cannot (or should not) run inside a transaction block.
    pub transactional: bool,
    pub lock: LockLevel,
    pub destructive: bool,
    pub rewrite: bool,
    pub backfill_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Step {
    fn new(sql: impl Into<String>) -> Step {
        Step {
            sql: sql.into(),
            object: None,
            transactional: true,
            lock: LockLevel::None,
            destructive: false,
            rewrite: false,
            backfill_required: false,
            note: None,
        }
    }

    fn lock(mut self, lock: LockLevel) -> Step {
        self.lock = lock;
        self
    }

    fn object(mut self, id: Id) -> Step {
        self.object = Some(id);
        self
    }

    fn outside_transaction(mut self) -> Step {
        self.transactional = false;
        self
    }

    fn destructive(mut self) -> Step {
        self.destructive = true;
        self
    }

    fn note(mut self, note: impl Into<String>) -> Step {
        self.note = Some(note.into());
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlterOptions {
    /// Confirmed renames as `(old, new)` qualified names: `schema.table` or `schema.table.column`.
    pub renames: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlterPlan {
    pub from_hash: String,
    pub to_hash: String,
    pub steps: Vec<Step>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Consecutive steps that run together: one transaction, or one step outside of any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepGroup {
    pub steps: std::ops::Range<usize>,
    pub transactional: bool,
}

impl AlterPlan {
    /// False if an error diagnostic forbids applying the plan.
    pub fn is_applicable(&self) -> bool {
        !self.diagnostics.iter().any(Diagnostic::is_error)
    }

    pub fn groups(&self) -> Vec<StepGroup> {
        let mut groups: Vec<StepGroup> = Vec::new();
        for (i, step) in self.steps.iter().enumerate() {
            match groups.last_mut() {
                Some(g) if g.transactional && step.transactional => g.steps.end = i + 1,
                _ => groups.push(StepGroup {
                    steps: i..i + 1,
                    transactional: step.transactional,
                }),
            }
        }
        groups
    }

    /// The script: transactional groups in `BEGIN; ... COMMIT;`, the others on their own.
    pub fn to_script(&self) -> String {
        let mut out = String::from("-- databee ALTER plan\n");
        out.push_str(&format!(
            "-- from model {}\n-- to model   {}\n",
            self.from_hash, self.to_hash
        ));
        for (title, pick) in [
            (
                "Destructive",
                (|s: &Step| s.destructive) as fn(&Step) -> bool,
            ),
            ("Rewrites the table", |s: &Step| s.rewrite),
            ("Needs a backfill", |s: &Step| s.backfill_required),
        ] {
            let hits: Vec<(usize, &Step)> = self
                .steps
                .iter()
                .enumerate()
                .filter(|(_, s)| pick(s))
                .collect();
            if hits.is_empty() {
                continue;
            }
            out.push_str(&format!("-- {title}:\n"));
            for (i, s) in hits {
                out.push_str(&format!("--   step {}: {}\n", i + 1, first_line(&s.sql)));
            }
        }
        for g in self.groups() {
            out.push('\n');
            if g.transactional {
                out.push_str("BEGIN;\n");
            }
            for step in &self.steps[g.steps] {
                out.push_str(&step.sql);
                out.push_str(";\n");
            }
            if g.transactional {
                out.push_str("COMMIT;\n");
            }
        }
        out
    }
}

fn first_line(sql: &str) -> String {
    let line = sql.lines().next().unwrap_or("");
    if line.chars().count() > 100 {
        let cut: String = line.chars().take(97).collect();
        format!("{cut}...")
    } else {
        line.to_owned()
    }
}

/// Fills in what PostgreSQL always reports and an offline model may leave out
/// (the access method of an index), so that a model can be compared with a database.
pub fn normalize_for_database(project: &mut Project) {
    for index in project
        .entities
        .iter_mut()
        .flat_map(|e| e.indexes.iter_mut())
    {
        let ext = index
            .extensions
            .0
            .entry("postgres".to_owned())
            .or_insert_with(|| databee_model::Extension {
                version: crate::EXTENSION_VERSION,
                data: serde_json::json!({}),
            });
        if let Some(data) = ext.data.as_object_mut() {
            data.entry("method").or_insert_with(|| "btree".into());
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 over the canonical schema files of the project (not `project.toml`).
pub fn model_hash(project: &Project) -> String {
    let mut hasher = Sha256::new();
    match to_files(project) {
        Ok(files) => {
            for (path, content) in files
                .iter()
                .filter(|(p, _)| p.as_str().starts_with("schema/"))
            {
                hasher.update(path.as_str().as_bytes());
                hasher.update([0]);
                hasher.update(content.as_bytes());
                hasher.update([0]);
            }
        }
        Err(_) => hasher.update(b"invalid"),
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn find_entity<'a>(p: &'a Project, qualified: &str) -> Option<&'a Entity> {
    let (ns, name) = qualified.split_once('.')?;
    let ns = p.namespaces.iter().find(|n| n.name == ns)?;
    p.entities
        .iter()
        .find(|e| e.namespace == ns.id && e.name == name)
}

/// Resolves `--rename` pairs into forced matches; unresolvable ones become diagnostics.
fn resolve_renames(
    old: &Project,
    new: &Project,
    changes: &ChangeSet,
    opts: &AlterOptions,
    diags: &mut Vec<Diagnostic>,
) -> Forced {
    let mut forced = Forced::default();
    let removed: BTreeSet<Id> = changes
        .iter()
        .filter(|c| c.op == Op::Remove)
        .map(|c| c.object)
        .collect();
    let added: BTreeSet<Id> = changes
        .iter()
        .filter(|c| c.op == Op::Add)
        .map(|c| c.object)
        .collect();
    let mut bad = |old_name: &str, new_name: &str| {
        diags.push(Diagnostic::error(
            RENAME_ARG_RULE,
            format!(
                "--rename {old_name}={new_name}: no removed object `{old_name}` and added object `{new_name}` of the same kind"
            ),
        ));
    };
    let mut tables = Vec::new();
    let mut columns = Vec::new();
    for (o, n) in &opts.renames {
        match (o.matches('.').count(), n.matches('.').count()) {
            (1, 1) => tables.push((o, n)),
            (2, 2) => columns.push((o, n)),
            _ => bad(o, n),
        }
    }
    for (o, n) in tables {
        match (find_entity(old, o), find_entity(new, n)) {
            (Some(eo), Some(en)) if removed.contains(&eo.id) && added.contains(&en.id) => {
                forced.entities.push((eo.id, en.id));
            }
            _ => bad(o, n),
        }
    }
    for (o, n) in columns {
        let (to, co) = o.rsplit_once('.').expect("two dots");
        let (tn, cn) = n.rsplit_once('.').expect("two dots");
        let pair = (|| {
            let eo = find_entity(old, to)?;
            let en = find_entity(new, tn)?;
            let paired = changes.counterpart(eo.id) == Some(en.id)
                || forced.entities.contains(&(eo.id, en.id));
            let fo = eo.fields.iter().find(|f| f.name == co)?;
            let fnw = en.fields.iter().find(|f| f.name == cn)?;
            let unrelated = !en.fields.iter().any(|f| f.id == fo.id)
                && !eo.fields.iter().any(|f| f.id == fnw.id);
            (paired && unrelated).then_some((fo.id, fnw.id))
        })();
        match pair {
            Some(p) => forced.fields.push(p),
            None => bad(o, n),
        }
    }
    forced
}

/// Plans the ALTER steps that turn a database shaped like `old` into one shaped like `new`.
pub fn plan_alter(
    old: &Project,
    new: &Project,
    changes: &ChangeSet,
    opts: &AlterOptions,
) -> AlterPlan {
    let mut diagnostics = Vec::new();
    let forced = resolve_renames(old, new, changes, opts, &mut diagnostics);
    let changes = if forced.entities.is_empty() && forced.fields.is_empty() {
        changes.clone()
    } else {
        diff_with(old, new, &forced)
    };
    let mut planner = Planner::new(old, new, changes, diagnostics);
    planner.run();
    AlterPlan {
        from_hash: model_hash(old),
        to_hash: model_hash(new),
        steps: planner.steps,
        diagnostics: planner.diags,
    }
}

struct Planner<'a> {
    old: &'a Project,
    new: &'a Project,
    oc: Ctx<'a>,
    nc: Ctx<'a>,
    cs: ChangeSet,
    steps: Vec<Step>,
    diags: Vec<Diagnostic>,
    removed: BTreeSet<Id>,
    added: BTreeSet<Id>,
    renamed: BTreeMap<Id, (String, String)>,
    /// Old ID to the paths modified, renames excluded.
    modified: BTreeMap<Id, Vec<String>>,
    /// IDs (new project) of foreign keys dropped only to be created again.
    recreate_fks: BTreeSet<Id>,
    /// Kept entities: `(old, new)`.
    pairs: Vec<(&'a Entity, &'a Entity)>,
}

impl<'a> Planner<'a> {
    fn new(old: &'a Project, new: &'a Project, cs: ChangeSet, diags: Vec<Diagnostic>) -> Self {
        let mut p = Planner {
            old,
            new,
            oc: Ctx::new(old),
            nc: Ctx::new(new),
            cs,
            steps: Vec::new(),
            diags,
            removed: BTreeSet::new(),
            added: BTreeSet::new(),
            renamed: BTreeMap::new(),
            modified: BTreeMap::new(),
            recreate_fks: BTreeSet::new(),
            pairs: Vec::new(),
        };
        for c in &p.cs.changes {
            match &c.op {
                Op::Add => {
                    p.added.insert(c.object);
                }
                Op::Remove => {
                    p.removed.insert(c.object);
                }
                Op::Rename { from, to } => {
                    p.renamed.insert(c.object, (from.clone(), to.clone()));
                }
                Op::Modify { path, .. } => {
                    p.modified.entry(c.object).or_default().push(path.clone())
                }
                Op::PossibleRename { .. } => {}
            }
        }
        let new_by_id: BTreeMap<Id, &Entity> = new.entities.iter().map(|e| (e.id, e)).collect();
        p.pairs = old
            .entities
            .iter()
            .filter_map(|o| Some((o, *new_by_id.get(&p.cs.counterpart(o.id)?)?)))
            .collect();
        p
    }

    fn push(&mut self, step: Step) {
        self.steps.push(step);
    }

    fn error(&mut self, rule: &str, message: String, target: Option<Id>) {
        let mut d = Diagnostic::new(rule, Severity::Error, message);
        d.target = target;
        self.diags.push(d);
    }

    fn changed(&self, id: Id) -> bool {
        self.modified.contains_key(&id)
    }

    fn has_path(&self, id: Id, f: impl Fn(&str) -> bool) -> bool {
        self.modified
            .get(&id)
            .is_some_and(|ps| ps.iter().any(|p| f(p)))
    }

    fn type_changed(&self, field: Id) -> bool {
        self.has_path(field, is_type_path)
    }

    fn run(&mut self) {
        self.report_unsupported();
        self.report_possible_renames();
        self.drop_foreign_keys();
        self.drop_indexes();
        self.drop_constraints();
        self.drop_columns();
        self.drop_tables();
        self.renames();
        self.create_namespaces_and_types();
        self.create_tables();
        self.add_columns();
        self.alter_columns();
        self.add_constraints();
        self.add_foreign_keys();
        self.add_indexes();
        self.comments();
        self.drop_types_and_namespaces();
    }

    fn report_possible_renames(&mut self) {
        let names = |p: &Project, id: Id| -> String {
            if let Some(e) = p.entities.iter().find(|e| e.id == id) {
                let ns = p
                    .namespaces
                    .iter()
                    .find(|n| n.id == e.namespace)
                    .map_or("?", |n| n.name.as_str());
                return format!("{ns}.{}", e.name);
            }
            for e in &p.entities {
                if let Some(f) = e.fields.iter().find(|f| f.id == id) {
                    let ns = p
                        .namespaces
                        .iter()
                        .find(|n| n.id == e.namespace)
                        .map_or("?", |n| n.name.as_str());
                    return format!("{ns}.{}.{}", e.name, f.name);
                }
            }
            id.to_string()
        };
        let found: Vec<_> = self
            .cs
            .iter()
            .filter_map(|c| match c.op {
                Op::PossibleRename {
                    removed,
                    added,
                    score,
                } => Some((removed, added, score)),
                _ => None,
            })
            .collect();
        for (removed, added, score) in found {
            let (from, to) = (names(self.old, removed), names(self.new, added));
            let mut d = Diagnostic::error(
                POSSIBLE_RENAME_RULE,
                format!(
                    "`{from}` may have been renamed to `{to}` (similarity {score:.2}); confirm with `--rename {from}={to}`, otherwise the plan drops `{from}` and creates `{to}`"
                ),
            );
            d.target = Some(removed);
            self.diags.push(d);
        }
    }

    /// Changes the planner cannot express as ALTER statements.
    fn report_unsupported(&mut self) {
        let mut found: Vec<(Id, String)> = Vec::new();
        for c in &self.cs.changes {
            let Op::Modify { path, .. } = &c.op else {
                continue;
            };
            let ok = match c.kind {
                ObjectKind::Namespace | ObjectKind::Entity => path == "comment",
                ObjectKind::Type => path == "values",
                ObjectKind::Field => {
                    is_type_path(path)
                        || matches!(path.as_str(), "nullable" | "default" | "comment")
                }
                _ => true,
            };
            if !ok {
                found.push((
                    c.object,
                    format!("changing `{path}` of a {:?} cannot be planned", c.kind),
                ));
            }
        }
        for (id, msg) in found {
            self.error(UNSUPPORTED_RULE, msg, Some(id));
        }
        for t in &self.new.types {
            if self.added.contains(&t.id) && matches!(t.kind, TypeKind::Domain { .. }) {
                self.error(
                    UNSUPPORTED_RULE,
                    format!("domain {} is not supported", t.name),
                    Some(t.id),
                );
            }
        }
    }

    // ---- drops -----------------------------------------------------------

    fn entity_removed(&self, id: Id) -> bool {
        self.removed.contains(&id)
    }

    /// Does a key (primary, unique or unique index) of `target` over exactly `fields` vanish or change?
    fn target_key_dies(&self, target: &Entity, fields: &[Id]) -> bool {
        let set: BTreeSet<&Id> = fields.iter().collect();
        let dies = |id: Id| self.removed.contains(&id) || self.changed(id);
        let keys = target
            .primary_key
            .iter()
            .chain(target.unique_keys.iter())
            .filter(|k| k.fields.iter().collect::<BTreeSet<_>>() == set)
            .any(|k| dies(k.id));
        let indexes = target
            .indexes
            .iter()
            .filter(|i| i.unique)
            .filter(|i| {
                let ids: BTreeSet<&Id> = i
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        databee_model::IndexPart::Field(id) => Some(id),
                        databee_model::IndexPart::Expr(_) => None,
                    })
                    .collect();
                ids == set
            })
            .any(|i| dies(i.id));
        keys || indexes
    }

    fn drop_foreign_keys(&mut self) {
        let mut steps = Vec::new();
        let mut recreate = Vec::new();
        for o in &self.old.entities {
            let owner_removed = self.entity_removed(o.id);
            for fk in o.foreign_keys.iter().filter(|k| !k.is_inferred()) {
                let target = self.oc.entities[&fk.target_entity];
                let dies = self.removed.contains(&fk.id);
                let modified = self.changed(fk.id);
                let target_removed = self.entity_removed(fk.target_entity);
                let affected = !owner_removed
                    && (fk
                        .fields
                        .iter()
                        .chain(&fk.target_fields)
                        .any(|f| self.removed.contains(f) || self.type_changed(*f))
                        || self.target_key_dies(target, &fk.target_fields));
                let need = if owner_removed {
                    target_removed
                } else {
                    dies || modified || target_removed || affected
                };
                if !need {
                    continue;
                }
                let recreated = !dies && !owner_removed && !target_removed;
                let mut step = Step::new(format!(
                    "ALTER TABLE {} DROP CONSTRAINT {}",
                    self.oc.table(o),
                    quote(&fk.name)
                ))
                .lock(LockLevel::AccessExclusive)
                .object(fk.id);
                if recreated {
                    step = step.note(if modified {
                        "dropped to be created again with its new definition"
                    } else {
                        "dropped to be created again because a column or key it uses changes"
                    });
                    if let Some(n) = self.cs.counterpart(fk.id) {
                        recreate.push(n);
                    }
                } else if owner_removed {
                    step = step.note("dropped before the tables it connects");
                } else {
                    step = step.destructive();
                }
                steps.push(step);
            }
        }
        self.recreate_fks.extend(recreate);
        self.steps.extend(steps);
    }

    fn drop_indexes(&mut self) {
        let mut steps = Vec::new();
        for (o, _) in &self.pairs {
            for i in &o.indexes {
                let removed = self.removed.contains(&i.id);
                if !(removed || self.changed(i.id)) {
                    continue;
                }
                let mut step = Step::new(format!(
                    "DROP INDEX CONCURRENTLY {}.{}",
                    quote(self.oc.namespaces[&o.namespace]),
                    quote(&i.name)
                ))
                .lock(LockLevel::ShareUpdateExclusive)
                .outside_transaction()
                .object(i.id);
                if removed {
                    step = step.destructive();
                } else {
                    step = step.note("dropped to be created again with its new definition");
                }
                steps.push(step);
            }
        }
        self.steps.extend(steps);
    }

    fn constraint_name_of_key(&self, e: &Entity, k: &Key, primary: bool) -> String {
        match &k.name {
            Some(n) => n.clone(),
            None if primary => crate::names::default_primary_key_name(&e.name),
            None => {
                let cols: Vec<&str> = k.fields.iter().map(|f| self.oc.fields[f]).collect();
                crate::names::default_unique_key_name(&e.name, &cols)
            }
        }
    }

    fn drop_constraints(&mut self) {
        let mut steps = Vec::new();
        for (o, _) in &self.pairs {
            let table = self.oc.table(o);
            let mut drop = |name: &str, id: Id, removed: bool| {
                let mut s = Step::new(format!(
                    "ALTER TABLE {table} DROP CONSTRAINT {}",
                    quote(name)
                ))
                .lock(LockLevel::AccessExclusive)
                .object(id);
                if removed {
                    s = s.destructive();
                } else {
                    s = s.note("dropped to be created again with its new definition");
                }
                steps.push(s);
            };
            for c in &o.checks {
                let removed = self.removed.contains(&c.id);
                if removed || self.changed(c.id) {
                    drop(&c.name, c.id, removed);
                }
            }
            for k in &o.unique_keys {
                let removed = self.removed.contains(&k.id);
                if removed || self.changed(k.id) {
                    drop(&self.constraint_name_of_key(o, k, false), k.id, removed);
                }
            }
            if let Some(k) = &o.primary_key {
                let removed = self.removed.contains(&k.id);
                if removed || self.changed(k.id) {
                    drop(&self.constraint_name_of_key(o, k, true), k.id, removed);
                }
            }
        }
        self.steps.extend(steps);
    }

    fn drop_columns(&mut self) {
        let mut steps = Vec::new();
        for (o, _) in &self.pairs {
            for f in o.fields.iter().filter(|f| self.removed.contains(&f.id)) {
                steps.push(
                    Step::new(format!(
                        "ALTER TABLE {} DROP COLUMN {}",
                        self.oc.table(o),
                        quote(&f.name)
                    ))
                    .lock(LockLevel::AccessExclusive)
                    .destructive()
                    .object(f.id),
                );
            }
        }
        self.steps.extend(steps);
    }

    fn drop_tables(&mut self) {
        let mut gone: Vec<&Entity> = self
            .old
            .entities
            .iter()
            .filter(|e| self.removed.contains(&e.id))
            .collect();
        gone.sort_by_key(|e| (self.oc.namespaces[&e.namespace], e.name.as_str()));
        let steps: Vec<Step> = gone
            .into_iter()
            .map(|e| {
                Step::new(format!("DROP TABLE {}", self.oc.table(e)))
                    .lock(LockLevel::AccessExclusive)
                    .destructive()
                    .object(e.id)
            })
            .collect();
        self.steps.extend(steps);
    }

    // ---- renames ---------------------------------------------------------

    fn renames(&mut self) {
        let mut steps = Vec::new();
        let nc = &self.nc;
        for ns in &self.old.namespaces {
            if let Some((from, to)) = self.renamed.get(&ns.id) {
                steps.push(
                    Step::new(format!(
                        "ALTER SCHEMA {} RENAME TO {}",
                        quote(from),
                        quote(to)
                    ))
                    .lock(LockLevel::AccessExclusive)
                    .object(ns.id),
                );
            }
        }
        for t in &self.old.types {
            if let Some((from, to)) = self.renamed.get(&t.id) {
                let new_ns = self.cs.counterpart(t.id).map_or("", |n| {
                    let nt = self.new.types.iter().find(|x| x.id == n).expect("matched");
                    nc.namespaces[&nt.namespace]
                });
                steps.push(
                    Step::new(format!(
                        "ALTER TYPE {}.{} RENAME TO {}",
                        quote(new_ns),
                        quote(from),
                        quote(to)
                    ))
                    .object(t.id),
                );
            }
        }
        for (o, n) in &self.pairs {
            if let Some((from, to)) = self.renamed.get(&o.id) {
                steps.push(
                    Step::new(format!(
                        "ALTER TABLE {}.{} RENAME TO {}",
                        quote(nc.namespaces[&n.namespace]),
                        quote(from),
                        quote(to)
                    ))
                    .lock(LockLevel::AccessExclusive)
                    .object(o.id),
                );
            }
        }
        for (o, n) in &self.pairs {
            let table = nc.table(n);
            for f in &o.fields {
                if let Some((from, to)) = self.renamed.get(&f.id) {
                    steps.push(
                        Step::new(format!(
                            "ALTER TABLE {table} RENAME COLUMN {} TO {}",
                            quote(from),
                            quote(to)
                        ))
                        .lock(LockLevel::AccessExclusive)
                        .object(f.id),
                    );
                }
            }
            let ids = o
                .primary_key
                .iter()
                .map(|k| k.id)
                .chain(o.unique_keys.iter().map(|k| k.id))
                .chain(o.foreign_keys.iter().map(|k| k.id))
                .chain(o.checks.iter().map(|k| k.id));
            for id in ids {
                if let Some((from, to)) = self.renamed.get(&id) {
                    steps.push(
                        Step::new(format!(
                            "ALTER TABLE {table} RENAME CONSTRAINT {} TO {}",
                            quote(from),
                            quote(to)
                        ))
                        .lock(LockLevel::AccessExclusive)
                        .object(id),
                    );
                }
            }
            for i in &o.indexes {
                if let Some((from, to)) = self.renamed.get(&i.id) {
                    steps.push(
                        Step::new(format!(
                            "ALTER INDEX {}.{} RENAME TO {}",
                            quote(nc.namespaces[&n.namespace]),
                            quote(from),
                            quote(to)
                        ))
                        .lock(LockLevel::ShareUpdateExclusive)
                        .object(i.id),
                    );
                }
            }
        }
        self.steps.extend(steps);
    }

    // ---- creation --------------------------------------------------------

    fn create_namespaces_and_types(&mut self) {
        let mut namespaces: Vec<_> = self
            .new
            .namespaces
            .iter()
            .filter(|n| self.added.contains(&n.id) && n.name != "public")
            .collect();
        namespaces.sort_by(|a, b| a.name.cmp(&b.name));
        for ns in namespaces {
            self.steps.push(
                Step::new(format!("CREATE SCHEMA IF NOT EXISTS {}", quote(&ns.name))).object(ns.id),
            );
        }

        let mut types: Vec<&TypeDef> = self
            .new
            .types
            .iter()
            .filter(|t| self.added.contains(&t.id))
            .collect();
        types.sort_by_key(|t| (self.nc.namespaces[&t.namespace], t.name.as_str()));
        for t in types {
            if let TypeKind::Enum { values } = &t.kind {
                let values: Vec<String> = values.iter().map(|v| literal(v)).collect();
                self.steps.push(
                    Step::new(format!(
                        "CREATE TYPE {} AS ENUM ({})",
                        self.nc.enums[&t.id],
                        values.join(", ")
                    ))
                    .object(t.id),
                );
            }
        }

        let mut kept: Vec<(&TypeDef, &TypeDef)> = Vec::new();
        for o in &self.old.types {
            let Some(n) = self
                .cs
                .counterpart(o.id)
                .and_then(|id| self.new.types.iter().find(|t| t.id == id))
            else {
                continue;
            };
            if self.has_path(o.id, |p| p == "values") {
                kept.push((o, n));
            }
        }
        for (o, n) in kept {
            let (TypeKind::Enum { values: ov }, TypeKind::Enum { values: nv }) = (&o.kind, &n.kind)
            else {
                continue;
            };
            let target = self.nc.enums[&n.id].clone();
            match enum_additions(ov, nv) {
                Some(adds) => {
                    for (value, anchor) in adds {
                        let position = match anchor {
                            Some((true, a)) => format!(" BEFORE {}", literal(&a)),
                            Some((false, a)) => format!(" AFTER {}", literal(&a)),
                            None => String::new(),
                        };
                        self.steps.push(
                            Step::new(format!(
                                "ALTER TYPE {target} ADD VALUE IF NOT EXISTS {}{position}",
                                literal(&value)
                            ))
                            .outside_transaction()
                            .object(n.id),
                        );
                    }
                }
                None => self.error(
                    ENUM_RULE,
                    format!(
                        "enum {} loses or reorders values; PostgreSQL cannot remove or reorder enum values, create a new type and migrate the columns by hand",
                        n.name
                    ),
                    Some(n.id),
                ),
            }
        }
    }

    fn added_entities(&self) -> BTreeSet<Id> {
        self.new
            .entities
            .iter()
            .filter(|e| self.added.contains(&e.id))
            .map(|e| e.id)
            .collect()
    }

    fn create_tables(&mut self) {
        let only = self.added_entities();
        let mut diags = Vec::new();
        let stages = emit_stages(self.new, &only, &mut diags);
        self.diags.extend(diags);
        for s in stages.sequences.into_iter().chain(stages.tables) {
            let mut step = Step::new(s.sql);
            step.object = s.object;
            self.steps.push(step);
        }
    }

    fn add_columns(&mut self) {
        let pairs = self.pairs.clone();
        for (_, n) in pairs {
            let table = self.nc.table(n);
            let added: Vec<&Field> = n
                .fields
                .iter()
                .filter(|f| self.added.contains(&f.id))
                .collect();
            let last_kept = n.fields.iter().rposition(|f| !self.added.contains(&f.id));
            for f in &added {
                if n.fields.iter().position(|x| x.id == f.id) < last_kept {
                    let mut d = Diagnostic::new(
                        APPEND_COLUMN_RULE,
                        Severity::Info,
                        format!(
                            "column {}.{}: PostgreSQL appends new columns; the column will be at the end of the table",
                            n.name, f.name
                        ),
                    );
                    d.target = Some(f.id);
                    self.diags.push(d);
                }
            }
            for f in added {
                let owned = sequence::owned(f);
                if let Some(seq) = owned {
                    self.steps
                        .push(Step::new(sequence::create_sql(seq)).object(f.id));
                }
                let mut diags = Vec::new();
                let column = self.nc.column_sql(f, &mut diags);
                self.diags.extend(diags);
                let mut step = Step::new(format!("ALTER TABLE {table} ADD COLUMN {column}"))
                    .lock(LockLevel::AccessExclusive)
                    .object(f.id);
                step.rewrite = column_add_rewrites(f);
                let generated = pg_flag(f, "identity") || pg_flag(f, "generated");
                if !f.nullable && f.default.is_none() && !generated {
                    step.backfill_required = true;
                    step.note = Some(
                        "fails on a table with rows; add the column as nullable, backfill it, then set NOT NULL"
                            .into(),
                    );
                    self.error(
                        BACKFILL_RULE,
                        format!(
                            "column {}.{} is NOT NULL without a default and needs a backfill",
                            n.name, f.name
                        ),
                        Some(f.id),
                    );
                }
                self.steps.push(step);
                if let Some(seq) = owned {
                    self.steps
                        .push(Step::new(sequence::owned_by_sql(seq, &table, f)).object(f.id));
                }
            }
        }
    }

    fn alter_columns(&mut self) {
        let pairs = self.pairs.clone();
        for (o, n) in pairs {
            let table = self.nc.table(n);
            for of in &o.fields {
                let Some(nf) = self
                    .cs
                    .counterpart(of.id)
                    .and_then(|id| n.fields.iter().find(|f| f.id == id))
                else {
                    continue;
                };
                if !self.changed(of.id) {
                    continue;
                }
                let col = quote(&nf.name);
                if self.type_changed(of.id) {
                    self.alter_type(&table, of, nf);
                }
                if self.has_path(of.id, |p| p == "default") {
                    let sql = match &nf.default {
                        Some(d) => format!(
                            "ALTER TABLE {table} ALTER COLUMN {col} SET DEFAULT {}",
                            d.canonical.as_deref().unwrap_or(&d.source)
                        ),
                        None => format!("ALTER TABLE {table} ALTER COLUMN {col} DROP DEFAULT"),
                    };
                    self.push(
                        Step::new(sql)
                            .lock(LockLevel::AccessExclusive)
                            .object(nf.id),
                    );
                }
                if self.has_path(of.id, |p| p == "nullable") {
                    if nf.nullable {
                        self.push(
                            Step::new(format!(
                                "ALTER TABLE {table} ALTER COLUMN {col} DROP NOT NULL"
                            ))
                            .lock(LockLevel::AccessExclusive)
                            .object(nf.id),
                        );
                    } else {
                        self.set_not_null(&table, nf);
                    }
                }
            }
        }
    }

    fn alter_type(&mut self, table: &str, of: &Field, nf: &Field) {
        let mut foreign = Vec::new();
        let old_sql = self
            .oc
            .type_sql(&of.ty, pg(&of.extensions), &mut Vec::new());
        let new_sql = self.nc.type_sql(&nf.ty, pg(&nf.extensions), &mut foreign);
        let new_sql = match new_sql {
            Ok(s) => s,
            Err((rule, msg)) => {
                self.error(rule, format!("column {}: {msg}", nf.name), Some(nf.id));
                return;
            }
        };
        if old_sql.as_deref() == Ok(new_sql.as_str()) {
            return;
        }
        let old_sql = old_sql.unwrap_or_default();
        let (rewrite, destructive) = classify_type_change(&of.ty, &nf.ty, &old_sql, &new_sql);
        let mut step = Step::new(format!(
            "ALTER TABLE {table} ALTER COLUMN {} TYPE {new_sql}",
            quote(&nf.name)
        ))
        .lock(LockLevel::AccessExclusive)
        .object(nf.id);
        step.rewrite = rewrite;
        step.destructive = destructive;
        if destructive {
            step.note = Some(
                "narrows the type; fails or loses precision for values that do not fit".into(),
            );
        }
        self.push(step);
    }

    fn set_not_null(&mut self, table: &str, f: &Field) {
        let col = quote(&f.name);
        let tmp = quote(&format!("databee_nn_{}", f.name));
        self.push(
            Step::new(format!(
                "ALTER TABLE {table} ADD CONSTRAINT {tmp} CHECK ({col} IS NOT NULL) NOT VALID"
            ))
            .lock(LockLevel::AccessExclusive)
            .object(f.id),
        );
        self.push(
            Step::new(format!("ALTER TABLE {table} VALIDATE CONSTRAINT {tmp}"))
                .lock(LockLevel::ShareUpdateExclusive)
                .outside_transaction()
                .object(f.id)
                .note("fails if the column contains NULL values"),
        );
        self.push(
            Step::new(format!(
                "ALTER TABLE {table} ALTER COLUMN {col} SET NOT NULL"
            ))
            .lock(LockLevel::AccessExclusive)
            .object(f.id),
        );
        self.push(
            Step::new(format!("ALTER TABLE {table} DROP CONSTRAINT {tmp}"))
                .lock(LockLevel::AccessExclusive)
                .object(f.id),
        );
    }

    /// New ID of an object that is created (again) on a kept table.
    fn to_create(&self, new_id: Id, old_of_new: &BTreeMap<Id, Id>) -> bool {
        self.added.contains(&new_id)
            || old_of_new
                .get(&new_id)
                .is_some_and(|old| self.changed(*old))
    }

    fn reverse_matches(&self) -> BTreeMap<Id, Id> {
        self.cs.matches.iter().map(|(o, n)| (*n, *o)).collect()
    }

    fn key_sql(&self, table: &str, k: &Key, primary: bool) -> String {
        let name = k
            .name
            .as_ref()
            .map(|n| format!("CONSTRAINT {} ", quote(n)))
            .unwrap_or_default();
        format!(
            "ALTER TABLE {table} ADD {name}{} ({}){}",
            if primary { "PRIMARY KEY" } else { "UNIQUE" },
            self.nc.columns(&k.fields),
            crate::ddl::deferrable(&k.extensions)
        )
    }

    fn add_constraints(&mut self) {
        let rev = self.reverse_matches();
        let pairs = self.pairs.clone();
        let mut validate = Vec::new();
        for (_, n) in pairs {
            let table = self.nc.table(n);
            if let Some(k) = &n.primary_key
                && self.to_create(k.id, &rev)
            {
                let sql = self.key_sql(&table, k, true);
                self.push(
                    Step::new(sql)
                        .lock(LockLevel::AccessExclusive)
                        .object(k.id)
                        .note("builds an index while holding the lock"),
                );
            }
            let uniques: Vec<&Key> = n
                .unique_keys
                .iter()
                .filter(|k| self.to_create(k.id, &rev))
                .collect();
            for k in uniques {
                let sql = self.key_sql(&table, k, false);
                self.push(
                    Step::new(sql)
                        .lock(LockLevel::AccessExclusive)
                        .object(k.id)
                        .note("builds an index while holding the lock"),
                );
            }
            let checks: Vec<_> = n
                .checks
                .iter()
                .filter(|c| self.to_create(c.id, &rev))
                .collect();
            for c in checks {
                self.push(
                    Step::new(format!(
                        "ALTER TABLE {table} ADD CONSTRAINT {} CHECK ({}) NOT VALID",
                        quote(&c.name),
                        c.expr.canonical.as_deref().unwrap_or(&c.expr.source)
                    ))
                    .lock(LockLevel::AccessExclusive)
                    .object(c.id),
                );
                validate.push((table.clone(), c.name.clone(), c.id));
            }
        }
        for (table, name, id) in validate {
            self.push(validate_step(&table, &name, id));
        }
    }

    fn add_foreign_keys(&mut self) {
        let rev = self.reverse_matches();
        let mut diags = Vec::new();
        let only = self.added_entities();
        let stages = emit_stages(self.new, &only, &mut diags);
        for s in stages.foreign_keys {
            let mut step = Step::new(s.sql);
            step.object = s.object;
            self.steps.push(step);
        }
        let pairs = self.pairs.clone();
        let mut validate = Vec::new();
        for (_, n) in pairs {
            let fks: Vec<_> = n
                .foreign_keys
                .iter()
                .filter(|fk| !fk.is_inferred())
                .filter(|fk| self.to_create(fk.id, &rev) || self.recreate_fks.contains(&fk.id))
                .collect();
            for fk in fks {
                let sql = format!("{} NOT VALID", self.nc.fk_sql(n, fk));
                self.push(
                    Step::new(sql)
                        .lock(LockLevel::ShareRowExclusive)
                        .object(fk.id),
                );
                validate.push((self.nc.table(n), fk.name.clone(), fk.id));
            }
        }
        for (table, name, id) in validate {
            self.push(validate_step(&table, &name, id));
        }
    }

    fn add_indexes(&mut self) {
        let rev = self.reverse_matches();
        let only = self.added_entities();
        let mut diags = Vec::new();
        let stages = emit_stages(self.new, &only, &mut diags);
        self.diags.extend(diags);
        for s in stages.indexes {
            let mut step = Step::new(s.sql);
            step.object = s.object;
            self.steps.push(step);
        }
        let pairs = self.pairs.clone();
        for (_, n) in pairs {
            let indexes: Vec<_> = n
                .indexes
                .iter()
                .filter(|i| self.to_create(i.id, &rev))
                .collect();
            for i in indexes {
                match self.nc.index_sql(n, i, true) {
                    Ok(sql) => self.push(
                        Step::new(sql)
                            .lock(LockLevel::ShareUpdateExclusive)
                            .outside_transaction()
                            .object(i.id)
                            .note("an interrupted build leaves an invalid index that is dropped before a retry"),
                    ),
                    Err(d) => self.diags.push(*d),
                }
            }
        }
    }

    fn comments(&mut self) {
        let only = self.added_entities();
        let mut diags = Vec::new();
        let stages = emit_stages(self.new, &only, &mut diags);
        let mut steps = Vec::new();
        let set = |kind: &str, target: &str, text: &Option<String>| match text {
            Some(t) => format!("COMMENT ON {kind} {target} IS {}", literal(t)),
            None => format!("COMMENT ON {kind} {target} IS NULL"),
        };
        for ns in &self.new.namespaces {
            let comment_changed = self
                .cs
                .matches
                .iter()
                .find(|(_, n)| **n == ns.id)
                .is_some_and(|(o, _)| self.has_path(*o, |p| p == "comment"));
            if (self.added.contains(&ns.id) && ns.comment.is_some()) || comment_changed {
                steps.push(Step::new(set("SCHEMA", &quote(&ns.name), &ns.comment)).object(ns.id));
            }
        }
        for s in stages.comments {
            let mut step = Step::new(s.sql);
            step.object = s.object;
            steps.push(step);
        }
        for (o, n) in &self.pairs {
            let table = self.nc.table(n);
            if self.has_path(o.id, |p| p == "comment") {
                steps.push(Step::new(set("TABLE", &table, &n.comment)).object(n.id));
            }
            for f in &n.fields {
                let old_id = self
                    .cs
                    .matches
                    .iter()
                    .find(|(_, nid)| **nid == f.id)
                    .map(|(o, _)| *o);
                let changed = old_id.is_some_and(|o| self.has_path(o, |p| p == "comment"));
                let new_with_comment = self.added.contains(&f.id) && f.comment.is_some();
                if changed || new_with_comment {
                    let target = format!("{table}.{}", quote(&f.name));
                    steps.push(Step::new(set("COLUMN", &target, &f.comment)).object(f.id));
                }
            }
        }
        self.steps.extend(steps);
    }

    fn drop_types_and_namespaces(&mut self) {
        let mut types: Vec<&TypeDef> = self
            .old
            .types
            .iter()
            .filter(|t| self.removed.contains(&t.id))
            .collect();
        types.sort_by_key(|t| (self.oc.namespaces[&t.namespace], t.name.as_str()));
        let mut steps: Vec<Step> = types
            .into_iter()
            .map(|t| {
                // The namespace may have been renamed already.
                let ns = self
                    .cs
                    .counterpart(t.namespace)
                    .and_then(|id| self.new.namespaces.iter().find(|n| n.id == id))
                    .map_or(self.oc.namespaces[&t.namespace], |n| n.name.as_str());
                Step::new(format!("DROP TYPE {}.{}", quote(ns), quote(&t.name)))
                    .destructive()
                    .object(t.id)
            })
            .collect();
        let mut namespaces: Vec<_> = self
            .old
            .namespaces
            .iter()
            .filter(|n| self.removed.contains(&n.id))
            .collect();
        namespaces.sort_by(|a, b| a.name.cmp(&b.name));
        steps.extend(namespaces.into_iter().map(|n| {
            Step::new(format!("DROP SCHEMA {}", quote(&n.name)))
                .lock(LockLevel::AccessExclusive)
                .destructive()
                .object(n.id)
        }));
        self.steps.extend(steps);
    }
}

fn validate_step(table: &str, name: &str, id: Id) -> Step {
    Step::new(format!(
        "ALTER TABLE {table} VALIDATE CONSTRAINT {}",
        quote(name)
    ))
    .lock(LockLevel::ShareUpdateExclusive)
    .outside_transaction()
    .object(id)
    .note("runs on its own so the lock of the step before is released")
}

fn is_type_path(path: &str) -> bool {
    path == "type"
        || matches!(
            path,
            "ext.postgres.type" | "ext.postgres.precision" | "ext.postgres.item"
        )
}

fn pg_flag(f: &Field, key: &str) -> bool {
    pg(&f.extensions).and_then(|d| d.get(key)).is_some()
}

/// Generated and identity columns, and defaults that PostgreSQL cannot store as a constant, rewrite the table.
fn column_add_rewrites(f: &Field) -> bool {
    if pg_flag(f, "identity") || pg_flag(f, "generated") {
        return true;
    }
    const VOLATILE: &[&str] = &[
        "random(",
        "gen_random_uuid(",
        "uuid_generate_",
        "nextval(",
        "clock_timestamp(",
        "timeofday(",
    ];
    f.default.as_ref().is_some_and(|d| {
        let text = d.canonical.as_deref().unwrap_or(&d.source);
        VOLATILE.iter().any(|v| text.contains(v))
    })
}

/// `(rewrite, destructive)` of changing a column from `old` to `new`.
fn classify_type_change(
    old: &LogicalType,
    new: &LogicalType,
    old_sql: &str,
    new_sql: &str,
) -> (bool, bool) {
    let varchar_len = |s: &str| -> Option<Option<u32>> {
        let rest = s.strip_prefix("character varying")?;
        if rest.is_empty() {
            return Some(None);
        }
        let n = rest.strip_prefix('(')?.strip_suffix(')')?.parse().ok()?;
        Some(Some(n))
    };
    let narrowing = match (old, new) {
        (LogicalType::Int { bits: a }, LogicalType::Int { bits: b }) => u8::from(*b) < u8::from(*a),
        (LogicalType::Float { bits: a }, LogicalType::Float { bits: b }) => b < a,
        (LogicalType::Text { max_len: a }, LogicalType::Text { max_len: b }) => match (a, b) {
            (None, Some(_)) => true,
            (Some(x), Some(y)) => y < x,
            _ => false,
        },
        (
            LogicalType::Decimal {
                precision: p1,
                scale: s1,
            },
            LogicalType::Decimal {
                precision: p2,
                scale: s2,
            },
        ) => p2 < p1 || s2 < s1,
        _ => false,
    };
    let free = match (varchar_len(old_sql), new_sql) {
        (Some(_), "text") => true,
        (Some(Some(n)), s) => match varchar_len(s) {
            Some(None) => true,
            Some(Some(m)) => m > n,
            None => false,
        },
        (Some(None), s) => varchar_len(s) == Some(None),
        (None, _) => match (old, new) {
            // Raising the precision of a numeric keeps the scale and the storage.
            (
                LogicalType::Decimal {
                    precision: p1,
                    scale: s1,
                },
                LogicalType::Decimal {
                    precision: p2,
                    scale: s2,
                },
            ) => s1 == s2 && p2 > p1,
            _ => false,
        },
    };
    (!free, narrowing)
}

/// Values to add to turn `old` into `new`, each with its position (`true` = before the anchor);
/// `None` if a value is removed or the order of the existing ones changes.
/// A new enum value and where it goes: `(true, anchor)` is before the anchor.
type EnumAddition = (String, Option<(bool, String)>);

fn enum_additions(old: &[String], new: &[String]) -> Option<Vec<EnumAddition>> {
    let existing: Vec<&String> = new.iter().filter(|v| old.contains(v)).collect();
    if existing.len() != old.len() || !existing.iter().zip(old).all(|(a, b)| *a == b) {
        return None;
    }
    let mut out = Vec::new();
    for (i, v) in new.iter().enumerate() {
        if old.contains(v) {
            continue;
        }
        let anchor = match (i, new.get(i + 1)) {
            (0, Some(next)) => Some((true, next.clone())),
            (0, None) => None,
            _ => Some((false, new[i - 1].clone())),
        };
        out.push((v.clone(), anchor));
    }
    Some(out)
}
