//! DBML export. Conventions that make the round trip exact:
//!
//! - A foreign key, unique key, check or index name is written only if the name
//!   is not generated; a missing name on import means "generated".
//! - A single-column primary key or unique key with the PostgreSQL default name
//!   becomes a column setting; every other key goes into the `indexes` block
//!   (`pk`, or `unique` plus `note: 'constraint'` for unique constraints).
//! - Namespace comments travel in the project setting `schema_notes` (JSON).

use std::collections::BTreeMap;
use std::fmt::Write;

use databee_model::{
    Diagnostic, Entity, EntityKind, Extensions, Field, ForeignKey, Id, IndexPart, Project,
    RefAction, Severity,
};
use serde_json::{Map, Value};

use crate::pgtype::{enum_names, pg, pg_type, short_type};

/// Marks an `indexes` entry as a unique constraint instead of a unique index.
pub(crate) const CONSTRAINT_MARKER: &str = "constraint";

pub(crate) fn is_plain_ident(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn escape(text: &str, quote: char) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

fn ident(name: &str) -> String {
    if is_plain_ident(name) {
        name.to_owned()
    } else {
        format!("\"{}\"", escape(name, '"'))
    }
}

fn string(text: &str) -> String {
    format!("'{}'", escape(text, '\''))
}

fn expr_literal(text: &str) -> String {
    format!("`{}`", text.replace('`', "'"))
}

fn is_plain_type(s: &str) -> bool {
    let mut t = s;
    while let Some(inner) = t.strip_suffix("[]") {
        t = inner;
    }
    let base = match t.find('(') {
        Some(i) => {
            let Some(args) = t[i + 1..].strip_suffix(')') else {
                return false;
            };
            if !args
                .chars()
                .all(|c| c.is_ascii_digit() || c == ',' || c == ' ')
            {
                return false;
            }
            &t[..i]
        }
        None => t,
    };
    base.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

fn type_token(text: &str) -> String {
    let short = short_type(text);
    if is_plain_type(&short) {
        short
    } else {
        format!("\"{}\"", escape(&short, '"'))
    }
}

struct Ctx<'a> {
    namespaces: BTreeMap<Id, &'a str>,
    fields: BTreeMap<Id, &'a str>,
    entities: BTreeMap<Id, &'a Entity>,
    enums: BTreeMap<Id, String>,
}

impl<'a> Ctx<'a> {
    fn qualified(&self, ns: Id, name: &str) -> String {
        match self.namespaces.get(&ns).copied() {
            Some("public") | None => ident(name),
            Some(schema) => format!("{}.{}", ident(schema), ident(name)),
        }
    }

    fn table(&self, e: &Entity) -> String {
        self.qualified(e.namespace, &e.name)
    }

    fn column(&self, id: &Id) -> String {
        ident(self.fields.get(id).copied().unwrap_or("?"))
    }

    fn columns(&self, ids: &[Id]) -> String {
        let names: Vec<String> = ids.iter().map(|i| self.column(i)).collect();
        if names.len() == 1 {
            names[0].clone()
        } else {
            format!("({})", names.join(", "))
        }
    }

    fn endpoint(&self, e: &Entity, ids: &[Id]) -> String {
        let cols = if ids.len() == 1 {
            self.column(&ids[0])
        } else {
            let names: Vec<String> = ids.iter().map(|i| self.column(i)).collect();
            format!("({})", names.join(", "))
        };
        format!("{}.{cols}", self.table(e))
    }
}

fn action(a: RefAction) -> Option<&'static str> {
    match a {
        RefAction::NoAction => None,
        RefAction::Restrict => Some("restrict"),
        RefAction::Cascade => Some("cascade"),
        RefAction::SetNull => Some("set null"),
        RefAction::SetDefault => Some("set default"),
    }
}

fn same_fields(a: &[Id], b: &[Id]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

fn is_one_to_one(e: &Entity, fk: &ForeignKey) -> bool {
    e.primary_key
        .as_ref()
        .is_some_and(|k| same_fields(&k.fields, &fk.fields))
        || e.unique_keys
            .iter()
            .any(|k| same_fields(&k.fields, &fk.fields))
}

fn index_settings(parts: &[&str]) -> String {
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(", "))
    }
}

fn column_line(ctx: &Ctx, e: &Entity, f: &Field) -> String {
    let default_name = |suffix: &str, f: &Field| format!("{}_{}_{suffix}", e.name, f.name);
    let mut settings: Vec<String> = Vec::new();
    if let Some(pk) = &e.primary_key
        && pk.fields == [f.id]
        && pk
            .name
            .as_deref()
            .is_none_or(|n| n == format!("{}_pkey", e.name))
    {
        settings.push("pk".into());
    }
    if !f.nullable {
        settings.push("not null".into());
    }
    if e.unique_keys.iter().any(|k| {
        k.fields == [f.id]
            && !k.name_generated
            && k.name.as_deref() == Some(default_name("key", f).as_str())
    }) {
        settings.push("unique".into());
    }
    if let Some(d) = &f.default {
        settings.push(format!(
            "default: {}",
            expr_literal(d.canonical.as_deref().unwrap_or(&d.source))
        ));
    }
    if let Some(c) = &f.comment {
        settings.push(format!("note: {}", string(c)));
    }
    let ty = type_token(&pg_type(&f.ty, pg(&f.extensions), &ctx.enums));
    let mut line = format!("  {} {ty}", ident(&f.name));
    if !settings.is_empty() {
        let _ = write!(line, " [{}]", settings.join(", "));
    }
    line
}

fn indexes_block(ctx: &Ctx, e: &Entity) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(pk) = &e.primary_key {
        let default = format!("{}_pkey", e.name);
        let column_level = pk.fields.len() == 1 && pk.name.as_deref().is_none_or(|n| n == default);
        if !column_level {
            let mut s = vec!["pk".to_owned()];
            if let Some(n) = pk.name.as_deref().filter(|n| *n != default) {
                s.push(format!("name: {}", string(n)));
            }
            let s: Vec<&str> = s.iter().map(String::as_str).collect();
            lines.push(format!("{}{}", ctx.columns(&pk.fields), index_settings(&s)));
        }
    }
    let mut uniques: Vec<_> = e.unique_keys.iter().collect();
    uniques.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    for k in uniques {
        let column_level = k.fields.len() == 1
            && !k.name_generated
            && k.fields.first().is_some_and(|id| {
                k.name.as_deref()
                    == Some(
                        format!(
                            "{}_{}_key",
                            e.name,
                            ctx.fields.get(id).copied().unwrap_or("?")
                        )
                        .as_str(),
                    )
            });
        if column_level {
            continue;
        }
        let mut s = vec!["unique".to_owned()];
        if let (Some(n), false) = (&k.name, k.name_generated) {
            s.push(format!("name: {}", string(n)));
        }
        s.push(format!("note: {}", string(CONSTRAINT_MARKER)));
        let s: Vec<&str> = s.iter().map(String::as_str).collect();
        lines.push(format!("{}{}", ctx.columns(&k.fields), index_settings(&s)));
    }
    let mut indexes: Vec<_> = e.indexes.iter().collect();
    indexes.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    for i in indexes {
        let parts: Vec<String> = i
            .parts
            .iter()
            .map(|p| match p {
                IndexPart::Field(id) => ctx.column(id),
                IndexPart::Expr(x) => expr_literal(x.canonical.as_deref().unwrap_or(&x.source)),
            })
            .collect();
        if parts.is_empty() {
            continue;
        }
        let target = if parts.len() == 1 {
            parts[0].clone()
        } else {
            format!("({})", parts.join(", "))
        };
        let mut s: Vec<String> = Vec::new();
        if i.unique {
            s.push("unique".into());
        }
        if !i.name_generated {
            s.push(format!("name: {}", string(&i.name)));
        }
        if let Some(m) = pg(&i.extensions)
            .and_then(|d| d.get("method"))
            .and_then(Value::as_str)
            .filter(|m| is_plain_ident(m))
        {
            s.push(format!("type: {m}"));
        }
        let s: Vec<&str> = s.iter().map(String::as_str).collect();
        lines.push(format!("{target}{}", index_settings(&s)));
    }
    lines
}

pub const LOSS: &str = "DB-DBML-004";

fn loss(target: Id, message: String) -> Diagnostic {
    Diagnostic::new(LOSS, Severity::Warning, message).with_target(target)
}

/// Extension data the DBML export does not write; `written` are the handled keys,
/// `derived` keys that are regenerated and therefore not a loss.
fn ext_losses(
    ext: &Extensions,
    written: &[&str],
    derived: &[&str],
    target: Id,
    what: &str,
    out: &mut Vec<Diagnostic>,
) {
    for (dialect, e) in &ext.0 {
        match e.data.as_object() {
            Some(map) if dialect == "postgres" => {
                let mut deferrable = false;
                for key in map.keys() {
                    if written.contains(&key.as_str()) || derived.contains(&key.as_str()) {
                        continue;
                    }
                    match key.as_str() {
                        "deferrable" | "initially_deferred" => {
                            if !deferrable {
                                deferrable = true;
                                out.push(loss(
                                    target,
                                    format!("{what}: DEFERRABLE setting not written to DBML"),
                                ));
                            }
                        }
                        "include" => out.push(loss(
                            target,
                            format!("{what}: INCLUDE columns not written to DBML"),
                        )),
                        "identity" => out.push(loss(
                            target,
                            format!("{what}: identity column setting not written to DBML"),
                        )),
                        "generated" => out.push(loss(
                            target,
                            format!("{what}: generated column expression not written to DBML"),
                        )),
                        k => out.push(loss(
                            target,
                            format!("{what}: postgres extension data `{k}` not written to DBML"),
                        )),
                    }
                }
            }
            _ => out.push(loss(
                target,
                format!("{what}: `{dialect}` extension data not written to DBML"),
            )),
        }
    }
}

fn fields_losses(what: &str, fields: &[Field], out: &mut Vec<Diagnostic>) {
    for f in fields {
        let name = format!("{what}.{}", f.name);
        ext_losses(
            &f.extensions,
            &["type", "precision", "item"],
            &[],
            f.id,
            &format!("column {name}"),
            out,
        );
        if !f.children.is_empty() {
            out.push(loss(
                f.id,
                format!("column {name}: nested fields not written to DBML"),
            ));
        }
    }
}

fn losses(project: &Project) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for ns in &project.namespaces {
        let used = project.entities.iter().any(|e| e.namespace == ns.id)
            || project.types.iter().any(|t| t.namespace == ns.id);
        if !used {
            out.push(loss(
                ns.id,
                format!(
                    "namespace {} has no objects and is not written to DBML",
                    ns.name
                ),
            ));
        }
        ext_losses(
            &ns.extensions,
            &[],
            &[],
            ns.id,
            &format!("namespace {}", ns.name),
            &mut out,
        );
    }
    for t in &project.types {
        match &t.kind {
            databee_model::TypeKind::Domain { .. } => out.push(loss(
                t.id,
                format!("domain {} is not representable in DBML", t.name),
            )),
            databee_model::TypeKind::Enum { .. } => {
                ext_losses(
                    &t.extensions,
                    &[],
                    &[],
                    t.id,
                    &format!("enum {}", t.name),
                    &mut out,
                );
            }
        }
    }
    for e in &project.entities {
        if e.kind != EntityKind::Table {
            out.push(loss(
                e.id,
                format!("collection {} is not representable in DBML", e.name),
            ));
            continue;
        }
        let what = format!("table {}", e.name);
        ext_losses(&e.extensions, &[], &[], e.id, &what, &mut out);
        fields_losses(&e.name, &e.fields, &mut out);
        for k in e.primary_key.iter().chain(&e.unique_keys) {
            let name = k.name.as_deref().unwrap_or("key");
            ext_losses(
                &k.extensions,
                &[],
                &[],
                k.id,
                &format!("{what} key {name}"),
                &mut out,
            );
        }
        for fk in &e.foreign_keys {
            ext_losses(
                &fk.extensions,
                &[],
                &[],
                fk.id,
                &format!("{what} foreign key {}", fk.name),
                &mut out,
            );
        }
        for c in &e.checks {
            ext_losses(
                &c.extensions,
                &[],
                &[],
                c.id,
                &format!("{what} check {}", c.name),
                &mut out,
            );
        }
        for i in &e.indexes {
            let what = format!("{what} index {}", i.name);
            if i.parts.is_empty() {
                out.push(loss(
                    i.id,
                    format!("{what}: index without parts not written to DBML"),
                ));
            }
            if i.predicate.is_some() {
                out.push(loss(
                    i.id,
                    format!("{what}: partial index predicate not written to DBML"),
                ));
            }
            ext_losses(
                &i.extensions,
                &["method"],
                &["definition"],
                i.id,
                &what,
                &mut out,
            );
        }
    }
    out
}

/// DBML text for the project; deterministic. Collections and domain types are
/// not representable and appear as comments. Everything DBML cannot carry is
/// reported as a `DB-DBML-004` warning on the affected object.
pub fn to_dbml(project: &Project) -> (String, Vec<Diagnostic>) {
    (render(project), losses(project))
}

fn render(project: &Project) -> String {
    let mut fields = BTreeMap::new();
    for e in &project.entities {
        for f in &e.fields {
            fields.insert(f.id, f.name.as_str());
        }
    }
    let ctx = Ctx {
        namespaces: project
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.as_str()))
            .collect(),
        fields,
        entities: project.entities.iter().map(|e| (e.id, e)).collect(),
        enums: enum_names(project),
    };
    let mut blocks: Vec<String> = Vec::new();

    let mut head = format!(
        "Project {} {{\n  database_type: 'PostgreSQL'",
        ident(&project.name)
    );
    let notes: Map<String, Value> = project
        .namespaces
        .iter()
        .filter_map(|n| {
            n.comment
                .as_ref()
                .map(|c| (n.name.clone(), Value::from(c.clone())))
        })
        .collect();
    if !notes.is_empty() {
        let _ = write!(
            head,
            "\n  schema_notes: {}",
            string(&Value::Object(notes).to_string())
        );
    }
    head.push_str("\n}");
    blocks.push(head);

    let key = |ns: Id, name: &str| {
        (
            ctx.namespaces.get(&ns).copied().unwrap_or("?"),
            name.to_owned(),
        )
    };
    let mut types: Vec<_> = project.types.iter().collect();
    types.sort_by_key(|t| key(t.namespace, &t.name));
    for t in types {
        match &t.kind {
            databee_model::TypeKind::Enum { values } => {
                let mut b = format!("Enum {} {{", ctx.qualified(t.namespace, &t.name));
                for v in values {
                    let _ = write!(b, "\n  {}", ident(v));
                }
                b.push_str("\n}");
                blocks.push(b);
            }
            databee_model::TypeKind::Domain { .. } => blocks.push(format!(
                "// not representable in DBML: domain {}",
                t.name.replace('\n', " ")
            )),
        }
    }

    let mut entities: Vec<_> = project.entities.iter().collect();
    entities.sort_by_key(|e| key(e.namespace, &e.name));
    for e in &entities {
        if e.kind != EntityKind::Table {
            blocks.push(format!(
                "// not representable in DBML: collection {}",
                e.name.replace('\n', " ")
            ));
            continue;
        }
        let mut b = format!("Table {} {{", ctx.table(e));
        for f in &e.fields {
            let _ = write!(b, "\n{}", column_line(&ctx, e, f));
        }
        if let Some(c) = &e.comment {
            let _ = write!(b, "\n\n  Note: {}", string(c));
        }
        let indexes = indexes_block(&ctx, e);
        if !indexes.is_empty() {
            b.push_str("\n\n  indexes {");
            for l in indexes {
                let _ = write!(b, "\n    {l}");
            }
            b.push_str("\n  }");
        }
        let mut checks: Vec<_> = e.checks.iter().collect();
        checks.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        if !checks.is_empty() {
            b.push_str("\n\n  checks {");
            for c in checks {
                let text = c.expr.canonical.as_deref().unwrap_or(&c.expr.source);
                let _ = write!(b, "\n    {}", expr_literal(text));
                if !c.name_generated {
                    let _ = write!(b, " [name: {}]", string(&c.name));
                }
            }
            b.push_str("\n  }");
        }
        b.push_str("\n}");
        blocks.push(b);
    }

    let mut refs = Vec::new();
    for e in entities.iter().filter(|e| e.kind == EntityKind::Table) {
        let mut fks: Vec<_> = e.foreign_keys.iter().filter(|k| !k.is_inferred()).collect();
        fks.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        for fk in fks {
            let Some(target) = ctx.entities.get(&fk.target_entity) else {
                continue;
            };
            let name = if fk.name_generated {
                String::new()
            } else {
                format!(" {}", ident(&fk.name))
            };
            let op = if is_one_to_one(e, fk) { "-" } else { ">" };
            let mut line = format!(
                "Ref{name}: {} {op} {}",
                ctx.endpoint(e, &fk.fields),
                ctx.endpoint(target, &fk.target_fields)
            );
            let mut s = Vec::new();
            if let Some(a) = action(fk.on_delete) {
                s.push(format!("delete: {a}"));
            }
            if let Some(a) = action(fk.on_update) {
                s.push(format!("update: {a}"));
            }
            if !s.is_empty() {
                let _ = write!(line, " [{}]", s.join(", "));
            }
            refs.push(line);
        }
    }
    if !refs.is_empty() {
        blocks.push(refs.join("\n"));
    }

    let mut out = blocks.join("\n\n");
    out.push('\n');
    out
}
