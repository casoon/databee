//! Python: SQLAlchemy 2.0 declarative models in a single `models.py` (`Mapped`,
//! `mapped_column`, `ForeignKeyConstraint`, `relationship`, `Enum`).
//!
//! Needs Python 3.10 or newer (`X | None` annotations). Tables without a primary key are
//! not generated because SQLAlchemy cannot map them.

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{Id, RefAction, Severity};

use crate::ir::{Ir, Shape, pg_bool, pg_str};
use crate::names::{Case, Namer, comment_lines, quoted};
use crate::rust::adjusted;
use crate::typescript::index_problem;
use crate::{
    CHECK_CONSTRAINT, FK_SETTING, Generated, GeneratedFile, INDEX, NAME_ADJUSTED, NOT_GENERATED,
    TYPE_FALLBACK,
};
use databee_model::IndexPart;

const CLASS_RESERVED: &[&str] = &[
    "Base",
    "Mapped",
    "Any",
    "BigInteger",
    "Boolean",
    "CHAR",
    "Computed",
    "Date",
    "DateTime",
    "DeclarativeBase",
    "Enum",
    "ForeignKeyConstraint",
    "Identity",
    "Index",
    "Integer",
    "Interval",
    "LargeBinary",
    "Numeric",
    "PrimaryKeyConstraint",
    "SmallInteger",
    "String",
    "Text",
    "Time",
    "UniqueConstraint",
    "Uuid",
    "None",
    "True",
    "False",
];

/// Attribute names: keywords, names the declarative API owns, and names the class body
/// uses itself (a column called `text` would hide `text()` for the lines after it).
const ATTR_RESERVED: &[&str] = &[
    "and",
    "as",
    "assert",
    "async",
    "await",
    "break",
    "class",
    "continue",
    "def",
    "del",
    "elif",
    "else",
    "except",
    "finally",
    "for",
    "from",
    "global",
    "if",
    "import",
    "in",
    "is",
    "lambda",
    "nonlocal",
    "not",
    "or",
    "pass",
    "raise",
    "return",
    "try",
    "while",
    "with",
    "yield",
    "metadata",
    "registry",
    "datetime",
    "decimal",
    "enum",
    "uuid",
    "postgresql",
    "text",
    "relationship",
    "mapped_column",
    "list",
    "dict",
    "str",
    "int",
    "float",
    "bool",
    "bytes",
];

const MEMBER_RESERVED: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield", "name",
    "value", "mro",
];

#[derive(Default)]
struct Used {
    sa: BTreeSet<&'static str>,
    modules: BTreeSet<&'static str>,
    any: bool,
    postgresql: bool,
    relationship: bool,
    enum_values: bool,
}

pub(crate) fn generate(ir: &Ir<'_>) -> Generated {
    let mut diags = ir.diags.clone();
    let mut used = Used::default();

    // Tables SQLAlchemy cannot map.
    let mut skipped: BTreeSet<usize> = BTreeSet::new();
    for (i, ent) in ir.entities.iter().enumerate() {
        if ent
            .e
            .primary_key
            .as_ref()
            .is_none_or(|k| k.fields.is_empty())
        {
            skipped.insert(i);
            diags.push(ent.diag(
                NOT_GENERATED,
                ent.e.id,
                "$".into(),
                format!(
                    "table {} has no primary key and is not generated: SQLAlchemy cannot map it",
                    ent.e.name
                ),
            ));
        }
    }
    let mut rels = ir.relations(&mut diags);
    rels.retain(|r| {
        let keep = !skipped.contains(&r.child) && !skipped.contains(&r.parent);
        if !keep {
            let ent = &ir.entities[r.child];
            diags.push(ent.diag(
                FK_SETTING,
                r.fk.id,
                format!("$.foreign_keys[{}]", r.fk_index),
                format!(
                    "foreign key {} is not generated: a table of the relationship is not generated",
                    r.fk.name
                ),
            ));
        }
        keep
    });

    let mut classes = Namer::new(Case::Pascal, CLASS_RESERVED);
    let mut enum_classes = Vec::new();
    for en in &ir.enums {
        let c = classes.claim(&en.def.name);
        if c.adjusted.is_some() {
            diags.push(en.diag(
                NAME_ADJUSTED,
                Severity::Info,
                format!("enum {} is generated as `{}`", en.def.name, c.name),
            ));
        }
        enum_classes.push(c.name);
    }
    let mut entity_classes = Vec::new();
    for (i, ent) in ir.entities.iter().enumerate() {
        if skipped.contains(&i) {
            entity_classes.push(String::new());
            continue;
        }
        let c = classes.claim(&ent.e.name);
        if let Some(why) = c.adjusted {
            diags.push(adjusted(
                ent,
                ent.e.id,
                "$".into(),
                &ent.e.name,
                &c.name,
                why,
            ));
        }
        entity_classes.push(c.name);
    }

    // Attribute names: columns first, then both sides of every relationship.
    let mut attrs: BTreeMap<Id, String> = BTreeMap::new();
    let mut attr_namers: Vec<Namer> = Vec::new();
    for (i, ent) in ir.entities.iter().enumerate() {
        let mut namer = Namer::new(Case::Snake, ATTR_RESERVED);
        if !skipped.contains(&i) {
            for (fi, f) in ent.e.fields.iter().enumerate() {
                let c = namer.claim(&f.name);
                if let Some(why) = c.adjusted {
                    diags.push(adjusted(
                        ent,
                        f.id,
                        format!("$.fields[{fi}]"),
                        &f.name,
                        &c.name,
                        why,
                    ));
                }
                attrs.insert(f.id, c.name);
            }
        }
        attr_namers.push(namer);
    }
    let mut forward_names = Vec::new();
    let mut inverse_names = Vec::new();
    for r in &rels {
        forward_names.push(attr_namers[r.child].claim(&r.forward).name);
        inverse_names.push(attr_namers[r.parent].claim(&r.inverse).name);
    }

    let enum_info = |id: Id| -> (String, String, Option<String>) {
        let i = ir.enum_index(id).expect("generated enum");
        let en = &ir.enums[i];
        (
            enum_classes[i].clone(),
            en.def.name.clone(),
            (en.ns != "public").then(|| en.ns.to_owned()),
        )
    };

    let mut body = String::new();
    for (i, en) in ir.enums.iter().enumerate() {
        used.modules.insert("enum");
        let mut members = Namer::new(Case::Snake, MEMBER_RESERVED);
        body.push_str(&format!("class {}(enum.Enum):\n", enum_classes[i]));
        for v in en.values {
            let c = members.claim(v);
            if c.adjusted.is_some() {
                diags.push(en.diag(
                    NAME_ADJUSTED,
                    Severity::Info,
                    format!(
                        "enum value `{v}` of {} is generated as `{}`",
                        en.def.name, c.name
                    ),
                ));
            }
            body.push_str(&format!("    {} = {}\n", c.name, quoted(v)));
        }
        body.push_str("\n\n");
    }

    for (i, ent) in ir.entities.iter().enumerate() {
        if skipped.contains(&i) {
            continue;
        }
        let e = ent.e;
        let pk = e.primary_key.as_ref().expect("checked above");
        let custom_pk = pk
            .name
            .as_ref()
            .is_some_and(|n| !pk.name_generated && *n != format!("{}_pkey", e.name));
        if pg_bool(&pk.extensions, "deferrable") {
            diags.push(ent.diag(
                FK_SETTING,
                pk.id,
                "$.primary_key".into(),
                format!("primary key of {}: DEFERRABLE is not generated", e.name),
            ));
        }
        if let Some(c) = &e.comment {
            body.push_str(&comment_lines("#", "", c));
        }
        body.push_str(&format!("class {}(Base):\n", entity_classes[i]));
        body.push_str(&format!("    __tablename__ = {}\n", quoted(&e.name)));

        let mut args: Vec<String> = Vec::new();
        if custom_pk {
            used.sa.insert("PrimaryKeyConstraint");
            let cols: Vec<String> = pk
                .fields
                .iter()
                .filter_map(|id| ent.field(*id))
                .map(|f| quoted(&f.name))
                .collect();
            args.push(format!(
                "PrimaryKeyConstraint({}, name={})",
                cols.join(", "),
                quoted(pk.name.as_deref().unwrap_or_default())
            ));
        }
        for r in rels.iter().filter(|r| r.child == i) {
            used.sa.insert("ForeignKeyConstraint");
            let cols: Vec<String> = r.cols.iter().map(|f| quoted(&f.name)).collect();
            let parent = &ir.entities[r.parent];
            let targets: Vec<String> = r
                .target_cols
                .iter()
                .map(|f| {
                    let table = if parent.ns == "public" {
                        parent.e.name.clone()
                    } else {
                        format!("{}.{}", parent.ns, parent.e.name)
                    };
                    quoted(&format!("{table}.{}", f.name))
                })
                .collect();
            let mut s = format!(
                "ForeignKeyConstraint([{}], [{}], name={}",
                cols.join(", "),
                targets.join(", "),
                quoted(&r.fk.name)
            );
            if let Some(a) = action(r.fk.on_delete) {
                s.push_str(&format!(", ondelete={}", quoted(a)));
            }
            if let Some(a) = action(r.fk.on_update) {
                s.push_str(&format!(", onupdate={}", quoted(a)));
            }
            if pg_bool(&r.fk.extensions, "deferrable") {
                let initially = if pg_bool(&r.fk.extensions, "initially_deferred") {
                    "DEFERRED"
                } else {
                    "IMMEDIATE"
                };
                s.push_str(&format!(", deferrable=True, initially=\"{initially}\""));
            }
            s.push(')');
            args.push(s);
        }
        for (ki, k) in e.unique_keys.iter().enumerate() {
            if pg_bool(&k.extensions, "deferrable") {
                diags.push(ent.diag(
                    FK_SETTING,
                    k.id,
                    format!("$.unique_keys[{ki}]"),
                    format!("unique key of {}: DEFERRABLE is not generated", e.name),
                ));
            }
            used.sa.insert("UniqueConstraint");
            let cols: Vec<String> = k
                .fields
                .iter()
                .filter_map(|id| ent.field(*id))
                .map(|f| quoted(&f.name))
                .collect();
            let name = k
                .name
                .as_ref()
                .map(|n| format!(", name={}", quoted(n)))
                .unwrap_or_default();
            args.push(format!("UniqueConstraint({}{name})", cols.join(", ")));
        }
        for (ii, ix) in e.indexes.iter().enumerate() {
            if let Some(reason) = index_problem(ix) {
                diags.push(ent.diag(
                    INDEX,
                    ix.id,
                    format!("$.indexes[{ii}]"),
                    format!("index {} of {} is not generated: {reason}", ix.name, e.name),
                ));
                continue;
            }
            used.sa.insert("Index");
            let cols: Vec<String> = ix
                .parts
                .iter()
                .filter_map(|p| match p {
                    IndexPart::Field(id) => ent.field(*id),
                    IndexPart::Expr(_) => None,
                })
                .map(|f| quoted(&f.name))
                .collect();
            let unique = if ix.unique { ", unique=True" } else { "" };
            args.push(format!(
                "Index({}, {}{unique})",
                quoted(&ix.name),
                cols.join(", ")
            ));
        }
        for (ci, c) in e.checks.iter().enumerate() {
            diags.push(ent.diag(
                CHECK_CONSTRAINT,
                c.id,
                format!("$.checks[{ci}]"),
                format!("check {} of {} is not generated", c.name, e.name),
            ));
        }
        let mut options: Vec<String> = Vec::new();
        if ent.ns != "public" {
            options.push(format!("\"schema\": {}", quoted(ent.ns)));
        }
        if let Some(c) = &e.comment {
            options.push(format!("\"comment\": {}", quoted(c)));
        }
        match (args.is_empty(), options.is_empty()) {
            (true, true) => {}
            (true, false) => body.push_str(&format!(
                "    __table_args__ = {{{}}}\n",
                options.join(", ")
            )),
            (false, _) => {
                body.push_str("    __table_args__ = (\n");
                for a in &args {
                    body.push_str(&format!("        {a},\n"));
                }
                if !options.is_empty() {
                    body.push_str(&format!("        {{{}}},\n", options.join(", ")));
                }
                body.push_str("    )\n");
            }
        }
        body.push('\n');

        for (fi, f) in e.fields.iter().enumerate() {
            if let Some(c) = &f.comment {
                body.push_str(&comment_lines("#", "    ", c));
            }
            let shape = ir.shape(f);
            if let Some(pgt) = shape.fallback_pg() {
                diags.push(ent.diag(
                    TYPE_FALLBACK,
                    f.id,
                    format!("$.fields[{fi}]"),
                    format!(
                        "column {}.{}: type `{pgt}` has no SQLAlchemy mapping; generated as `Text`",
                        e.name, f.name
                    ),
                ));
            }
            let (annotation, sa) = py_type(&shape, &enum_info, &mut used);
            let annotation = if f.nullable {
                format!("{annotation} | None")
            } else {
                annotation
            };
            let attr = &attrs[&f.id];
            let mut parts: Vec<String> = Vec::new();
            if *attr != f.name {
                parts.push(quoted(&f.name));
            }
            parts.push(sa);
            if let Some(kind @ ("always" | "by_default")) = pg_str(&f.extensions, "identity") {
                used.sa.insert("Identity");
                parts.push(format!(
                    "Identity(always={})",
                    if kind == "always" { "True" } else { "False" }
                ));
            }
            if let Some(g) = pg_str(&f.extensions, "generated") {
                used.sa.insert("Computed");
                parts.push(format!("Computed({}, persisted=True)", quoted(g)));
            }
            if !custom_pk && pk.fields.contains(&f.id) {
                parts.push("primary_key=True".into());
            }
            if let Some(d) = &f.default {
                used.sa.insert("text");
                parts.push(format!("server_default=text({})", quoted(d.source.trim())));
            }
            if let Some(c) = &f.comment {
                parts.push(format!("comment={}", quoted(c)));
            }
            body.push_str(&format!(
                "    {attr}: Mapped[{annotation}] = mapped_column({})\n",
                parts.join(", ")
            ));
        }

        let attr_list = |fields: &[&databee_model::Field], class: &str| -> String {
            let names: Vec<String> = fields
                .iter()
                .map(|f| format!("{class}.{}", attrs[&f.id]))
                .collect();
            format!("[{}]", names.join(", "))
        };
        for (ri, r) in rels.iter().enumerate() {
            used.relationship = true;
            let parent_class = &entity_classes[r.parent];
            let child_class = &entity_classes[r.child];
            if r.child == i {
                let nullable = r.cols.iter().any(|f| f.nullable);
                let annotation = if nullable {
                    format!("{parent_class} | None")
                } else {
                    parent_class.clone()
                };
                let mut line = format!(
                    "    {}: Mapped[{annotation}] = relationship(back_populates={}, foreign_keys={}",
                    forward_names[ri],
                    quoted(&inverse_names[ri]),
                    quoted(&attr_list(&r.cols, child_class)),
                );
                if r.is_self() {
                    line.push_str(&format!(
                        ", remote_side={}",
                        quoted(&attr_list(&r.target_cols, parent_class))
                    ));
                }
                line.push_str(")\n");
                body.push_str(&line);
            }
            if r.parent == i {
                body.push_str(&format!(
                    "    {}: Mapped[list[{child_class}]] = relationship(back_populates={}, foreign_keys={})\n",
                    inverse_names[ri],
                    quoted(&forward_names[ri]),
                    quoted(&attr_list(&r.cols, child_class)),
                ));
            }
        }
        body.push_str("\n\n");
    }

    let mut out = comment_lines(
        "#",
        "",
        &format!(
            "Generated by databee from project `{}`. Do not edit; generate again instead.",
            ir.project.name
        ),
    );
    out.push_str("# Needs: SQLAlchemy 2.0 and Python 3.10 or newer.\n\n");
    out.push_str("from __future__ import annotations\n\n");
    for m in &used.modules {
        out.push_str(&format!("import {m}\n"));
    }
    // `datetime`, `decimal`, `enum`, `uuid` are imported; the typing import follows.
    if !used.modules.is_empty() {
        out.push('\n');
    }
    if used.any {
        out.push_str("from typing import Any\n\n");
    }
    if !used.sa.is_empty() {
        let names: Vec<&str> = used.sa.iter().copied().collect();
        out.push_str(&format!("from sqlalchemy import {}\n", names.join(", ")));
    }
    if used.postgresql {
        out.push_str("from sqlalchemy.dialects import postgresql\n");
    }
    let mut orm = vec!["DeclarativeBase", "Mapped", "mapped_column"];
    if used.relationship {
        orm.push("relationship");
    }
    out.push_str(&format!(
        "from sqlalchemy.orm import {}\n\n\n",
        orm.join(", ")
    ));
    if used.enum_values {
        out.push_str(
            "def _enum_values(enum_class: type[enum.Enum]) -> list[str]:\n    return [str(member.value) for member in enum_class]\n\n\n",
        );
    }
    out.push_str("class Base(DeclarativeBase):\n    pass\n\n\n");
    out.push_str(body.trim_end());
    out.push('\n');
    Generated {
        files: vec![GeneratedFile {
            path: "models.py".into(),
            content: out,
        }],
        diagnostics: diags,
    }
}

fn action(a: RefAction) -> Option<&'static str> {
    match a {
        RefAction::NoAction => None,
        RefAction::Restrict => Some("RESTRICT"),
        RefAction::Cascade => Some("CASCADE"),
        RefAction::SetNull => Some("SET NULL"),
        RefAction::SetDefault => Some("SET DEFAULT"),
    }
}

/// Python annotation and SQLAlchemy column type.
fn py_type(
    shape: &Shape,
    enum_info: &dyn Fn(Id) -> (String, String, Option<String>),
    used: &mut Used,
) -> (String, String) {
    let mut sa = |name: &'static str, text: String| {
        used.sa.insert(name);
        text
    };
    match shape {
        Shape::Bool => ("bool".into(), sa("Boolean", "Boolean".into())),
        Shape::Int(16) => ("int".into(), sa("SmallInteger", "SmallInteger".into())),
        Shape::Int(32) => ("int".into(), sa("Integer", "Integer".into())),
        Shape::Int(_) => ("int".into(), sa("BigInteger", "BigInteger".into())),
        Shape::Decimal(d) => {
            used.modules.insert("decimal");
            let text = match d {
                Some((p, s)) => format!("Numeric({p}, {s})"),
                None => "Numeric".into(),
            };
            ("decimal.Decimal".into(), sa("Numeric", text))
        }
        Shape::Float(b) => {
            used.postgresql = true;
            let t = if *b <= 32 { "REAL" } else { "DOUBLE_PRECISION" };
            ("float".into(), format!("postgresql.{t}"))
        }
        Shape::Text { len: None, .. } => ("str".into(), sa("Text", "Text".into())),
        Shape::Text {
            len: Some(n),
            fixed: false,
        } => ("str".into(), sa("String", format!("String({n})"))),
        Shape::Text {
            len: Some(n),
            fixed: true,
        } => ("str".into(), sa("CHAR", format!("CHAR({n})"))),
        Shape::Bytes => ("bytes".into(), sa("LargeBinary", "LargeBinary".into())),
        Shape::Uuid => {
            used.modules.insert("uuid");
            ("uuid.UUID".into(), sa("Uuid", "Uuid".into()))
        }
        Shape::Date => {
            used.modules.insert("datetime");
            ("datetime.date".into(), sa("Date", "Date".into()))
        }
        Shape::Time { tz, .. } => {
            used.modules.insert("datetime");
            let text = if *tz { "Time(timezone=True)" } else { "Time" };
            ("datetime.time".into(), sa("Time", text.into()))
        }
        Shape::Timestamp { tz, .. } => {
            used.modules.insert("datetime");
            let text = if *tz {
                "DateTime(timezone=True)"
            } else {
                "DateTime"
            };
            ("datetime.datetime".into(), sa("DateTime", text.into()))
        }
        Shape::Interval => {
            used.modules.insert("datetime");
            (
                "datetime.timedelta".into(),
                sa("Interval", "Interval".into()),
            )
        }
        Shape::Json { binary } => {
            used.any = true;
            used.postgresql = true;
            let t = if *binary { "JSONB" } else { "JSON" };
            ("Any".into(), format!("postgresql.{t}"))
        }
        Shape::Object => {
            used.any = true;
            used.postgresql = true;
            ("Any".into(), "postgresql.JSONB".into())
        }
        Shape::Enum(id) => {
            used.modules.insert("enum");
            used.enum_values = true;
            let (class, name, schema) = enum_info(*id);
            let schema = schema
                .map(|s| format!(", schema={}", quoted(&s)))
                .unwrap_or_default();
            let text = format!(
                "Enum({class}, name={}{schema}, values_callable=_enum_values)",
                quoted(&name)
            );
            (class, sa("Enum", text))
        }
        Shape::Array(item) => {
            used.postgresql = true;
            let (annotation, inner) = py_type(item, enum_info, used);
            (
                format!("list[{annotation}]"),
                format!("postgresql.ARRAY({inner})"),
            )
        }
        Shape::Fallback { .. } => ("str".into(), sa("Text", "Text".into())),
    }
}
