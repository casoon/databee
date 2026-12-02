//! Findings for generating DDL of one dialect from a model of another.
//!
//! The emitters write the logical model plus the extension of their own dialect. What
//! only another dialect's extension describes, and expressions written in another
//! dialect's syntax, are not translated; these functions list them so the loss is visible.

use databee_model::{
    Diagnostic, Dialect, Entity, EntityKind, Extensions, Field, Project, Severity,
};

/// Properties of another dialect's extension that the target dialect does not emit.
pub const FOREIGN_EXTENSION_RULE: &str = "DB-DDL-006";
/// An expression written for another dialect is emitted unchanged.
pub const FOREIGN_EXPRESSION_RULE: &str = "DB-DDL-007";

fn foreign_dialects(ext: &Extensions, target: Dialect) -> Vec<String> {
    ext.0
        .keys()
        .filter(|k| k.as_str() != target.as_str())
        .cloned()
        .collect()
}

/// A literal that reads the same in every dialect: a number, a quoted string, `NULL`, `TRUE`, `FALSE`.
fn is_portable_literal(text: &str) -> bool {
    let t = text.trim();
    if t.eq_ignore_ascii_case("null")
        || t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("false")
    {
        return true;
    }
    if t.parse::<f64>().is_ok() {
        return true;
    }
    t.len() >= 2
        && t.starts_with('\'')
        && t.ends_with('\'')
        && !t[1..t.len() - 1].replace("''", "").contains('\'')
}

fn field_findings(
    e: &Entity,
    f: &Field,
    target: Dialect,
    source: Dialect,
    out: &mut Vec<Diagnostic>,
    ns: &str,
) {
    let foreign = foreign_dialects(&f.extensions, target);
    if !foreign.is_empty() {
        let keys: Vec<String> = foreign
            .iter()
            .flat_map(|d| {
                f.extensions.0[d]
                    .data
                    .as_object()
                    .map(|o| o.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default()
            })
            .collect();
        out.push(
            Diagnostic::new(
                FOREIGN_EXTENSION_RULE,
                Severity::Warning,
                format!(
                    "column {ns}.{}.{}: {} properties are not emitted for {target} ({})",
                    e.name,
                    f.name,
                    foreign.join(", "),
                    keys.join(", ")
                ),
            )
            .with_target(f.id),
        );
    }
    if source != target
        && let Some(d) = &f.default
    {
        let text = d.canonical.as_deref().unwrap_or(&d.source);
        if !is_portable_literal(text) {
            out.push(
                    Diagnostic::new(
                        FOREIGN_EXPRESSION_RULE,
                        Severity::Warning,
                        format!(
                            "default of {ns}.{}.{} is written for {source} and emitted unchanged for {target}: {text}",
                            e.name, f.name
                        ),
                    )
                    .with_target(f.id),
                );
        }
    }
    for c in &f.children {
        field_findings(e, c, target, source, out, ns);
    }
}

/// Findings for emitting `project` as `target` DDL.
pub fn foreign_findings(project: &Project, target: Dialect) -> Vec<Diagnostic> {
    let source = project.dialect;
    let mut out = Vec::new();
    for e in project
        .entities
        .iter()
        .filter(|e| e.kind == EntityKind::Table)
    {
        let ns = project
            .namespaces
            .iter()
            .find(|n| n.id == e.namespace)
            .map_or("", |n| n.name.as_str());
        for f in &e.fields {
            field_findings(e, f, target, source, &mut out, ns);
        }
        let mut object = |what: &str, name: &str, id, ext: &Extensions| {
            let foreign = foreign_dialects(ext, target);
            if !foreign.is_empty() {
                out.push(
                    Diagnostic::new(
                        FOREIGN_EXTENSION_RULE,
                        Severity::Warning,
                        format!(
                            "{what} {ns}.{}.{name}: {} properties are not emitted for {target}",
                            e.name,
                            foreign.join(", ")
                        ),
                    )
                    .with_target(id),
                );
            }
        };
        object("table", "", e.id, &e.extensions);
        for k in e.primary_key.iter().chain(&e.unique_keys) {
            object("key", k.name.as_deref().unwrap_or(""), k.id, &k.extensions);
        }
        for k in &e.foreign_keys {
            object("foreign key", &k.name, k.id, &k.extensions);
        }
        for i in &e.indexes {
            object("index", &i.name, i.id, &i.extensions);
        }
        for c in &e.checks {
            object("check", &c.name, c.id, &c.extensions);
        }
        if source != target {
            for c in &e.checks {
                out.push(
                    Diagnostic::new(
                        FOREIGN_EXPRESSION_RULE,
                        Severity::Warning,
                        format!(
                            "check {ns}.{}.{} is written for {source} and emitted unchanged for {target}",
                            e.name, c.name
                        ),
                    )
                    .with_target(c.id),
                );
            }
            for i in &e.indexes {
                let has_expression = i
                    .parts
                    .iter()
                    .any(|p| matches!(p, databee_model::IndexPart::Expr(_)))
                    || i.predicate.is_some();
                if has_expression {
                    out.push(
                        Diagnostic::new(
                            FOREIGN_EXPRESSION_RULE,
                            Severity::Warning,
                            format!(
                                "index {ns}.{}.{} has an expression or predicate written for {source}, emitted unchanged for {target}",
                                e.name, i.name
                            ),
                        )
                        .with_target(i.id),
                    );
                }
            }
        }
    }
    out
}
