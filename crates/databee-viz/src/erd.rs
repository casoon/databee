//! Entity relationship diagrams as Mermaid and Graphviz DOT.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use databee_model::{Entity, EntityKind, Field, ForeignKey, Id, IndexPart, Project};

use crate::layout::Layout;
use crate::pgtype::{enum_names, pg, pg_type, short_type};

#[derive(Clone, Debug)]
pub struct ErdOptions {
    /// Only entities of these namespaces.
    pub namespaces: Option<Vec<String>>,
    /// Only these entities.
    pub entities: Option<Vec<Id>>,
    pub show_types: bool,
    /// Positions for DOT (`pos="x,y!"`).
    pub layout: Option<Layout>,
}

impl Default for ErdOptions {
    fn default() -> Self {
        ErdOptions {
            namespaces: None,
            entities: None,
            show_types: true,
            layout: None,
        }
    }
}

struct Node<'a> {
    entity: &'a Entity,
    /// `name` in `public`, else `schema.name`.
    display: String,
}

struct Relation<'a> {
    child: usize,
    parent: usize,
    fk: &'a ForeignKey,
    one_to_one: bool,
    optional: bool,
}

struct Selection<'a> {
    project: &'a Project,
    nodes: Vec<Node<'a>>,
    relations: Vec<Relation<'a>>,
    enums: BTreeMap<Id, String>,
}

impl<'a> Selection<'a> {
    fn new(project: &'a Project, opts: &ErdOptions) -> Self {
        let ns: BTreeMap<Id, &str> = project
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.as_str()))
            .collect();
        let ns_name = |e: &Entity| ns.get(&e.namespace).copied().unwrap_or("?");
        let mut nodes: Vec<Node> = project
            .entities
            .iter()
            .filter(|e| e.kind == EntityKind::Table)
            .filter(|e| {
                opts.namespaces
                    .as_ref()
                    .is_none_or(|n| n.iter().any(|x| x == ns_name(e)))
            })
            .filter(|e| opts.entities.as_ref().is_none_or(|ids| ids.contains(&e.id)))
            .map(|e| Node {
                entity: e,
                display: if ns_name(e) == "public" {
                    e.name.clone()
                } else {
                    format!("{}.{}", ns_name(e), e.name)
                },
            })
            .collect();
        nodes.sort_by(|a, b| (&a.display, a.entity.id).cmp(&(&b.display, b.entity.id)));
        let index: BTreeMap<Id, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.entity.id, i))
            .collect();

        let mut relations = Vec::new();
        for (child, node) in nodes.iter().enumerate() {
            let e = node.entity;
            let mut fks: Vec<&ForeignKey> =
                e.foreign_keys.iter().filter(|k| !k.is_inferred()).collect();
            fks.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
            for fk in fks {
                let Some(&parent) = index.get(&fk.target_entity) else {
                    continue;
                };
                relations.push(Relation {
                    child,
                    parent,
                    fk,
                    one_to_one: is_unique(e, &fk.fields),
                    optional: e
                        .fields
                        .iter()
                        .any(|f| fk.fields.contains(&f.id) && f.nullable),
                });
            }
        }
        Selection {
            project,
            nodes,
            relations,
            enums: enum_names(project),
        }
    }

    fn type_text(&self, f: &Field) -> String {
        short_type(&pg_type(&f.ty, pg(&f.extensions), &self.enums))
    }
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

/// Key markers of one field: `PK`, `FK`, `UK` (single-column unique).
fn markers(e: &Entity, f: &Field) -> Vec<&'static str> {
    let mut out = Vec::new();
    if e.primary_key
        .as_ref()
        .is_some_and(|k| k.fields.contains(&f.id))
    {
        out.push("PK");
    }
    if e.foreign_keys
        .iter()
        .any(|k| k.fields.contains(&f.id) && !k.is_inferred())
    {
        out.push("FK");
    }
    if is_unique(e, &[f.id]) && e.primary_key.as_ref().is_none_or(|k| k.fields != [f.id]) {
        out.push("UK");
    }
    out
}

fn mermaid_ident(display: &str, used: &mut BTreeSet<String>) -> String {
    let mut ident: String = display
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !ident.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        ident.insert_str(0, "e_");
    }
    let base = ident.clone();
    let mut n = 2;
    while !used.insert(ident.clone()) {
        ident = format!("{base}_{n}");
        n += 1;
    }
    ident
}

fn mermaid_word(text: &str, extra: &str) -> String {
    let mut s: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || extra.contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        s.push('_');
    }
    s
}

fn mermaid_text(text: &str) -> String {
    text.replace('"', "'").replace(['\n', '\r'], " ")
}

/// Mermaid `erDiagram`. Attributes carry type, name and `PK`/`FK`/`UK`; without
/// `show_types` the type is the placeholder `col`, because Mermaid requires one.
pub fn erd_mermaid(project: &Project, opts: &ErdOptions) -> String {
    let sel = Selection::new(project, opts);
    let mut used = BTreeSet::new();
    let idents: Vec<String> = sel
        .nodes
        .iter()
        .map(|n| mermaid_ident(&n.display, &mut used))
        .collect();
    let mut out = String::from("erDiagram\n");
    for (node, ident) in sel.nodes.iter().zip(&idents) {
        let head = if *ident == node.display {
            ident.clone()
        } else {
            format!("{ident}[\"{}\"]", mermaid_text(&node.display))
        };
        let e = node.entity;
        if e.fields.is_empty() {
            let _ = writeln!(out, "    {head}");
            continue;
        }
        let _ = writeln!(out, "    {head} {{");
        for f in &e.fields {
            let ty = if opts.show_types {
                mermaid_word(&sel.type_text(f), "-()[]")
            } else {
                "col".to_owned()
            };
            let mut line = format!("        {ty} {}", mermaid_word(&f.name, "-"));
            let keys = markers(e, f);
            if !keys.is_empty() {
                let _ = write!(line, " {}", keys.join(", "));
            }
            if let Some(c) = &f.comment {
                let _ = write!(line, " \"{}\"", mermaid_text(c));
            }
            let _ = writeln!(out, "{line}");
        }
        let _ = writeln!(out, "    }}");
    }
    for r in &sel.relations {
        let left = if r.optional { "|o" } else { "||" };
        let right = if r.one_to_one { "o|" } else { "o{" };
        let _ = writeln!(
            out,
            "    {} {left}--{right} {} : \"{}\"",
            idents[r.parent],
            idents[r.child],
            mermaid_text(&r.fk.name)
        );
    }
    out
}

fn dot_quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Graphviz `digraph`: one HTML table per entity, one edge per foreign key field
/// pair from the FK field to the target field. Positions from the layout become
/// `pos="x,y!"` (use `neato -n` style layouts).
pub fn erd_dot(project: &Project, opts: &ErdOptions) -> String {
    let sel = Selection::new(project, opts);
    let positions = opts.layout.as_ref().map(|l| &l.entities);
    let positioned = sel
        .nodes
        .iter()
        .any(|n| positions.is_some_and(|p| p.contains_key(&n.entity.id)));
    let mut out = format!("digraph {} {{\n", dot_quote(&project.name));
    if positioned {
        out.push_str("  layout=neato;\n");
    } else {
        out.push_str("  rankdir=LR;\n");
    }
    out.push_str("  node [shape=plain, fontname=\"Helvetica\"];\n");
    out.push_str("  edge [fontname=\"Helvetica\", fontsize=10];\n");
    for node in &sel.nodes {
        let e = node.entity;
        let cols = if opts.show_types { 3 } else { 2 };
        let mut label = String::from("<<TABLE BORDER=\"0\" CELLBORDER=\"1\" CELLSPACING=\"0\">");
        let _ = write!(
            label,
            "<TR><TD COLSPAN=\"{cols}\" BGCOLOR=\"lightgrey\"><B>{}</B></TD></TR>",
            html(&node.display)
        );
        for f in &e.fields {
            let _ = write!(
                label,
                "<TR><TD PORT=\"{}\" ALIGN=\"LEFT\">{}</TD>",
                html(&f.name),
                html(&f.name)
            );
            if opts.show_types {
                let _ = write!(label, "<TD ALIGN=\"LEFT\">{}</TD>", html(&sel.type_text(f)));
            }
            let _ = write!(label, "<TD>{}</TD></TR>", markers(e, f).join(", "));
        }
        label.push_str("</TABLE>>");
        let mut attrs = format!("label={label}");
        if let Some(p) = positions.and_then(|p| p.get(&e.id)) {
            let _ = write!(attrs, ", pos=\"{},{}!\"", p.x, p.y);
        }
        let _ = writeln!(out, "  {} [{attrs}];", dot_quote(&node.display));
    }
    let name_of =
        |ids: &BTreeMap<Id, &str>, id: &Id| ids.get(id).copied().unwrap_or("?").to_owned();
    let mut field_names: BTreeMap<Id, &str> = BTreeMap::new();
    for e in &sel.project.entities {
        for f in &e.fields {
            field_names.insert(f.id, f.name.as_str());
        }
    }
    for r in &sel.relations {
        for (i, (from, to)) in r.fk.fields.iter().zip(&r.fk.target_fields).enumerate() {
            let label = if i == 0 {
                format!(" [label={}]", dot_quote(&r.fk.name))
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "  {}:{} -> {}:{}{label};",
                dot_quote(&sel.nodes[r.child].display),
                dot_quote(&name_of(&field_names, from)),
                dot_quote(&sel.nodes[r.parent].display),
                dot_quote(&name_of(&field_names, to)),
            );
        }
    }
    out.push_str("}\n");
    out
}
