//! TypeScript: a Drizzle ORM schema in a single `schema.ts` (tables, enums, keys,
//! indexes, `relations()`).
//!
//! Single-column foreign keys are written as `.references()`, composite ones as
//! `foreignKey()`. Drizzle derives constraint names itself, so the model's foreign key
//! names are not carried. `bigint` columns use `mode: "number"`.

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{Id, RefAction, Severity};

use crate::ir::{EntIr, Ir, Rel, Shape, pg, pg_bool, pg_str};
use crate::names::{Case, Namer, comment_lines, quoted};
use crate::rust::adjusted;
use crate::{
    CHECK_CONSTRAINT, FK_SETTING, Generated, GeneratedFile, INDEX, NAME_ADJUSTED, TYPE_FALLBACK,
};
use databee_model::{Index, IndexPart, Key};

const RESERVED: &[&str] = &[
    // JavaScript reserved words
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "undefined",
    "arguments",
    "eval",
    "any",
    "type",
    "string",
    "number",
    "boolean",
    "symbol",
    "object",
    // names the file imports or defines
    "pgTable",
    "pgEnum",
    "pgSchema",
    "relations",
    "sql",
    "customType",
    "bytea",
    "AnyPgColumn",
    "bigint",
    "char",
    "date",
    "doublePrecision",
    "foreignKey",
    "index",
    "integer",
    "interval",
    "json",
    "jsonb",
    "numeric",
    "primaryKey",
    "real",
    "smallint",
    "text",
    "time",
    "timestamp",
    "unique",
    "uniqueIndex",
    "uuid",
    "varchar",
    "one",
    "many",
];

const KEY_RESERVED: &[&str] = &["constructor", "__proto__", "prototype"];

#[derive(Default)]
struct Used {
    pg_core: BTreeSet<&'static str>,
    sql: bool,
    relations: bool,
    any_column: bool,
}

pub(crate) fn generate(ir: &Ir<'_>) -> Generated {
    let mut diags = ir.diags.clone();
    let rels = ir.relations(&mut diags);
    let mut used = Used::default();

    // Names of the file's top-level objects.
    let mut top = Namer::new(Case::Camel, RESERVED);
    let mut schema_names: BTreeMap<&str, String> = BTreeMap::new();
    for ns in ir.namespaces().into_iter().filter(|ns| *ns != "public") {
        schema_names.insert(ns, top.claim(&format!("{ns} schema")).name);
    }
    let mut enum_names = Vec::new();
    for en in &ir.enums {
        let c = top.claim(&format!("{} enum", en.def.name));
        if c.adjusted.is_some() {
            diags.push(en.diag(
                NAME_ADJUSTED,
                Severity::Info,
                format!("enum {} is generated as `{}`", en.def.name, c.name),
            ));
        }
        enum_names.push(c.name);
    }
    let mut table_names = Vec::new();
    for ent in &ir.entities {
        let c = top.claim(&ent.e.name);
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
        table_names.push(c.name);
    }

    // Column keys, per table.
    let mut keys: BTreeMap<Id, String> = BTreeMap::new();
    let mut key_namers: Vec<Namer> = Vec::new();
    for ent in &ir.entities {
        let mut namer = Namer::new(Case::Camel, KEY_RESERVED);
        for (i, f) in ent.e.fields.iter().enumerate() {
            let c = namer.claim(&f.name);
            if let Some(why) = c.adjusted {
                diags.push(adjusted(
                    ent,
                    f.id,
                    format!("$.fields[{i}]"),
                    &f.name,
                    &c.name,
                    why,
                ));
            }
            keys.insert(f.id, c.name);
        }
        key_namers.push(namer);
    }

    let mut body = String::new();

    for (ns, name) in &schema_names {
        body.push_str(&format!(
            "export const {name} = pgSchema({});\n\n",
            quoted(ns)
        ));
        used.pg_core.insert("pgSchema");
    }

    let enum_const =
        |id: Id| -> String { enum_names[ir.enum_index(id).expect("generated enum")].clone() };
    for (i, en) in ir.enums.iter().enumerate() {
        let values: Vec<String> = en.values.iter().map(|v| quoted(v)).collect();
        let call = if en.ns == "public" {
            used.pg_core.insert("pgEnum");
            format!("pgEnum({}, [{}])", quoted(&en.def.name), values.join(", "))
        } else {
            format!(
                "{}.enum({}, [{}])",
                schema_names[en.ns],
                quoted(&en.def.name),
                values.join(", ")
            )
        };
        body.push_str(&format!("export const {} = {call};\n\n", enum_names[i]));
    }

    let mut bytea = false;
    for (i, ent) in ir.entities.iter().enumerate() {
        let e = ent.e;
        if let Some(c) = &e.comment {
            body.push_str(&comment_lines("//", "", c));
        }
        let single_pk = single_pk(ent);
        // A column takes one inline `.references()`; further keys on it use `foreignKey()`.
        let mut inline: BTreeSet<Id> = BTreeSet::new();
        let mut seen: BTreeSet<Id> = BTreeSet::new();
        for r in rels.iter().filter(|r| r.child == i && r.cols.len() == 1) {
            if seen.insert(r.cols[0].id) {
                inline.insert(r.fk.id);
            }
        }
        let mut cols = String::new();
        for (fi, f) in e.fields.iter().enumerate() {
            let path = format!("$.fields[{fi}]");
            if let Some(c) = &f.comment {
                cols.push_str(&comment_lines("//", "  ", c));
            }
            let shape = ir.shape(f);
            if let Some(pgt) = shape.fallback_pg() {
                diags.push(ent.diag(
                    TYPE_FALLBACK,
                    f.id,
                    path.clone(),
                    format!(
                        "column {}.{}: type `{pgt}` has no Drizzle mapping; generated as `text`",
                        e.name, f.name
                    ),
                ));
            }
            let mut line = builder(&shape, &quoted(&f.name), &enum_const, &mut used, &mut bytea);
            let is_pk = single_pk == Some(f.id);
            if !f.nullable && !is_pk {
                line.push_str(".notNull()");
            }
            if let Some(d) = &f.default {
                let text = d.source.trim();
                let lower = text.to_lowercase();
                if matches!(shape, Shape::Timestamp { .. })
                    && matches!(lower.as_str(), "now()" | "current_timestamp")
                {
                    line.push_str(".defaultNow()");
                } else {
                    used.sql = true;
                    line.push_str(&format!(".default(sql`{}`)", template(text)));
                }
            }
            match pg_str(&f.extensions, "identity") {
                Some("always") => line.push_str(".generatedAlwaysAsIdentity()"),
                Some("by_default") => line.push_str(".generatedByDefaultAsIdentity()"),
                _ => {}
            }
            if let Some(g) = pg_str(&f.extensions, "generated") {
                used.sql = true;
                line.push_str(&format!(".generatedAlwaysAs(sql`{}`)", template(g)));
            }
            if is_pk {
                line.push_str(".primaryKey()");
            }
            for r in rels
                .iter()
                .filter(|r| inline.contains(&r.fk.id) && r.cols[0].id == f.id)
            {
                used.any_column = true;
                line.push_str(&format!(
                    ".references((): AnyPgColumn => {}.{}{})",
                    table_names[r.parent],
                    keys[&r.target_cols[0].id],
                    fk_actions(r, ", { ", " }"),
                ));
            }
            cols.push_str(&format!("  {}: {line},\n", keys[&f.id]));
        }

        let mut extra: Vec<String> = Vec::new();
        if let Some(pk) = &e.primary_key {
            if pg_bool(&pk.extensions, "deferrable") {
                diags.push(ent.diag(
                    FK_SETTING,
                    pk.id,
                    "$.primary_key".into(),
                    format!("primary key of {}: DEFERRABLE is not generated", e.name),
                ));
            }
            if single_pk.is_none() {
                used.pg_core.insert("primaryKey");
                let name = pk
                    .name
                    .as_ref()
                    .map(|n| format!(", name: {}", quoted(n)))
                    .unwrap_or_default();
                extra.push(format!(
                    "primaryKey({{ columns: [{}]{name} }})",
                    column_refs(&pk.fields, &keys, "t")
                ));
            }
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
            used.pg_core.insert("unique");
            let name = k.name.as_ref().map(|n| quoted(n)).unwrap_or_default();
            extra.push(format!(
                "unique({name}).on({})",
                column_refs(&k.fields, &keys, "t")
            ));
        }
        for (ii, ix) in e.indexes.iter().enumerate() {
            let path = format!("$.indexes[{ii}]");
            if let Some(reason) = index_problem(ix) {
                diags.push(ent.diag(
                    INDEX,
                    ix.id,
                    path,
                    format!("index {} of {} is not generated: {reason}", ix.name, e.name),
                ));
                continue;
            }
            let fields: Vec<Id> = ix
                .parts
                .iter()
                .filter_map(|p| match p {
                    IndexPart::Field(id) => Some(*id),
                    IndexPart::Expr(_) => None,
                })
                .collect();
            let func = if ix.unique { "uniqueIndex" } else { "index" };
            used.pg_core.insert(func);
            extra.push(format!(
                "{func}({}).on({})",
                quoted(&ix.name),
                column_refs(&fields, &keys, "t")
            ));
        }
        for r in rels
            .iter()
            .filter(|r| r.child == i && !inline.contains(&r.fk.id))
        {
            used.pg_core.insert("foreignKey");
            let ids: Vec<Id> = r.cols.iter().map(|f| f.id).collect();
            let tids: Vec<Id> = r.target_cols.iter().map(|f| f.id).collect();
            let mut s = format!(
                "foreignKey({{ columns: [{}], foreignColumns: [{}], name: {} }})",
                column_refs(&ids, &keys, "t"),
                column_refs(&tids, &keys, &table_names[r.parent]),
                quoted(&r.fk.name)
            );
            if let Some(a) = action(r.fk.on_delete) {
                s.push_str(&format!(".onDelete({})", quoted(a)));
            }
            if let Some(a) = action(r.fk.on_update) {
                s.push_str(&format!(".onUpdate({})", quoted(a)));
            }
            extra.push(s);
        }
        for r in rels.iter().filter(|r| r.child == i) {
            if pg_bool(&r.fk.extensions, "deferrable") {
                diags.push(ent.diag(
                    FK_SETTING,
                    r.fk.id,
                    format!("$.foreign_keys[{}]", r.fk_index),
                    format!("foreign key {}: DEFERRABLE is not generated", r.fk.name),
                ));
            }
        }
        for (ci, c) in e.checks.iter().enumerate() {
            diags.push(ent.diag(
                CHECK_CONSTRAINT,
                c.id,
                format!("$.checks[{ci}]"),
                format!("check {} of {} is not generated", c.name, e.name),
            ));
        }

        let table_fn = if ent.ns == "public" {
            used.pg_core.insert("pgTable");
            "pgTable".to_owned()
        } else {
            format!("{}.table", schema_names[ent.ns])
        };
        body.push_str(&format!(
            "export const {} = {table_fn}(\n  {},\n  {{\n",
            table_names[i],
            quoted(&e.name)
        ));
        for l in cols.lines() {
            body.push_str(&format!("  {l}\n"));
        }
        if extra.is_empty() {
            body.push_str("  },\n);\n\n");
        } else {
            body.push_str("  },\n  (t) => [\n");
            for x in &extra {
                body.push_str(&format!("    {x},\n"));
            }
            body.push_str("  ],\n);\n\n");
        }
    }

    // relations()
    for (i, ent) in ir.entities.iter().enumerate() {
        let forward: Vec<&Rel<'_>> = rels.iter().filter(|r| r.child == i).collect();
        let inverse: Vec<&Rel<'_>> = rels.iter().filter(|r| r.parent == i).collect();
        if forward.is_empty() && inverse.is_empty() {
            continue;
        }
        used.relations = true;
        let relations_name = top.claim(&format!("{} relations", ent.e.name)).name;
        let names = &mut key_namers[i];
        let mut entries = String::new();
        let mut one = false;
        let mut many = false;
        for r in &forward {
            one = true;
            let name = names.claim(&r.forward).name;
            let ids: Vec<Id> = r.cols.iter().map(|f| f.id).collect();
            let tids: Vec<Id> = r.target_cols.iter().map(|f| f.id).collect();
            let rel_name = if r.multi || r.is_self() {
                format!("    relationName: {},\n", quoted(&r.fk.name))
            } else {
                String::new()
            };
            entries.push_str(&format!(
                "  {name}: one({}, {{\n    fields: [{}],\n    references: [{}],\n{rel_name}  }}),\n",
                table_names[r.parent],
                column_refs(&ids, &keys, &table_names[i]),
                column_refs(&tids, &keys, &table_names[r.parent]),
            ));
        }
        for r in &inverse {
            many = true;
            let name = names.claim(&r.inverse).name;
            let opts = if r.multi || r.is_self() {
                format!(", {{ relationName: {} }}", quoted(&r.fk.name))
            } else {
                String::new()
            };
            entries.push_str(&format!(
                "  {name}: many({}{opts}),\n",
                table_names[r.child]
            ));
        }
        let args = match (one, many) {
            (true, true) => "{ one, many }",
            (true, false) => "{ one }",
            _ => "{ many }",
        };
        body.push_str(&format!(
            "export const {relations_name} = relations({}, ({args}) => ({{\n",
            table_names[i]
        ));
        body.push_str(&entries);
        body.push_str("}));\n\n");
    }
    let mut out = comment_lines(
        "//",
        "",
        &format!(
            "Generated by databee from project `{}`. Do not edit; generate again instead.",
            ir.project.name
        ),
    );
    out.push_str("// Needs: drizzle-orm (PostgreSQL).\n\n");
    if used.sql || used.relations {
        let mut names = Vec::new();
        if used.relations {
            names.push("relations");
        }
        if used.sql {
            names.push("sql");
        }
        out.push_str(&format!(
            "import {{ {} }} from \"drizzle-orm\";\n",
            names.join(", ")
        ));
    }
    let mut pg_names: Vec<String> = used.pg_core.iter().map(|n| (*n).to_owned()).collect();
    if used.any_column {
        pg_names.push("type AnyPgColumn".into());
    }
    pg_names.sort_by_key(|n| n.trim_start_matches("type ").to_owned());
    if !pg_names.is_empty() {
        out.push_str(&format!(
            "import {{ {} }} from \"drizzle-orm/pg-core\";\n",
            pg_names.join(", ")
        ));
    }
    out.push('\n');
    if bytea {
        out.push_str(
            "const bytea = customType<{ data: Uint8Array }>({\n  dataType() {\n    return \"bytea\";\n  },\n});\n\n",
        );
    }
    out.push_str(body.trim_end());
    out.push('\n');
    Generated {
        files: vec![GeneratedFile {
            path: "schema.ts".into(),
            content: out,
        }],
        diagnostics: diags,
    }
}

/// The column that is the whole primary key, if the key has no name of its own.
fn single_pk(ent: &EntIr<'_>) -> Option<Id> {
    let pk = ent.e.primary_key.as_ref()?;
    let [only] = pk.fields.as_slice() else {
        return None;
    };
    named_by_default(pk, &ent.e.name).then_some(*only)
}

fn named_by_default(pk: &Key, table: &str) -> bool {
    match &pk.name {
        None => true,
        Some(n) => pk.name_generated || *n == format!("{table}_pkey"),
    }
}

fn column_refs(ids: &[Id], keys: &BTreeMap<Id, String>, table: &str) -> String {
    ids.iter()
        .map(|i| format!("{table}.{}", keys[i]))
        .collect::<Vec<_>>()
        .join(", ")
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

fn fk_actions(r: &Rel<'_>, open: &str, close: &str) -> String {
    let mut parts = Vec::new();
    if let Some(a) = action(r.fk.on_delete) {
        parts.push(format!("onDelete: {}", quoted(a)));
    }
    if let Some(a) = action(r.fk.on_update) {
        parts.push(format!("onUpdate: {}", quoted(a)));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("{open}{}{close}", parts.join(", "))
    }
}

/// Why an index cannot be written as a Drizzle index, if it cannot.
pub(crate) fn index_problem(ix: &Index) -> Option<&'static str> {
    if ix.parts.is_empty() {
        return Some("it has no parts");
    }
    if ix.parts.iter().any(|p| matches!(p, IndexPart::Expr(_))) {
        return Some("it has an expression part");
    }
    if ix.predicate.is_some() {
        return Some("it is a partial index");
    }
    if pg_str(&ix.extensions, "method").is_some_and(|m| m != "btree") {
        return Some("it uses an index method other than btree");
    }
    let include = pg(&ix.extensions)
        .and_then(|d| d.get("include"))
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    if include {
        return Some("it has INCLUDE columns");
    }
    None
}

/// Text inside a JavaScript template literal.
fn template(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('`', "\\`")
        .replace("${", "\\${")
}

fn builder(
    shape: &Shape,
    name: &str,
    enum_const: &dyn Fn(Id) -> String,
    used: &mut Used,
    bytea: &mut bool,
) -> String {
    let mut call = |func: &'static str, opts: String| {
        used.pg_core.insert(func);
        if opts.is_empty() {
            format!("{func}({name})")
        } else {
            format!("{func}({name}, {{ {opts} }})")
        }
    };
    match shape {
        Shape::Bool => call("boolean", String::new()),
        Shape::Int(16) => call("smallint", String::new()),
        Shape::Int(32) => call("integer", String::new()),
        Shape::Int(_) => call("bigint", "mode: \"number\"".into()),
        Shape::Decimal(Some((p, s))) => call("numeric", format!("precision: {p}, scale: {s}")),
        Shape::Decimal(None) => call("numeric", String::new()),
        Shape::Float(b) if *b <= 32 => call("real", String::new()),
        Shape::Float(_) => call("doublePrecision", String::new()),
        Shape::Text { len: None, .. } => call("text", String::new()),
        Shape::Text {
            len: Some(n),
            fixed: false,
        } => call("varchar", format!("length: {n}")),
        Shape::Text {
            len: Some(n),
            fixed: true,
        } => call("char", format!("length: {n}")),
        Shape::Bytes => {
            *bytea = true;
            used.pg_core.insert("customType");
            format!("bytea({name})")
        }
        Shape::Uuid => call("uuid", String::new()),
        Shape::Date => call("date", String::new()),
        Shape::Time { tz, precision } => call("time", time_opts(*tz, *precision)),
        Shape::Timestamp { tz, precision } => call("timestamp", time_opts(*tz, *precision)),
        Shape::Interval => call("interval", String::new()),
        Shape::Json { binary: true } | Shape::Object => call("jsonb", String::new()),
        Shape::Json { binary: false } => call("json", String::new()),
        Shape::Enum(id) => format!("{}({name})", enum_const(*id)),
        Shape::Array(item) => format!("{}.array()", builder(item, name, enum_const, used, bytea)),
        Shape::Fallback { .. } => call("text", String::new()),
    }
}

fn time_opts(tz: bool, precision: Option<u32>) -> String {
    let mut parts = Vec::new();
    if tz {
        parts.push("withTimezone: true".to_owned());
    }
    if let Some(p) = precision {
        parts.push(format!("precision: {p}"));
    }
    parts.join(", ")
}
