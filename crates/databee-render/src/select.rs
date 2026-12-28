//! Views: which entities, columns and relationships a diagram shows.

use std::collections::{BTreeMap, BTreeSet};

use databee_diff::{ChangeSet, ObjectKind, Op};
use databee_model::{
    Diagnostic, Entity, EntityKind, Extensions, Field, ForeignKey, Id, IndexPart, IntBits,
    LogicalType, Project, Severity,
};

use crate::diagram::{Card, DEdge, DNode, Diagram, FindingLine, FooterLine, Marks, Row, State};
use crate::{Detail, RULE_UNKNOWN_ENTITY, View};

/// Names of one project, for display.
struct Names<'a> {
    namespaces: BTreeMap<Id, &'a str>,
    types: BTreeMap<Id, String>,
}

impl<'a> Names<'a> {
    fn new(project: &'a Project) -> Self {
        let namespaces: BTreeMap<Id, &str> = project
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.as_str()))
            .collect();
        let types = project
            .types
            .iter()
            .map(|t| {
                let ns = namespaces.get(&t.namespace).copied().unwrap_or("?");
                (t.id, qualified(ns, &t.name))
            })
            .collect();
        Names { namespaces, types }
    }

    fn namespace(&self, e: &Entity) -> &str {
        self.namespaces.get(&e.namespace).copied().unwrap_or("?")
    }

    fn display(&self, e: &Entity) -> String {
        qualified(self.namespace(e), &e.name)
    }
}

/// `name` in `public`, else `schema.name`.
fn qualified(namespace: &str, name: &str) -> String {
    if namespace == "public" {
        name.to_owned()
    } else {
        format!("{namespace}.{name}")
    }
}

fn native_type(ext: &Extensions) -> Option<&str> {
    ext.0
        .values()
        .find_map(|e| e.data.get("type").and_then(|t| t.as_str()))
}

/// The type as a short SQL spelling.
pub(crate) fn type_text(
    ty: &LogicalType,
    ext: &Extensions,
    types: &BTreeMap<Id, String>,
) -> String {
    if let Some(t) = native_type(ext) {
        return t.to_owned();
    }
    match ty {
        LogicalType::Bool => "boolean".into(),
        LogicalType::Int { bits } => match bits {
            IntBits::B16 => "smallint",
            IntBits::B32 => "integer",
            IntBits::B64 => "bigint",
        }
        .into(),
        LogicalType::Decimal { precision, scale } => format!("numeric({precision},{scale})"),
        LogicalType::Float { bits } => if *bits <= 32 { "float4" } else { "float8" }.into(),
        LogicalType::Text { max_len: None } => "text".into(),
        LogicalType::Text { max_len: Some(n) } => format!("varchar({n})"),
        LogicalType::Bytes => "bytea".into(),
        LogicalType::Uuid => "uuid".into(),
        LogicalType::Date => "date".into(),
        LogicalType::Time { tz } => if *tz { "timetz" } else { "time" }.into(),
        LogicalType::Timestamp { tz } => if *tz { "timestamptz" } else { "timestamp" }.into(),
        LogicalType::Interval => "interval".into(),
        LogicalType::Json => "jsonb".into(),
        LogicalType::Array { item } => {
            format!("{}[]", type_text(item, &Extensions::default(), types))
        }
        LogicalType::Object => "object".into(),
        LogicalType::Enum { type_id } => types
            .get(type_id)
            .cloned()
            .unwrap_or_else(|| "enum".to_owned()),
        LogicalType::Union { .. } => "union".into(),
        LogicalType::Native => "native".into(),
    }
}

/// True if `type_text` can only say `native` or `union` about the type.
fn is_opaque(ty: &LogicalType) -> bool {
    match ty {
        LogicalType::Native | LogicalType::Union { .. } => true,
        LogicalType::Array { item } => is_opaque(item),
        _ => false,
    }
}

/// Type of every field, nested ones included, by field ID: as the diagram spells it, except
/// that a MongoDB type the diagram calls `native` or `union` gets its BSON name.
pub fn field_type_texts(project: &Project) -> BTreeMap<Id, String> {
    fn add(fields: &[Field], types: &BTreeMap<Id, String>, out: &mut BTreeMap<Id, String>) {
        for f in fields {
            let bson = f
                .extensions
                .0
                .get("mongodb")
                .and_then(|e| e.data.get("bson_type"))
                .and_then(|t| t.as_str())
                .filter(|_| is_opaque(&f.ty));
            let text = match bson {
                Some(b) => b.to_owned(),
                None => type_text(&f.ty, &f.extensions, types),
            };
            out.insert(f.id, text);
            add(&f.children, types, out);
        }
    }
    let names = Names::new(project);
    let mut out = BTreeMap::new();
    for e in &project.entities {
        add(&e.fields, &names.types, &mut out);
    }
    out
}

/// Cardinality labels `(child, parent)` of every foreign key as the diagram draws them,
/// by foreign key ID: `0..1` or `0..n` at the child, `1` or `0..1` at the parent.
pub fn fk_cardinalities(project: &Project) -> BTreeMap<Id, (&'static str, &'static str)> {
    let mut out = BTreeMap::new();
    for e in &project.entities {
        for fk in &e.foreign_keys {
            let optional = e
                .fields
                .iter()
                .any(|f| fk.fields.contains(&f.id) && f.nullable);
            let child = if is_unique(e, &fk.fields) {
                Card::ZeroOne
            } else {
                Card::ZeroMany
            };
            let parent = if optional { Card::ZeroOne } else { Card::One };
            out.insert(fk.id, (child.label(), parent.label()));
        }
    }
    out
}

/// True if `fields` (as a set) is the primary key, a unique key or a plain unique index.
fn is_unique(e: &Entity, fields: &[Id]) -> bool {
    let want: BTreeSet<&Id> = fields.iter().collect();
    let same = |ids: &[Id]| ids.iter().collect::<BTreeSet<_>>() == want;
    e.primary_key.as_ref().is_some_and(|k| same(&k.fields))
        || e.unique_keys.iter().any(|k| same(&k.fields))
        || e.indexes.iter().any(|i| {
            let ids: Option<Vec<Id>> = i
                .parts
                .iter()
                .map(|p| match p {
                    IndexPart::Field(id) => Some(*id),
                    IndexPart::Expr(_) => None,
                })
                .collect();
            i.unique && i.predicate.is_none() && ids.is_some_and(|ids| same(&ids))
        })
}

fn marks(e: &Entity, f: &Field) -> Marks {
    let in_pk = e
        .primary_key
        .as_ref()
        .is_some_and(|k| k.fields.contains(&f.id));
    let sole_pk = e.primary_key.as_ref().is_some_and(|k| k.fields == [f.id]);
    Marks {
        pk: in_pk,
        fk: e.foreign_keys.iter().any(|k| k.fields.contains(&f.id)),
        uk: !sole_pk && is_unique(e, &[f.id]),
        ix: e.indexes.iter().any(|i| {
            i.parts
                .iter()
                .any(|p| matches!(p, IndexPart::Field(id) if *id == f.id))
        }),
    }
}

fn node_of(e: &Entity, names: &Names, group: usize, detail: Detail, overview: bool) -> DNode {
    let all: Vec<&Field> = e.fields.iter().collect();
    let shown: Vec<&Field> = match detail {
        Detail::Keys => all
            .iter()
            .copied()
            .filter(|f| {
                let m = marks(e, f);
                m.pk || m.fk
            })
            .collect(),
        _ => all.clone(),
    };
    let rows = if overview {
        Vec::new()
    } else {
        shown
            .iter()
            .map(|f| Row {
                id: f.id,
                name: f.name.clone(),
                ty: type_text(&f.ty, &f.extensions, &names.types),
                marks: marks(e, f),
                nullable: f.nullable,
                default: f
                    .default
                    .as_ref()
                    .map(|d| d.canonical.clone().unwrap_or_else(|| d.source.clone())),
                state: State::Same,
                note: None,
            })
            .collect::<Vec<_>>()
    };
    let hidden = if overview { 0 } else { all.len() - shown.len() };
    let field_name = |id: &Id| {
        e.fields
            .iter()
            .find(|f| f.id == *id)
            .map_or("?", |f| f.name.as_str())
            .to_owned()
    };
    let mut footer = Vec::new();
    if detail == Detail::Full && !overview {
        for i in &e.indexes {
            let parts: Vec<String> = i
                .parts
                .iter()
                .map(|p| match p {
                    IndexPart::Field(id) => field_name(id),
                    IndexPart::Expr(x) => x.source.clone(),
                })
                .collect();
            footer.push(FooterLine {
                text: format!(
                    "{}index {} ({})",
                    if i.unique { "unique " } else { "" },
                    i.name,
                    parts.join(", ")
                ),
                state: State::Same,
            });
        }
    }
    DNode {
        id: e.id,
        name: names.display(e),
        group,
        kind: match e.kind {
            EntityKind::Table => "table",
            EntityKind::Collection => "collection",
        },
        rows,
        hidden,
        footer,
        state: State::Same,
        note: None,
        findings: [0; 3],
        columns: e.fields.len(),
        primary_key: e
            .primary_key
            .as_ref()
            .map(|k| k.fields.iter().map(&field_name).collect())
            .unwrap_or_default(),
    }
}

/// The group frame of an entity: the first domain that lists it, else its namespace.
fn group_name(project: &Project, names: &Names, e: &Entity) -> String {
    if let Some(overlay) = &project.domains {
        let mut domains: Vec<_> = overlay.domains.iter().collect();
        domains.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        if let Some(d) = domains.iter().find(|d| d.entities.contains(&e.id)) {
            return d.name.clone();
        }
    }
    names.namespace(e).to_owned()
}

struct Build<'a> {
    project: &'a Project,
    names: Names<'a>,
    detail: Detail,
    overview: bool,
}

impl Build<'_> {
    fn nodes(&self, entities: &[&Entity]) -> (Vec<DNode>, Vec<String>) {
        let mut group_names: Vec<String> = entities
            .iter()
            .map(|e| group_name(self.project, &self.names, e))
            .collect();
        group_names.sort();
        group_names.dedup();
        let mut nodes: Vec<DNode> = entities
            .iter()
            .map(|e| {
                let g = group_name(self.project, &self.names, e);
                let group = group_names.iter().position(|n| *n == g).unwrap_or(0);
                node_of(e, &self.names, group, self.detail, self.overview)
            })
            .collect();
        nodes.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        (nodes, group_names)
    }
}

fn row_index(node: &DNode, fields: &[Id]) -> Option<usize> {
    fields
        .iter()
        .find_map(|f| node.rows.iter().position(|r| r.id == *f))
}

/// One foreign key as it appears in the diagram. The node ids and row fields are those of the
/// diagram, which differ from the foreign key's own ids for objects of an older model stage.
struct EdgeSource<'a> {
    child: &'a Entity,
    fk: &'a ForeignKey,
    parent: &'a Entity,
    child_node: Id,
    parent_node: Id,
    child_fields: Vec<Id>,
    parent_fields: Vec<Id>,
}

fn edge_of(
    src: &EdgeSource,
    nodes: &[DNode],
    index: &BTreeMap<Id, usize>,
    state: State,
) -> Option<DEdge> {
    let (&child_i, &parent_i) = (index.get(&src.child_node)?, index.get(&src.parent_node)?);
    let (e, fk) = (src.child, src.fk);
    let optional = e
        .fields
        .iter()
        .any(|f| fk.fields.contains(&f.id) && f.nullable);
    let col = |en: &Entity, ids: &[Id]| -> String {
        ids.iter()
            .map(|id| {
                en.fields
                    .iter()
                    .find(|f| f.id == *id)
                    .map_or("?", |f| f.name.as_str())
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    Some(DEdge {
        id: fk.id,
        name: fk.name.clone(),
        child: child_i,
        parent: parent_i,
        child_row: row_index(&nodes[child_i], &src.child_fields),
        parent_row: row_index(&nodes[parent_i], &src.parent_fields),
        child_card: if is_unique(e, &fk.fields) {
            Card::ZeroOne
        } else {
            Card::ZeroMany
        },
        parent_card: if optional { Card::ZeroOne } else { Card::One },
        state,
        inferred: fk.is_inferred(),
        text: format!(
            "{}({}) references {}({})",
            nodes[child_i].name,
            col(e, &fk.fields),
            nodes[parent_i].name,
            col(src.parent, &fk.target_fields)
        ),
    })
}

fn edges(
    entities: &[&Entity],
    by_id: &BTreeMap<Id, &Entity>,
    nodes: &[DNode],
    index: &BTreeMap<Id, usize>,
    states: &BTreeMap<Id, State>,
) -> Vec<DEdge> {
    let mut out = Vec::new();
    for e in entities {
        for fk in &e.foreign_keys {
            let Some(parent) = by_id.get(&fk.target_entity) else {
                continue;
            };
            let state = states.get(&fk.id).copied().unwrap_or(State::Same);
            let src = EdgeSource {
                child: e,
                fk,
                parent,
                child_node: e.id,
                parent_node: fk.target_entity,
                child_fields: fk.fields.clone(),
                parent_fields: fk.target_fields.clone(),
            };
            out.extend(edge_of(&src, nodes, index, state));
        }
    }
    sort_edges(&mut out);
    out
}

fn sort_edges(edges: &mut [DEdge]) {
    edges.sort_by(|a, b| {
        (a.child, a.parent, &a.name, a.id).cmp(&(b.child, b.parent, &b.name, b.id))
    });
}

/// Maps every id of an entity (fields, keys, indexes) to the entity.
fn owners(project: &Project) -> BTreeMap<Id, Id> {
    let mut m = BTreeMap::new();
    for e in &project.entities {
        m.insert(e.id, e.id);
        for f in &e.fields {
            m.insert(f.id, e.id);
        }
        for id in e
            .primary_key
            .iter()
            .map(|k| k.id)
            .chain(e.unique_keys.iter().map(|k| k.id))
            .chain(e.foreign_keys.iter().map(|k| k.id))
            .chain(e.checks.iter().map(|k| k.id))
            .chain(e.indexes.iter().map(|k| k.id))
        {
            m.insert(id, e.id);
        }
    }
    m
}

fn focus_set(project: &Project, start: Id, depth: u8) -> BTreeSet<Id> {
    let mut adjacent: BTreeMap<Id, BTreeSet<Id>> = BTreeMap::new();
    for e in &project.entities {
        for fk in &e.foreign_keys {
            adjacent.entry(e.id).or_default().insert(fk.target_entity);
            adjacent.entry(fk.target_entity).or_default().insert(e.id);
        }
    }
    let mut seen: BTreeSet<Id> = BTreeSet::from([start]);
    let mut frontier = vec![start];
    for _ in 0..depth {
        let mut next = Vec::new();
        for id in frontier {
            for n in adjacent.get(&id).into_iter().flatten() {
                if seen.insert(*n) {
                    next.push(*n);
                }
            }
        }
        frontier = next;
    }
    seen
}

fn count_findings(diagram: &mut Diagram, project: &Project, findings: &[Diagnostic]) {
    let owner = owners(project);
    let by_id: BTreeMap<Id, usize> = diagram
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id, i))
        .collect();
    for d in findings {
        let node = d
            .target
            .and_then(|t| owner.get(&t))
            .and_then(|e| by_id.get(e))
            .copied();
        if let Some(i) = node {
            let slot = match d.severity {
                Severity::Error => 0,
                Severity::Warning => 1,
                Severity::Info => 2,
            };
            diagram.nodes[i].findings[slot] += 1;
        }
        diagram.findings.push(FindingLine {
            rule: d.rule_id.clone(),
            severity: match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info => "info",
            },
            entity: node.map(|i| diagram.nodes[i].name.clone()),
            message: d.message.clone(),
        });
    }
}

/// Builds the diagram of a view; warnings concern the selection.
pub(crate) fn build(
    project: &Project,
    view: &View,
    detail: Detail,
    findings: &[Diagnostic],
) -> (Diagram, Vec<Diagnostic>) {
    let overview = matches!(view, View::Overview);
    let b = Build {
        project,
        names: Names::new(project),
        detail,
        overview,
    };
    let by_id: BTreeMap<Id, &Entity> = project.entities.iter().map(|e| (e.id, e)).collect();
    let mut warnings = Vec::new();
    let mut focus_id = None;
    let selected: Vec<&Entity> = match view {
        View::Erd {
            namespaces: Some(wanted),
        } => project
            .entities
            .iter()
            .filter(|e| wanted.iter().any(|w| w == b.names.namespace(e)))
            .collect(),
        View::Focus { entity, depth } => {
            if by_id.contains_key(entity) {
                focus_id = Some(*entity);
                let set = focus_set(project, *entity, *depth);
                project
                    .entities
                    .iter()
                    .filter(|e| set.contains(&e.id))
                    .collect()
            } else {
                warnings.push(
                    Diagnostic::new(
                        RULE_UNKNOWN_ENTITY,
                        Severity::Warning,
                        format!("focus entity {entity} is not in the model; nothing to draw"),
                    )
                    .with_target(*entity),
                );
                Vec::new()
            }
        }
        _ => project.entities.iter().collect(),
    };

    let (mut nodes, mut groups) = b.nodes(&selected);
    let mut texts = Vec::new();
    let mut fk_states: BTreeMap<Id, State> = BTreeMap::new();
    let mut removed_fks: Vec<Id> = Vec::new();
    if let View::Diff { changes, old } = view {
        let old_b = Build {
            project: old,
            names: Names::new(old),
            detail,
            overview,
        };
        let removed: Vec<&Entity> = old
            .entities
            .iter()
            .filter(|e| !changes.matches.contains_key(&e.id))
            .collect();
        let mut names: Vec<String> = groups.clone();
        names.extend(removed.iter().map(|e| group_name(old, &old_b.names, e)));
        names.sort();
        names.dedup();
        for n in &mut nodes {
            let g = group_name(project, &b.names, by_id[&n.id]);
            n.group = names.iter().position(|x| *x == g).unwrap_or(0);
        }
        for e in removed {
            removed_fks.extend(e.foreign_keys.iter().map(|fk| fk.id));
            let g = group_name(old, &old_b.names, e);
            let group = names.iter().position(|x| *x == g).unwrap_or(0);
            let mut n = node_of(e, &old_b.names, group, detail, overview);
            n.state = State::Removed;
            nodes.push(n);
        }
        groups = names;
        nodes.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        apply_diff(
            &mut nodes,
            changes,
            old,
            project,
            detail,
            &mut texts,
            &mut fk_states,
            &mut removed_fks,
        );
    }

    let index: BTreeMap<Id, usize> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut all_edges = edges(&selected, &by_id, &nodes, &index, &fk_states);
    if let View::Diff { changes, old } = view {
        let owner = owners(old);
        let old_by_id: BTreeMap<Id, &Entity> = old.entities.iter().map(|e| (e.id, e)).collect();
        let resolve = |id: Id| changes.counterpart(id).unwrap_or(id);
        for fk_id in &removed_fks {
            let Some(child) = owner.get(fk_id).and_then(|e| old_by_id.get(e)) else {
                continue;
            };
            let Some(fk) = child.foreign_keys.iter().find(|f| f.id == *fk_id) else {
                continue;
            };
            let Some(parent) = old_by_id.get(&fk.target_entity) else {
                continue;
            };
            let src = EdgeSource {
                child,
                fk,
                parent,
                child_node: resolve(child.id),
                parent_node: resolve(parent.id),
                child_fields: fk.fields.iter().map(|f| resolve(*f)).collect(),
                parent_fields: fk.target_fields.iter().map(|f| resolve(*f)).collect(),
            };
            all_edges.extend(edge_of(&src, &nodes, &index, State::Removed));
        }
        sort_edges(&mut all_edges);
    }
    let focus = focus_id.and_then(|id| index.get(&id).copied());
    let title = match view {
        View::Erd { .. } => format!("{}: entity relationship diagram", project.name),
        View::Focus { .. } => format!("{}: focus view", project.name),
        View::Diff { .. } => format!("{}: changes since the snapshot", project.name),
        View::Overview => format!("{}: overview", project.name),
    };
    let mut diagram = Diagram {
        title,
        nodes,
        edges: all_edges,
        groups,
        changes: texts,
        findings: Vec::new(),
        focus,
        overview,
        diff: matches!(view, View::Diff { .. }),
    };
    count_findings(&mut diagram, project, findings);
    (diagram, warnings)
}

fn raise(state: &mut State, to: State) {
    if *state == State::Same {
        *state = to;
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_diff(
    nodes: &mut [DNode],
    changes: &ChangeSet,
    old: &Project,
    new: &Project,
    detail: Detail,
    texts: &mut Vec<String>,
    fk_states: &mut BTreeMap<Id, State>,
    removed_fk: &mut Vec<Id>,
) {
    let (old_owner, new_owner) = (owners(old), owners(new));
    let resolve = |id: Id| changes.counterpart(id).unwrap_or(id);
    let node_of_id = |nodes: &[DNode], id: Id| nodes.iter().position(|n| n.id == id);
    let old_names = Names::new(old);
    let old_entities: BTreeMap<Id, &Entity> = old.entities.iter().map(|e| (e.id, e)).collect();
    let entity_name = |nodes: &[DNode], id: Id| {
        node_of_id(nodes, id).map_or_else(|| id.to_string(), |i| nodes[i].name.clone())
    };

    for ch in changes.iter() {
        match (ch.kind, &ch.op) {
            (ObjectKind::Entity, Op::Add) => {
                if let Some(i) = node_of_id(nodes, ch.object) {
                    nodes[i].state = State::Added;
                    texts.push(format!("{}: {} added", nodes[i].name, nodes[i].kind));
                }
            }
            (ObjectKind::Entity, Op::Remove) => {
                if let Some(i) = node_of_id(nodes, ch.object) {
                    texts.push(format!("{}: {} removed", nodes[i].name, nodes[i].kind));
                }
            }
            (ObjectKind::Entity, Op::Rename { from, to }) => {
                if let Some(i) = node_of_id(nodes, resolve(ch.object)) {
                    nodes[i].state = State::Renamed;
                    nodes[i].note = Some(format!("renamed from {from}"));
                    texts.push(format!("{}: renamed from {from} to {to}", nodes[i].name));
                }
            }
            (
                ObjectKind::Entity,
                Op::Modify {
                    path,
                    old: o,
                    new: n,
                },
            ) => {
                if let Some(i) = node_of_id(nodes, resolve(ch.object)) {
                    raise(&mut nodes[i].state, State::Changed);
                    texts.push(format!(
                        "{}: {path} changed from {} to {}",
                        nodes[i].name,
                        o.as_deref().unwrap_or("none"),
                        n.as_deref().unwrap_or("none")
                    ));
                }
            }
            (
                ObjectKind::Entity,
                Op::PossibleRename {
                    removed,
                    added,
                    score,
                },
            ) => {
                for id in [*removed, *added] {
                    if let Some(i) = node_of_id(nodes, id) {
                        nodes[i].state = State::PossibleRename;
                    }
                }
                texts.push(format!(
                    "{}: possibly renamed to {} (similarity {score:.2})",
                    entity_name(nodes, *removed),
                    entity_name(nodes, *added)
                ));
            }
            (ObjectKind::Field, op) => {
                let apply_op = |nodes: &mut [DNode], texts: &mut Vec<String>| match op {
                    Op::Add => {
                        let Some(i) = new_owner
                            .get(&ch.object)
                            .and_then(|e| node_of_id(nodes, *e))
                        else {
                            return;
                        };
                        if let Some(r) = nodes[i].rows.iter_mut().find(|r| r.id == ch.object) {
                            r.state = State::Added;
                        }
                        let name = field_name_new(new, ch.object);
                        texts.push(format!("{}: column {name} added", nodes[i].name));
                    }
                    Op::Remove => {
                        let Some(oe) = old_owner.get(&ch.object).and_then(|e| old_entities.get(e))
                        else {
                            return;
                        };
                        let Some(i) = node_of_id(nodes, resolve(oe.id)) else {
                            return;
                        };
                        insert_removed_row(
                            &mut nodes[i],
                            oe,
                            ch.object,
                            &old_names,
                            changes,
                            detail,
                        );
                        let name = oe
                            .fields
                            .iter()
                            .find(|f| f.id == ch.object)
                            .map_or("?", |f| f.name.as_str());
                        texts.push(format!("{}: column {name} removed", nodes[i].name));
                    }
                    Op::Rename { from, to } => {
                        let id = resolve(ch.object);
                        let Some(i) = new_owner.get(&id).and_then(|e| node_of_id(nodes, *e)) else {
                            return;
                        };
                        if let Some(r) = nodes[i].rows.iter_mut().find(|r| r.id == id) {
                            r.state = State::Renamed;
                            r.note = Some(format!("was {from}"));
                        }
                        texts.push(format!("{}: column {from} renamed to {to}", nodes[i].name));
                    }
                    Op::Modify {
                        path,
                        old: o,
                        new: n,
                    } => {
                        let id = resolve(ch.object);
                        let Some(i) = new_owner.get(&id).and_then(|e| node_of_id(nodes, *e)) else {
                            return;
                        };
                        let note = format!(
                            "{path}: {} -> {}",
                            o.as_deref().unwrap_or("none"),
                            n.as_deref().unwrap_or("none")
                        );
                        let name = field_name_new(new, id);
                        if let Some(r) = nodes[i].rows.iter_mut().find(|r| r.id == id) {
                            r.state = State::Changed;
                            r.note = Some(note.clone());
                        } else {
                            raise(&mut nodes[i].state, State::Changed);
                        }
                        texts.push(format!("{}: column {name} {note}", nodes[i].name));
                    }
                    Op::PossibleRename { removed, added, .. } => {
                        for id in [*removed, *added] {
                            for node in nodes.iter_mut() {
                                if let Some(r) = node.rows.iter_mut().find(|r| r.id == id) {
                                    r.state = State::PossibleRename;
                                }
                            }
                        }
                        let (rn, an) = (field_name_old(old, *removed), field_name_new(new, *added));
                        let at = new_owner
                            .get(added)
                            .map_or_else(String::new, |e| entity_name(nodes, *e));
                        texts.push(format!("{at}: column {rn} possibly renamed to {an}"));
                    }
                };
                apply_op(nodes, texts);
            }
            (ObjectKind::ForeignKey, Op::Add) => {
                fk_states.insert(ch.object, State::Added);
                note_constraint(nodes, texts, &new_owner, ch.object, "foreign key added");
            }
            (ObjectKind::ForeignKey, Op::Remove) => {
                removed_fk.push(ch.object);
                note_removed(
                    nodes,
                    texts,
                    &old_owner,
                    resolve,
                    ch.object,
                    "foreign key removed",
                );
            }
            (ObjectKind::ForeignKey, Op::Modify { path, .. }) => {
                fk_states.insert(resolve(ch.object), State::Changed);
                note_constraint(
                    nodes,
                    texts,
                    &new_owner,
                    resolve(ch.object),
                    &format!("foreign key {path} changed"),
                );
            }
            (
                ObjectKind::PrimaryKey
                | ObjectKind::UniqueKey
                | ObjectKind::ForeignKey
                | ObjectKind::Check
                | ObjectKind::Index,
                op,
            ) => {
                let label = match ch.kind {
                    ObjectKind::PrimaryKey => "primary key",
                    ObjectKind::UniqueKey => "unique key",
                    ObjectKind::ForeignKey => "foreign key",
                    ObjectKind::Check => "check",
                    _ => "index",
                };
                match op {
                    Op::Add => {
                        note_constraint(
                            nodes,
                            texts,
                            &new_owner,
                            ch.object,
                            &format!("{label} added"),
                        );
                        mark_footer(nodes, new, ch.object, &new_owner, State::Added);
                    }
                    Op::Remove => note_removed(
                        nodes,
                        texts,
                        &old_owner,
                        resolve,
                        ch.object,
                        &format!("{label} removed"),
                    ),
                    Op::Rename { from, to } => note_constraint(
                        nodes,
                        texts,
                        &new_owner,
                        resolve(ch.object),
                        &format!("{label} renamed from {from} to {to}"),
                    ),
                    Op::Modify { path, .. } => {
                        note_constraint(
                            nodes,
                            texts,
                            &new_owner,
                            resolve(ch.object),
                            &format!("{label} {path} changed"),
                        );
                        mark_footer(nodes, new, resolve(ch.object), &new_owner, State::Changed);
                    }
                    Op::PossibleRename { .. } => {}
                }
            }
            (ObjectKind::Namespace | ObjectKind::Type, op) => {
                let what = if ch.kind == ObjectKind::Type {
                    "type"
                } else {
                    "namespace"
                };
                let text = match op {
                    Op::Add => format!("{what} added"),
                    Op::Remove => format!("{what} removed"),
                    Op::Rename { from, to } => format!("{what} renamed from {from} to {to}"),
                    Op::Modify { path, .. } => format!("{what} {path} changed"),
                    Op::PossibleRename { .. } => continue,
                };
                texts.push(text);
            }
        }
    }
}

fn field_name_new(p: &Project, id: Id) -> String {
    p.entities
        .iter()
        .flat_map(|e| &e.fields)
        .find(|f| f.id == id)
        .map_or_else(|| "?".to_owned(), |f| f.name.clone())
}

fn field_name_old(p: &Project, id: Id) -> String {
    field_name_new(p, id)
}

fn note_constraint(
    nodes: &mut [DNode],
    texts: &mut Vec<String>,
    owner: &BTreeMap<Id, Id>,
    id: Id,
    what: &str,
) {
    if let Some(i) = owner
        .get(&id)
        .and_then(|e| nodes.iter().position(|n| n.id == *e))
    {
        raise(&mut nodes[i].state, State::Changed);
        texts.push(format!("{}: {what}", nodes[i].name));
    }
}

fn note_removed(
    nodes: &mut [DNode],
    texts: &mut Vec<String>,
    owner: &BTreeMap<Id, Id>,
    resolve: impl Fn(Id) -> Id,
    id: Id,
    what: &str,
) {
    if let Some(i) = owner
        .get(&id)
        .map(|e| resolve(*e))
        .and_then(|e| nodes.iter().position(|n| n.id == e))
    {
        raise(&mut nodes[i].state, State::Changed);
        texts.push(format!("{}: {what}", nodes[i].name));
    }
}

/// Marks the footer line of an index that was added or changed.
fn mark_footer(
    nodes: &mut [DNode],
    project: &Project,
    id: Id,
    owner: &BTreeMap<Id, Id>,
    state: State,
) {
    let Some(entity) = owner.get(&id) else { return };
    let Some(node) = nodes.iter_mut().find(|n| n.id == *entity) else {
        return;
    };
    let Some(e) = project.entities.iter().find(|e| e.id == *entity) else {
        return;
    };
    if let Some(pos) = e.indexes.iter().position(|i| i.id == id)
        && let Some(line) = node.footer.get_mut(pos)
    {
        line.state = state;
    }
}

/// Inserts the row of a removed column after the row of its predecessor.
fn insert_removed_row(
    node: &mut DNode,
    old_entity: &Entity,
    field: Id,
    names: &Names,
    changes: &ChangeSet,
    detail: Detail,
) {
    let Some(pos) = old_entity.fields.iter().position(|f| f.id == field) else {
        return;
    };
    let f = &old_entity.fields[pos];
    let m = marks(old_entity, f);
    if detail == Detail::Keys && !(m.pk || m.fk) {
        return;
    }
    let row = Row {
        id: f.id,
        name: f.name.clone(),
        ty: type_text(&f.ty, &f.extensions, &names.types),
        marks: m,
        nullable: f.nullable,
        default: f
            .default
            .as_ref()
            .map(|d| d.canonical.clone().unwrap_or_else(|| d.source.clone())),
        state: State::Removed,
        note: None,
    };
    let anchor = old_entity.fields[..pos]
        .iter()
        .rev()
        .find_map(|p| {
            let id = changes.counterpart(p.id).unwrap_or(p.id);
            node.rows.iter().position(|r| r.id == id)
        })
        .map_or(0, |i| i + 1);
    node.rows.insert(anchor, row);
}
