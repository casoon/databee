//! Subsets and masks of data exports (package 13 A): planning against the model, the
//! selection of rows in the read transaction, and the transformation of rows on their way
//! to the writers. The pure parts (closure, mask strategies, sampling) live in
//! `databee-export`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use databee_adapter::{AdapterError, Bound, Dialect, Filter, Page, RowOrder, TableRead};
use databee_export::subset::{Closure, ClosureError, Edge, MAX_KEYS, Node, Origin, Part, Tuple};
use databee_export::{
    CONFLICT, DANGLING, MASK_MISMATCH, MASK_PROPAGATED, MaskKey, PlanEntity, PlannedMask,
    SENSITIVE_HINT, SENSITIVE_UNMASKED, SERVER_REJECTED, SUBSET_KEY, SUBSET_LIMIT, SUBSET_PARTIAL,
    UNSUPPORTED, kind_of, percent_keeps, plan_masks, row_seed,
};
use databee_model::{
    Dangling, Diagnostic, EntityKind, ExportProfile, MaskRule, Project, Sample, Severity,
    SubsetMode,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::CoreError;
use crate::connections;
use crate::export::{AnyReader, TableJob, is_generated};
use crate::ops::adapter_err;

// ---------------------------------------------------------------------------------------------
// What the reports say

/// A masked column: the strategy and, for a column that follows the one it references, which.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MaskedColumn {
    pub strategy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follows: Option<String>,
}

/// Entity to column to rule; never values.
pub type MaskedColumns = BTreeMap<String, BTreeMap<String, MaskedColumn>>;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SampleInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RootInfo {
    pub entity: String,
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    pub predicate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<SampleInfo>,
    pub include_children: bool,
}

/// How much of an entity is in the subset. `constrained: false` means the entity is not
/// related to a root and is exported as it is (or empty with `subset = "related-only"`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HullInfo {
    pub constrained: bool,
    /// Rows chosen by a root or as children of chosen rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<usize>,
    /// Rows taken only because a selected row references them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pulled: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SubsetInfo {
    pub mode: &'static str,
    pub dangling: &'static str,
    pub roots: Vec<RootInfo>,
    pub entities: BTreeMap<String, HullInfo>,
    /// The most rows the closure keeps in memory.
    pub key_limit: usize,
}

// ---------------------------------------------------------------------------------------------
// Planning

/// What a data job gets on top of reading its rows.
#[derive(Default)]
pub(crate) struct JobExtras {
    pub predicate: Option<(String, String)>,
    pub sample: Option<(Sample, String)>,
    pub include_children: bool,
    /// Per field of the entity.
    pub masks: Vec<Option<PlannedMask>>,
    /// The node of the closure, for entities a subset restricts.
    pub node: Option<usize>,
    pub cuts: Vec<Cut>,
}

/// A foreign key that is written as NULL when its target is not in the subset.
pub(crate) struct Cut {
    pub fields: Vec<usize>,
    /// The edge of the closure; `None`: the target is not exported, always NULL.
    pub edge: Option<usize>,
    pub parent_int: Vec<bool>,
}

pub(crate) struct SubsetPlan {
    pub mode: SubsetMode,
    pub dangling: Dangling,
    /// Jobs that select their rows by `where` or `sample`.
    pub roots: Vec<usize>,
    /// Per job: restricted to the subset.
    pub constrained: Vec<bool>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub node_job: Vec<usize>,
}

pub(crate) struct Extras {
    pub jobs: Vec<JobExtras>,
    pub subset: Option<SubsetPlan>,
    pub masked: MaskedColumns,
}

fn entry_path(job: &TableJob<'_>, file: &str) -> (String, String) {
    (file.to_owned(), format!("$.data[{}]", job.entries[0]))
}

fn error(rule: &str, message: String, file: &str, path: &str) -> Diagnostic {
    Diagnostic::error(rule, message)
        .with_file(file)
        .with_json_path(path)
}

fn note(rule: &str, severity: Severity, message: String, file: &str, path: &str) -> Diagnostic {
    Diagnostic::new(rule, severity, message)
        .with_file(file)
        .with_json_path(path)
}

/// Combines what the entries of a profile say about each entity, plans the masks and the
/// subset, and reports everything that cannot work or deserves a look.
pub(crate) fn plan_extras(
    project: &Project,
    profile: &ExportProfile,
    file: &str,
    jobs: &[TableJob<'_>],
    diagnostics: &mut Vec<Diagnostic>,
) -> Extras {
    let dialect = project.dialect;
    let mut extras = Extras {
        jobs: jobs.iter().map(|_| JobExtras::default()).collect(),
        subset: None,
        masked: BTreeMap::new(),
    };

    // 1. What the entries say about each entity; entries that disagree are an error.
    let mut rules: Vec<BTreeMap<String, (MaskRule, String)>> = Vec::new();
    for (j, job) in jobs.iter().enumerate() {
        let mut include: Option<(bool, String)> = None;
        let mut job_rules: BTreeMap<String, (MaskRule, String)> = BTreeMap::new();
        for &i in &job.entries {
            let d = &profile.data[i];
            let path = format!("$.data[{i}]");
            let e = &mut extras.jobs[j];
            if let Some(w) = &d.r#where {
                match &e.predicate {
                    Some((prev, at)) if prev != w => diagnostics.push(error(
                        CONFLICT,
                        format!(
                            "`{}` has a different `where` in {at} and {path}.where",
                            job.qualified
                        ),
                        file,
                        &format!("{path}.where"),
                    )),
                    Some(_) => {}
                    None => e.predicate = Some((w.clone(), format!("{path}.where"))),
                }
            }
            if let Some(s) = &d.sample {
                match &e.sample {
                    Some((prev, at)) if prev != s => diagnostics.push(error(
                        CONFLICT,
                        format!(
                            "`{}` has a different `sample` in {at} and {path}.sample",
                            job.qualified
                        ),
                        file,
                        &format!("{path}.sample"),
                    )),
                    Some(_) => {}
                    None => e.sample = Some((s.clone(), format!("{path}.sample"))),
                }
            }
            if let Some(c) = d.include_children {
                match &include {
                    Some((prev, at)) if *prev != c => diagnostics.push(error(
                        CONFLICT,
                        format!(
                            "`{}` has a different `include_children` in {at} and {path}.include_children",
                            job.qualified
                        ),
                        file,
                        &format!("{path}.include_children"),
                    )),
                    Some(_) => {}
                    None => include = Some((c, format!("{path}.include_children"))),
                }
            }
            for (column, rule) in &d.mask {
                if !job.entity.fields.iter().any(|f| f.name == *column) {
                    continue;
                }
                let at = format!("{path}.mask.{column}");
                match job_rules.get(column) {
                    Some((prev, prev_at)) if prev != rule => diagnostics.push(error(
                        CONFLICT,
                        format!(
                            "`{}.{column}` has different `mask` rules in {prev_at} and {at}",
                            job.qualified
                        ),
                        file,
                        &at,
                    )),
                    Some(_) => {}
                    None => {
                        job_rules.insert(column.clone(), (rule.clone(), at));
                    }
                }
            }
        }
        extras.jobs[j].include_children = include.is_some_and(|(c, _)| c);
        rules.push(job_rules);
    }

    // A mask for a column no matched entity has is a typo.
    for (i, d) in profile.data.iter().enumerate() {
        for column in d.mask.keys() {
            let known = jobs
                .iter()
                .filter(|j| j.entries.contains(&i))
                .any(|j| j.entity.fields.iter().any(|f| f.name == *column));
            if !known {
                diagnostics.push(error(
                    MASK_MISMATCH,
                    format!("no entity of this entry has a column `{column}`"),
                    file,
                    &format!("$.data[{i}].mask.{column}"),
                ));
            }
        }
    }

    // Collections: documents are written as they are.
    let is_table = |j: usize| jobs[j].entity.kind == EntityKind::Table;
    for (j, job) in jobs.iter().enumerate() {
        if is_table(j) {
            continue;
        }
        for &i in &job.entries {
            let d = &profile.data[i];
            for (key, set) in [
                ("where", d.r#where.is_some()),
                ("sample", d.sample.is_some()),
                ("include_children", d.include_children.is_some()),
                ("mask", !d.mask.is_empty()),
            ] {
                if set {
                    diagnostics.push(
                        error(
                            UNSUPPORTED,
                            format!(
                                "`{key}` is not supported for the collection `{}`: documents are exported whole",
                                job.qualified
                            ),
                            file,
                            &format!("$.data[{i}].{key}"),
                        )
                        .with_target(job.entity.id),
                    );
                }
            }
        }
    }

    // 2. Masks: carried along keys, checked against the types.
    let table_jobs: Vec<usize> = (0..jobs.len()).filter(|&j| is_table(j)).collect();
    let planned = {
        let entities: Vec<PlanEntity> = table_jobs
            .iter()
            .map(|&j| PlanEntity {
                entity: jobs[j].entity,
                qualified: jobs[j].qualified.clone(),
                rules: rules[j].clone(),
                generated: jobs[j]
                    .entity
                    .fields
                    .iter()
                    .map(|f| is_generated(f, dialect))
                    .collect(),
            })
            .collect();
        plan_masks(&entities, file, diagnostics)
    };
    for (&j, masks) in table_jobs.iter().zip(planned) {
        for (f, m) in masks.iter().enumerate() {
            let Some(m) = m else { continue };
            let field = &jobs[j].entity.fields[f];
            extras
                .masked
                .entry(jobs[j].qualified.clone())
                .or_default()
                .insert(
                    field.name.clone(),
                    MaskedColumn {
                        strategy: m.mask.rule.strategy(),
                        follows: m.via.clone(),
                    },
                );
            if let Some(via) = &m.via {
                let (file, path) = entry_path(&jobs[j], file);
                diagnostics.push(
                    note(
                        MASK_PROPAGATED,
                        Severity::Info,
                        format!(
                            "`{}.{}` is masked like `{via}` (`{}`) because it references it, so the keys keep joining",
                            jobs[j].qualified,
                            field.name,
                            m.mask.rule.strategy()
                        ),
                        &file,
                        &path,
                    )
                    .with_target(field.id),
                );
            }
        }
        extras.jobs[j].masks = masks;
    }

    // 3. Sensitive columns and names that look like it.
    for (j, job) in jobs.iter().enumerate() {
        if !is_table(j) {
            continue;
        }
        let (file, path) = entry_path(job, file);
        for (f, field) in job.entity.fields.iter().enumerate() {
            if extras.jobs[j].masks.get(f).is_some_and(Option::is_some) {
                continue;
            }
            if field.sensitive {
                diagnostics.push(
                    note(
                        SENSITIVE_UNMASKED,
                        Severity::Warning,
                        format!(
                            "`{}.{}` is marked sensitive and is exported without a `mask` rule",
                            job.qualified, field.name
                        ),
                        &file,
                        &path,
                    )
                    .with_target(field.id),
                );
            } else if databee_export::fake::looks_sensitive(&field.name)
                && !job
                    .entity
                    .foreign_keys
                    .iter()
                    .any(|k| k.fields.contains(&field.id))
            {
                diagnostics.push(
                    note(
                        SENSITIVE_HINT,
                        Severity::Info,
                        format!(
                            "`{}.{}` looks like personal data; mark the field `sensitive` or add a `mask` rule if it is",
                            job.qualified, field.name
                        ),
                        &file,
                        &path,
                    )
                    .with_target(field.id),
                );
            }
        }
    }

    // 4. The subset.
    extras.subset = plan_subset(project, profile, file, jobs, &mut extras.jobs, diagnostics);
    extras
}

fn key_columns<'a>(job: &'a TableJob, ids: &[databee_model::Id]) -> Vec<&'a databee_model::Field> {
    ids.iter()
        .filter_map(|id| job.entity.fields.iter().find(|f| f.id == *id))
        .collect()
}

fn plan_subset(
    project: &Project,
    profile: &ExportProfile,
    file: &str,
    jobs: &[TableJob<'_>],
    extras: &mut [JobExtras],
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<SubsetPlan> {
    let dialect = project.dialect;
    let is_table = |j: usize| jobs[j].entity.kind == EntityKind::Table;
    let roots: Vec<usize> = (0..jobs.len())
        .filter(|&j| is_table(j) && (extras[j].predicate.is_some() || extras[j].sample.is_some()))
        .collect();
    if roots.is_empty() {
        return None;
    }
    let mode = profile.subset.unwrap_or(SubsetMode::All);
    let dangling = profile.dangling.unwrap_or(Dangling::Follow);

    // Foreign keys between exported tables; the ones to tables outside are handled below.
    struct Link {
        child: usize,
        parent: usize,
        fk: usize,
    }
    let mut links: Vec<Link> = Vec::new();
    for (child, job) in jobs.iter().enumerate().filter(|(j, _)| is_table(*j)) {
        for (fk, k) in job.entity.foreign_keys.iter().enumerate() {
            if k.is_inferred() {
                continue;
            }
            if let Some(parent) = jobs
                .iter()
                .position(|p| p.entity.id == k.target_entity && p.entity.kind == EntityKind::Table)
            {
                links.push(Link { child, parent, fk });
            }
        }
    }
    let mut constrained = vec![false; jobs.len()];
    let mut stack = roots.clone();
    while let Some(j) = stack.pop() {
        if std::mem::replace(&mut constrained[j], true) {
            continue;
        }
        for l in &links {
            if l.child == j {
                stack.push(l.parent);
            }
            if l.parent == j {
                stack.push(l.child);
            }
        }
    }

    // Every restricted table needs a key the lookups can use.
    let mut nodes = Vec::new();
    let mut node_job = Vec::new();
    let mut usable = true;
    for (j, job) in jobs.iter().enumerate().filter(|(j, _)| constrained[*j]) {
        let (f, path) = entry_path(job, file);
        let Some(pk) = &job.entity.primary_key else {
            diagnostics.push(
                error(
                    SUBSET_KEY,
                    format!(
                        "`{}` takes part in the subset and has no primary key; add one or leave the table out of the profile",
                        job.qualified
                    ),
                    &f,
                    &path,
                )
                .with_target(job.entity.id),
            );
            usable = false;
            continue;
        };
        let cols = key_columns(job, &pk.fields);
        if let Some(c) = cols.iter().find(|c| {
            matches!(kind_of(&c.ty), databee_export::Kind::Bytes) && dialect != Dialect::Postgres
        }) {
            diagnostics.push(
                error(
                    SUBSET_KEY,
                    format!(
                        "the key column `{}.{}` is binary, which a subset cannot look up on {dialect}",
                        job.qualified, c.name
                    ),
                    &f,
                    &path,
                )
                .with_target(job.entity.id),
            );
            usable = false;
            continue;
        }
        extras[j].node = Some(nodes.len());
        node_job.push(j);
        nodes.push(Node {
            name: job.qualified.clone(),
            pk: cols.iter().map(|c| c.name.clone()).collect(),
            pk_int: cols
                .iter()
                .map(|c| matches!(kind_of(&c.ty), databee_export::Kind::Int))
                .collect(),
        });
    }

    // The edges of the closure, and the keys that are cut instead of followed.
    let mut edges = Vec::new();
    for l in &links {
        let (Some(child), Some(parent)) = (extras[l.child].node, extras[l.parent].node) else {
            continue;
        };
        let (cj, pj) = (&jobs[l.child], &jobs[l.parent]);
        let k = &cj.entity.foreign_keys[l.fk];
        let nullable = key_columns(cj, &k.fields).iter().all(|f| f.nullable);
        let parent_cols = key_columns(pj, &k.target_fields);
        let cut = dangling == Dangling::Null && nullable;
        if cut {
            extras[l.child].cuts.push(Cut {
                fields: k
                    .fields
                    .iter()
                    .filter_map(|id| cj.entity.fields.iter().position(|f| f.id == *id))
                    .collect(),
                edge: Some(edges.len()),
                parent_int: parent_cols
                    .iter()
                    .map(|c| matches!(kind_of(&c.ty), databee_export::Kind::Int))
                    .collect(),
            });
        }
        edges.push(Edge {
            child,
            parent,
            child_cols: key_columns(cj, &k.fields)
                .iter()
                .map(|f| f.name.clone())
                .collect(),
            parent_cols: parent_cols.iter().map(|f| f.name.clone()).collect(),
            parent_int: parent_cols
                .iter()
                .map(|c| matches!(kind_of(&c.ty), databee_export::Kind::Int))
                .collect(),
            follow_up: !cut,
        });
    }

    // Keys that point to a table that is not exported cannot be followed.
    for (j, job) in jobs.iter().enumerate().filter(|(j, _)| constrained[*j]) {
        let (f, path) = entry_path(job, file);
        for k in job.entity.foreign_keys.iter().filter(|k| !k.is_inferred()) {
            if jobs
                .iter()
                .any(|p| p.entity.id == k.target_entity && p.entity.kind == EntityKind::Table)
            {
                continue;
            }
            let target = project
                .entities
                .iter()
                .find(|e| e.id == k.target_entity)
                .map_or("a table", |e| e.name.as_str());
            let nullable = key_columns(job, &k.fields).iter().all(|f| f.nullable);
            if dangling == Dangling::Null && nullable {
                extras[j].cuts.push(Cut {
                    fields: k
                        .fields
                        .iter()
                        .filter_map(|id| job.entity.fields.iter().position(|f| f.id == *id))
                        .collect(),
                    edge: None,
                    parent_int: Vec::new(),
                });
            } else if dangling == Dangling::Null {
                diagnostics.push(
                    error(
                        DANGLING,
                        format!(
                            "`{}` references `{target}`, which is not exported, through columns that are not nullable; `dangling = \"null\"` cannot cut the key: export `{target}` too",
                            job.qualified
                        ),
                        &f,
                        "$.dangling",
                    )
                    .with_target(job.entity.id),
                );
            } else {
                diagnostics.push(
                    note(
                        SUBSET_PARTIAL,
                        Severity::Warning,
                        format!(
                            "`{}` references `{target}`, which is not exported; the keys cannot resolve inside the export (export `{target}` too, or set `dangling = \"null\"` for nullable keys)",
                            job.qualified
                        ),
                        &f,
                        &path,
                    )
                    .with_target(job.entity.id),
                );
            }
        }
    }

    // Tables a root relates to but nothing selects from.
    let up = |from: &[usize]| {
        let mut seen: BTreeSet<usize> = from.iter().copied().collect();
        let mut stack: Vec<usize> = from.to_vec();
        while let Some(j) = stack.pop() {
            for l in links.iter().filter(|l| l.child == j) {
                if seen.insert(l.parent) {
                    stack.push(l.parent);
                }
            }
        }
        seen
    };
    let mut down: BTreeSet<usize> = BTreeSet::new();
    let mut stack: Vec<usize> = roots
        .iter()
        .copied()
        .filter(|&r| extras[r].include_children)
        .collect();
    while let Some(j) = stack.pop() {
        for l in links.iter().filter(|l| l.parent == j) {
            if down.insert(l.child) {
                stack.push(l.child);
            }
        }
    }
    let mut starts: Vec<usize> = roots.clone();
    starts.extend(down.iter().copied());
    let selected = up(&starts);
    for (j, job) in jobs.iter().enumerate() {
        if constrained[j] && !selected.contains(&j) {
            let (f, path) = entry_path(job, file);
            diagnostics.push(
                note(
                    SUBSET_PARTIAL,
                    Severity::Warning,
                    format!(
                        "`{}` is related to the subset roots but no row of it is selected (set `include_children = true` on the root to take the rows that reference it); it is exported empty",
                        job.qualified
                    ),
                    &f,
                    &path,
                )
                .with_target(job.entity.id),
            );
        }
    }

    // Without keys the subset cannot run; the errors say why.
    usable.then_some(SubsetPlan {
        mode,
        dangling,
        roots,
        constrained,
        nodes,
        edges,
        node_job,
    })
}

impl SubsetPlan {
    /// The `subset` section of reports and manifests, without counts.
    pub(crate) fn info(&self, jobs: &[TableJob<'_>], extras: &[JobExtras]) -> SubsetInfo {
        let mut roots: Vec<RootInfo> = self
            .roots
            .iter()
            .map(|&j| RootInfo {
                entity: jobs[j].qualified.clone(),
                predicate: extras[j].predicate.as_ref().map(|(w, _)| w.clone()),
                sample: extras[j].sample.as_ref().map(|(s, _)| SampleInfo {
                    rows: s.rows,
                    percent: s.percent,
                    seed: s.percent.map(|_| s.seed.unwrap_or(0)),
                }),
                include_children: extras[j].include_children,
            })
            .collect();
        roots.sort_by(|a, b| a.entity.cmp(&b.entity));
        SubsetInfo {
            mode: match self.mode {
                SubsetMode::All => "all",
                SubsetMode::RelatedOnly => "related-only",
            },
            dangling: match self.dangling {
                Dangling::Follow => "follow",
                Dangling::Null => "null",
            },
            roots,
            entities: jobs
                .iter()
                .enumerate()
                .filter(|(j, _)| jobs[*j].entity.kind == EntityKind::Table)
                .map(|(j, job)| {
                    (
                        job.qualified.clone(),
                        HullInfo {
                            constrained: self.constrained[j],
                            selected: None,
                            pulled: None,
                        },
                    )
                })
                .collect(),
            key_limit: MAX_KEYS,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Selecting the rows

/// The rows a subset takes, per entity.
pub(crate) struct Selection {
    pub closure: Closure,
    /// Per job: the keys of the rows to export, for restricted entities.
    pub keys: Vec<Option<Vec<Tuple>>>,
}

pub(crate) enum SelectError {
    /// The run stops with this finding; nothing was written.
    Finding(Box<Diagnostic>),
    Core(CoreError),
}

impl From<CoreError> for SelectError {
    fn from(e: CoreError) -> Self {
        SelectError::Core(e)
    }
}

pub(crate) fn bounds(tuple: &Tuple) -> Vec<Bound> {
    tuple
        .iter()
        .map(|p| match p {
            Part::Int(n) => Bound::Number(n.to_string()),
            Part::Text(t) => Bound::Text(t.clone()),
        })
        .collect()
}

fn limit_finding(file: &str) -> SelectError {
    SelectError::Finding(Box::new(error(
        SUBSET_LIMIT,
        format!("the subset needs more than {MAX_KEYS} keys in memory; narrow `where` or `sample`"),
        file,
        "$.data",
    )))
}

/// Reads the roots, then follows the keys to the fixpoint, all in the read transaction.
pub(crate) async fn select_subset(
    reader: &mut AnyReader,
    resolved: &connections::Resolved,
    plan: &SubsetPlan,
    jobs: &[TableJob<'_>],
    extras: &[JobExtras],
    file: &str,
) -> Result<Selection, SelectError> {
    let mut closure = Closure::new(plan.nodes.clone(), plan.edges.clone());
    for &j in &plan.roots {
        let Some(node) = extras[j].node else { continue };
        let e = &extras[j];
        let columns = closure.probe_columns(node).to_vec();
        let pk = plan.nodes[node].pk.clone();
        let npk = pk.len();
        let rows_only = e.sample.as_ref().and_then(|(s, _)| s.rows);
        let percent = e
            .sample
            .as_ref()
            .and_then(|(s, _)| s.percent.map(|p| (p, s.seed.unwrap_or(0))));
        let request = TableRead {
            schema: jobs[j].namespace.to_owned(),
            table: jobs[j].entity.name.clone(),
            columns,
            order: RowOrder::Columns(pk),
            page: Page {
                filters: e
                    .predicate
                    .iter()
                    .map(|(w, _)| Filter::Sql(w.clone()))
                    .collect(),
                limit: rows_only,
                ..Page::default()
            },
        };
        let mut fail: Option<ClosureError> = None;
        let down = e.include_children;
        let read = reader
            .read_table(&request, &mut |values| {
                if let Some((p, seed)) = percent {
                    let key: Vec<&str> = values[..npk].iter().map(|v| v.unwrap_or("")).collect();
                    if !percent_keeps(seed, p, &key) {
                        return Ok(());
                    }
                }
                closure
                    .add_row(node, values, Origin::Root, down)
                    .map_err(|e| {
                        fail = Some(e);
                        AdapterError::Query("the subset cannot be built".to_owned())
                    })
            })
            .await;
        if let Err(e) = read {
            return Err(match fail {
                Some(ClosureError::Limit) => limit_finding(file),
                Some(ClosureError::BadKey) => SelectError::Finding(Box::new(error(
                    SUBSET_KEY,
                    format!(
                        "a key column of `{}` holds NULL or a value its type does not allow",
                        jobs[j].qualified
                    ),
                    file,
                    "$.data",
                ))),
                None => match &e {
                    AdapterError::Query(message) => SelectError::Finding(Box::new(error(
                        SERVER_REJECTED,
                        format!(
                            "the database rejected the read of `{}`: {}",
                            jobs[j].qualified,
                            resolved.scrub(message)
                        ),
                        file,
                        &e_path(&extras[j]),
                    ))),
                    AdapterError::Connection(_) => SelectError::Core(adapter_err(resolved, e)),
                },
            });
        }
    }
    while let Some(req) = closure.next_request() {
        let node = req.node;
        let columns = closure.probe_columns(node).to_vec();
        let job = plan.node_job[node];
        let request = TableRead {
            schema: jobs[job].namespace.to_owned(),
            table: jobs[job].entity.name.clone(),
            columns,
            order: RowOrder::Columns(plan.nodes[node].pk.clone()),
            page: Page {
                filters: vec![Filter::In {
                    columns: req.columns.clone(),
                    rows: req.tuples.iter().map(bounds).collect(),
                }],
                ..Page::default()
            },
        };
        let (origin, down) = if req.down {
            (Origin::Child, true)
        } else {
            (Origin::Parent, false)
        };
        let mut fail: Option<ClosureError> = None;
        let read = reader
            .read_table(&request, &mut |values| {
                closure.add_row(node, values, origin, down).map_err(|e| {
                    fail = Some(e);
                    AdapterError::Query("the subset cannot be built".to_owned())
                })
            })
            .await;
        if let Err(e) = read {
            return Err(match fail {
                Some(ClosureError::Limit) => limit_finding(file),
                Some(ClosureError::BadKey) => SelectError::Finding(Box::new(error(
                    SUBSET_KEY,
                    format!(
                        "a key column of `{}` holds NULL or a value its type does not allow",
                        jobs[job].qualified
                    ),
                    file,
                    "$.data",
                ))),
                None => SelectError::Core(adapter_err(resolved, e)),
            });
        }
    }
    let mut keys: Vec<Option<Vec<Tuple>>> = vec![None; jobs.len()];
    for (node, &job) in plan.node_job.iter().enumerate() {
        keys[job] = Some(closure.selected(node).into_iter().cloned().collect());
    }
    Ok(Selection { closure, keys })
}

fn e_path(e: &JobExtras) -> String {
    e.predicate
        .as_ref()
        .map(|(_, p)| p.clone())
        .or_else(|| e.sample.as_ref().map(|(_, p)| p.clone()))
        .unwrap_or_else(|| "$.data".to_owned())
}

// ---------------------------------------------------------------------------------------------
// Rows on their way to the writers

/// Masks and cuts the rows of one table. `None` from [`RowTransform::new`] means there is
/// nothing to do and rows pass unchanged.
pub(crate) struct RowTransform<'a> {
    masks: &'a [Option<PlannedMask>],
    key: Option<&'a MaskKey>,
    table: &'a str,
    names: Vec<String>,
    identity: Vec<usize>,
    seed_needed: bool,
    cuts: &'a [Cut],
    closure: Option<&'a Closure>,
    seen: Vec<Option<HashSet<u64>>>,
}

impl<'a> RowTransform<'a> {
    pub(crate) fn new(
        job: &'a TableJob,
        extras: &'a JobExtras,
        key: Option<&'a MaskKey>,
        closure: Option<&'a Closure>,
    ) -> Option<Self> {
        let masked = extras.masks.iter().any(Option::is_some);
        if !masked && extras.cuts.is_empty() {
            return None;
        }
        let e = job.entity;
        let single_unique = |id: &databee_model::Id| {
            e.primary_key.as_ref().is_some_and(|k| k.fields == [*id])
                || e.unique_keys.iter().any(|k| k.fields == [*id])
        };
        let identity: Vec<usize> = match &e.primary_key {
            Some(k) => k
                .fields
                .iter()
                .filter_map(|id| e.fields.iter().position(|f| f.id == *id))
                .collect(),
            None => (0..e.fields.len()).collect(),
        };
        Some(RowTransform {
            masks: &extras.masks,
            key,
            table: &job.qualified,
            names: e.fields.iter().map(|f| f.name.clone()).collect(),
            identity,
            seed_needed: extras
                .masks
                .iter()
                .flatten()
                .any(|m| matches!(m.mask.rule, MaskRule::ShiftDate(_))),
            cuts: &extras.cuts,
            closure,
            seen: extras
                .masks
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    m.as_ref()
                        .is_some_and(|m| m.mask.unique && single_unique(&e.fields[i].id))
                        .then(HashSet::new)
                })
                .collect(),
        })
    }

    /// The row after cutting and masking; the message never contains a value.
    pub(crate) fn apply(&mut self, values: &[Option<&str>]) -> Result<Vec<Option<String>>, String> {
        let mut row: Vec<Option<String>> = values.iter().map(|v| v.map(str::to_owned)).collect();
        for cut in self.cuts {
            let cut_now = match (cut.edge, self.closure) {
                (None, _) => true,
                (Some(edge), Some(closure)) => {
                    let mut tuple = Tuple::new();
                    let mut complete = true;
                    for (i, &f) in cut.fields.iter().enumerate() {
                        match values[f] {
                            Some(v) => match Part::parse(v, cut.parent_int[i]) {
                                Ok(p) => tuple.push(p),
                                Err(_) => complete = false,
                            },
                            None => complete = false,
                        }
                    }
                    complete && !closure.resolves(edge, &tuple)
                }
                (Some(_), None) => false,
            };
            if cut_now {
                for &f in &cut.fields {
                    row[f] = None;
                }
            }
        }
        let Some(key) = self.key else { return Ok(row) };
        let seed = if self.seed_needed {
            let identity: Vec<Option<&str>> = self.identity.iter().map(|&i| values[i]).collect();
            row_seed(key, self.table, &identity)
        } else {
            [0u8; 32]
        };
        for (i, m) in self.masks.iter().enumerate() {
            let Some(m) = m else { continue };
            // A cut key stays NULL.
            if row[i].is_none() && values[i].is_some() {
                continue;
            }
            let masked = m
                .mask
                .apply(key, values[i], &seed)
                .map_err(|e| format!("`{}.{}`: {e}", self.table, self.names[i]))?;
            if let (Some(seen), Some(out)) = (self.seen[i].as_mut(), masked.as_deref()) {
                let digest = Sha256::digest(out.as_bytes());
                let h = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
                if !seen.insert(h) {
                    return Err(format!(
                        "masked values of the unique column `{}.{}` collide; use `hash` or `fake`, which keep keys apart",
                        self.table, self.names[i]
                    ));
                }
            }
            row[i] = masked;
        }
        Ok(row)
    }
}
