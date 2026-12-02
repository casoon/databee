//! DBML to project: resolves names, maps types and creates the model objects.

use std::collections::BTreeMap;

use databee_model::{
    Check, Diagnostic, Entity, EntityKind, Expr, Extension, Extensions, Field, ForeignKey, Id,
    IdGen, Index, IndexPart, Key, Meta, Namespace, Project, RefAction, Severity, TypeDef, TypeKind,
};
use databee_postgres::{EXTENSION_VERSION, map_type};
use serde_json::json;

use super::export::CONSTRAINT_MARKER;
use super::parse::{
    ColumnAst, DefaultValue, Endpoint, IndexAst, IndexPartAst, Pos, RefAst, TableAst, UNSUPPORTED,
    parse,
};

pub const REFERENCE: &str = "DB-DBML-003";

fn unresolved(pos: Pos, message: String) -> Diagnostic {
    Diagnostic::error(REFERENCE, format!("line {}: {message}", pos.line))
}

/// Expands DBML and PostgreSQL aliases to the text `format_type` prints.
fn normalize_type(text: &str) -> String {
    if let Some(item) = text.strip_suffix("[]") {
        return format!("{}[]", normalize_type(item));
    }
    let t = text.trim();
    let (base, args) = match t.find('(') {
        Some(i) if t.ends_with(')') => (&t[..i], &t[i..]),
        Some(_) => return text.to_owned(),
        None => (t, ""),
    };
    let (name, suffix) = match base.trim().to_ascii_lowercase().as_str() {
        "varchar" | "character varying" => ("character varying", ""),
        "char" | "bpchar" => ("character", ""),
        "int" | "int4" | "integer" => ("integer", ""),
        "int8" | "bigint" => ("bigint", ""),
        "int2" | "smallint" => ("smallint", ""),
        "bool" | "boolean" => ("boolean", ""),
        "float4" | "real" => ("real", ""),
        "float8" | "float" | "double precision" => ("double precision", ""),
        "decimal" | "numeric" => ("numeric", ""),
        "timestamptz" | "timestamp with time zone" => ("timestamp", " with time zone"),
        "timestamp" => ("timestamp", " without time zone"),
        "timetz" => ("time", " with time zone"),
        "time" => ("time", " without time zone"),
        _ => return text.to_owned(),
    };
    format!("{name}{args}{suffix}")
}

fn sql_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn ref_action(
    word: Option<&str>,
    which: &str,
    table: &str,
    diags: &mut Vec<Diagnostic>,
) -> RefAction {
    match word.map(str::to_ascii_lowercase).as_deref() {
        None | Some("no action") => RefAction::NoAction,
        Some("restrict") => RefAction::Restrict,
        Some("cascade") => RefAction::Cascade,
        Some("set null") => RefAction::SetNull,
        Some("set default") => RefAction::SetDefault,
        Some(other) => {
            diags.push(Diagnostic::new(
                UNSUPPORTED,
                Severity::Warning,
                format!("reference `{which}` action `{other}` on `{table}` is not supported and was ignored"),
            ));
            RefAction::NoAction
        }
    }
}

struct TableKey {
    schema: String,
    name: String,
}

struct Builder<'a> {
    ids: &'a mut dyn IdGen,
    namespaces: BTreeMap<String, Id>,
    project: Project,
    diagnostics: Vec<Diagnostic>,
}

impl Builder<'_> {
    fn namespace(&mut self, name: &str) -> Id {
        if let Some(id) = self.namespaces.get(name) {
            return *id;
        }
        let id = self.ids.next_id();
        self.namespaces.insert(name.to_owned(), id);
        self.project.namespaces.push(Namespace {
            id,
            name: name.to_owned(),
            comment: None,
            extensions: Extensions::default(),
        });
        id
    }
}

fn pg_extension(data: serde_json::Value) -> Extensions {
    let mut map = BTreeMap::new();
    map.insert(
        "postgres".to_owned(),
        Extension {
            version: EXTENSION_VERSION,
            data,
        },
    );
    Extensions(map)
}

fn default_expr(d: &DefaultValue) -> Option<Expr> {
    match d {
        DefaultValue::Str(s) => Some(Expr::new(sql_literal(s))),
        DefaultValue::Num(s) | DefaultValue::Expr(s) => Some(Expr::new(s.clone())),
        DefaultValue::Word(w) if w.eq_ignore_ascii_case("null") => None,
        DefaultValue::Word(w) => Some(Expr::new(w.to_ascii_lowercase())),
    }
}

/// A table with the IDs needed to wire keys and references.
struct Built {
    entity: Entity,
    key: TableKey,
    alias: Option<String>,
}

fn key_name(table: &str, columns: &[String], suffix: &str) -> String {
    format!("{table}_{}_{suffix}", columns.join("_"))
}

pub fn from_dbml(text: &str, ids: &mut dyn IdGen) -> (Project, Vec<Diagnostic>) {
    let (ast, mut diagnostics) = parse(text);
    let Some(ast) = ast else {
        return (Project::new("dbml"), diagnostics);
    };
    let mut b = Builder {
        ids,
        namespaces: BTreeMap::new(),
        project: Project::new(ast.project_name.as_deref().unwrap_or("dbml")),
        diagnostics: Vec::new(),
    };
    for (name, note) in &ast.schema_notes {
        let id = b.namespace(name);
        if let Some(ns) = b.project.namespaces.iter_mut().find(|n| n.id == id) {
            ns.comment = Some(note.clone());
        }
    }

    // Enum names as PostgreSQL prints them: bare in `public`, else `schema.name`.
    let mut enum_ids: BTreeMap<String, Id> = BTreeMap::new();
    for e in &ast.enums {
        let schema = e.schema.as_deref().unwrap_or("public");
        let ns = b.namespace(schema);
        let id = b.ids.next_id();
        b.project.types.push(TypeDef {
            id,
            namespace: ns,
            name: e.name.clone(),
            kind: TypeKind::Enum {
                values: e.values.clone(),
            },
            extensions: Extensions::default(),
        });
        enum_ids.insert(format!("{schema}.{}", e.name), id);
        if schema == "public" {
            enum_ids.insert(e.name.clone(), id);
        }
    }
    let lookup = |s: &str| enum_ids.get(s).copied();

    let mut built: Vec<Built> = Vec::new();
    let mut inline_refs: Vec<RefAst> = Vec::new();
    for t in &ast.tables {
        let schema = t.schema.clone().unwrap_or_else(|| "public".to_owned());
        let ns = b.namespace(&schema);
        let entity = build_table(&mut b, t, ns, &lookup);
        for c in &t.columns {
            if let Some((op, target)) = &c.inline_ref {
                inline_refs.push(RefAst {
                    name: None,
                    left: Endpoint {
                        schema: t.schema.clone(),
                        table: t.name.clone(),
                        columns: vec![c.name.clone()],
                    },
                    op: *op,
                    right: target.clone(),
                    delete: None,
                    update: None,
                    pos: c.pos,
                });
            }
        }
        built.push(Built {
            entity,
            key: TableKey {
                schema,
                name: t.name.clone(),
            },
            alias: t.alias.clone(),
        });
    }

    for r in ast.refs.iter().chain(&inline_refs) {
        build_ref(&mut b, &mut built, r);
    }

    for t in built {
        b.project.entities.push(t.entity);
    }
    b.project.canonicalize();
    diagnostics.append(&mut b.diagnostics);
    (b.project, diagnostics)
}

fn build_table(
    b: &mut Builder,
    t: &TableAst,
    ns: Id,
    enums: &dyn Fn(&str) -> Option<Id>,
) -> Entity {
    let mut entity = Entity {
        id: b.ids.next_id(),
        namespace: ns,
        name: t.name.clone(),
        kind: EntityKind::Table,
        comment: t.note.clone(),
        fields: Vec::new(),
        primary_key: None,
        unique_keys: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        indexes: Vec::new(),
        meta: Meta::default(),
        extensions: Extensions::default(),
    };
    for c in &t.columns {
        let f = build_field(b, c, enums);
        entity.fields.push(f);
    }
    let column_id =
        |entity: &Entity, name: &str| entity.fields.iter().find(|f| f.name == name).map(|f| f.id);

    let pk_columns: Vec<&ColumnAst> = t.columns.iter().filter(|c| c.pk).collect();
    if !pk_columns.is_empty() {
        entity.primary_key = Some(Key {
            id: b.ids.next_id(),
            name: Some(format!("{}_pkey", t.name)),
            name_generated: false,
            fields: pk_columns
                .iter()
                .filter_map(|c| column_id(&entity, &c.name))
                .collect(),
            extensions: Extensions::default(),
        });
    }
    for c in t.columns.iter().filter(|c| c.unique) {
        let fields: Vec<Id> = column_id(&entity, &c.name).into_iter().collect();
        entity.unique_keys.push(Key {
            id: b.ids.next_id(),
            name: Some(key_name(&t.name, std::slice::from_ref(&c.name), "key")),
            name_generated: false,
            fields,
            extensions: Extensions::default(),
        });
    }

    for i in &t.indexes {
        build_index(b, t, &mut entity, i);
    }

    for (n, c) in t.checks.iter().enumerate() {
        let (name, generated) = match &c.name {
            Some(n) => (n.clone(), false),
            None => (format!("{}_check{}", t.name, n + 1), true),
        };
        entity.checks.push(Check {
            id: b.ids.next_id(),
            name,
            name_generated: generated,
            expr: Expr::new(c.expr.clone()),
            extensions: Extensions::default(),
        });
    }
    entity
}

fn build_field(b: &mut Builder, c: &ColumnAst, enums: &dyn Fn(&str) -> Option<Id>) -> Field {
    let mapped = map_type(&normalize_type(&c.ty), enums);
    Field {
        optional: false,
        sensitive: false,
        id: b.ids.next_id(),
        name: c.name.clone(),
        ty: mapped.ty,
        nullable: !(c.not_null || c.pk),
        default: c.default.as_ref().and_then(default_expr),
        comment: c.note.clone(),
        children: Vec::new(),
        meta: Meta::default(),
        extensions: mapped.extension.map(pg_extension).unwrap_or_default(),
    }
}

fn build_index(b: &mut Builder, t: &TableAst, entity: &mut Entity, i: &IndexAst) {
    let mut parts = Vec::new();
    let mut labels = Vec::new();
    for p in &i.parts {
        match p {
            IndexPartAst::Column(name) => {
                match entity.fields.iter().find(|f| &f.name == name) {
                    Some(f) => parts.push(IndexPart::Field(f.id)),
                    None => {
                        b.diagnostics.push(unresolved(
                            i.pos,
                            format!("index on `{}` refers to unknown column `{name}`", t.name),
                        ));
                        return;
                    }
                }
                labels.push(name.clone());
            }
            IndexPartAst::Expr(e) => {
                parts.push(IndexPart::Expr(Expr::new(e.clone())));
                labels.push("expr".to_owned());
            }
        }
    }
    let field_ids: Vec<Id> = parts
        .iter()
        .filter_map(|p| match p {
            IndexPart::Field(id) => Some(*id),
            IndexPart::Expr(_) => None,
        })
        .collect();
    let id = b.ids.next_id();
    if i.pk {
        if entity.primary_key.is_some() {
            b.diagnostics.push(Diagnostic::new(
                UNSUPPORTED,
                Severity::Warning,
                format!(
                    "line {}: table `{}` already has a primary key; duplicate was ignored",
                    i.pos.line, t.name
                ),
            ));
            return;
        }
        for f in &mut entity.fields {
            if field_ids.contains(&f.id) {
                f.nullable = false;
            }
        }
        entity.primary_key = Some(Key {
            id,
            name: Some(i.name.clone().unwrap_or_else(|| format!("{}_pkey", t.name))),
            name_generated: false,
            fields: field_ids,
            extensions: Extensions::default(),
        });
    } else if i.unique && i.note.as_deref() == Some(CONSTRAINT_MARKER) {
        entity.unique_keys.push(Key {
            id,
            name: Some(
                i.name
                    .clone()
                    .unwrap_or_else(|| key_name(&t.name, &labels, "key")),
            ),
            name_generated: i.name.is_none(),
            fields: field_ids,
            extensions: Extensions::default(),
        });
    } else {
        entity.indexes.push(Index {
            id,
            name: i
                .name
                .clone()
                .unwrap_or_else(|| key_name(&t.name, &labels, "idx")),
            name_generated: i.name.is_none(),
            unique: i.unique,
            parts,
            predicate: None,
            extensions: i
                .method
                .as_ref()
                .map(|m| pg_extension(json!({ "method": m })))
                .unwrap_or_default(),
        });
    }
}

fn find_table(built: &[Built], e: &Endpoint) -> Option<usize> {
    match &e.schema {
        Some(schema) => built
            .iter()
            .position(|t| &t.key.schema == schema && t.key.name == e.table),
        None => built
            .iter()
            .position(|t| t.key.schema == "public" && t.key.name == e.table)
            .or_else(|| {
                built
                    .iter()
                    .position(|t| t.alias.as_deref() == Some(&e.table))
            }),
    }
}

fn columns_of(built: &Built, e: &Endpoint) -> Result<Vec<Id>, String> {
    e.columns
        .iter()
        .map(|c| {
            built
                .entity
                .fields
                .iter()
                .find(|f| &f.name == c)
                .map(|f| f.id)
                .ok_or_else(|| format!("unknown column `{c}` in table `{}`", built.key.name))
        })
        .collect()
}

fn build_ref(b: &mut Builder, built: &mut [Built], r: &RefAst) {
    // `>`: the left side holds the foreign key; `<`: the right side does; `-`: the left.
    let (from, to) = if r.op == '<' {
        (&r.right, &r.left)
    } else {
        (&r.left, &r.right)
    };
    let (Some(fi), Some(ti)) = (find_table(built, from), find_table(built, to)) else {
        let missing = if find_table(built, from).is_none() {
            from
        } else {
            to
        };
        b.diagnostics.push(unresolved(
            r.pos,
            format!("reference to unknown table `{}`", missing.table),
        ));
        return;
    };
    let (fields, target_fields) = match (columns_of(&built[fi], from), columns_of(&built[ti], to)) {
        (Ok(f), Ok(t)) => (f, t),
        (Err(m), _) | (_, Err(m)) => {
            b.diagnostics.push(unresolved(r.pos, m));
            return;
        }
    };
    if fields.len() != target_fields.len() {
        b.diagnostics.push(unresolved(
            r.pos,
            "reference sides have a different number of columns".to_owned(),
        ));
        return;
    }
    let table = built[fi].key.name.clone();
    let on_delete = ref_action(r.delete.as_deref(), "delete", &table, &mut b.diagnostics);
    let on_update = ref_action(r.update.as_deref(), "update", &table, &mut b.diagnostics);
    let (name, generated) = match &r.name {
        Some(n) => (n.clone(), false),
        None => (key_name(&table, &from.columns, "fkey"), true),
    };
    let target = built[ti].entity.id;
    built[fi].entity.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: b.ids.next_id(),
        name,
        name_generated: generated,
        fields,
        target_entity: target,
        target_fields,
        on_delete,
        on_update,
        extensions: Extensions::default(),
    });
}
