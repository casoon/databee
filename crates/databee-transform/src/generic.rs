//! Any dialect to MySQL or SQLite, through the logical model and the capability matrix of the
//! target. Best effort: what the logical model cannot carry is reported, never hidden.

use databee_adapter::{Capability, DatabaseAdapter, Support};
use databee_model::{
    Check, Dialect, Entity, Expr, Extensions, Index, IndexPart, IntBits, LogicalType, Mapping,
    Project, TypeKind,
};
use serde_json::{Map, Value, json};

use crate::ctx::{At, Ctx, expr_text, ext_data, ext_of, id_map};
use crate::expr::{ExprOptions, Translated, translate};
use crate::report::{self, Class, Report};
use crate::rules::ValueRule;
use crate::topg::{describe, leftovers};
use crate::{DataPlan, Transformed};

fn capability(target: Dialect, c: Capability) -> Support {
    match target {
        Dialect::Mysql => databee_mysql::MysqlAdapter::default().capabilities(),
        Dialect::Sqlite => databee_sqlite::SqliteAdapter.capabilities(),
        Dialect::Postgres => databee_postgres::PostgresAdapter.capabilities(),
        Dialect::Mongodb => databee_mongodb::MongodbAdapter.capabilities(),
        Dialect::Mssql => databee_mssql::MssqlAdapter.capabilities(),
    }
    .remove(&c)
    .unwrap_or(Support::None)
}

pub(crate) fn to_dialect(source: &Project, target: Dialect, mapping: &Mapping) -> Transformed {
    let mut sp = source.clone();
    sp.canonicalize();
    let src = &sp;
    let mut cx = Ctx::new(src, target, mapping);
    let from = src.dialect;
    let mut out = Project {
        format_version: src.format_version,
        name: format!("{}-{target}", src.name),
        dialect: target,
        extensions: Extensions::default(),
        namespaces: src.namespaces.clone(),
        entities: Vec::new(),
        types: src.types.clone(),
        domains: src.domains.clone(),
        lint: src.lint.clone(),
    };

    let project_ext = ext_data(&src.extensions, from);
    if !project_ext.is_empty() {
        let at = At {
            object: src.name.clone(),
            file: Some("project.toml".into()),
            json_path: Some(format!("/extensions/{from}")),
            id: None,
        };
        let keys: Vec<String> = project_ext.keys().cloned().collect();
        cx.note(
            report::DROPPED,
            Class::Equivalent,
            &at,
            format!(
                "source settings are not part of the target model: {}",
                keys.join(", ")
            ),
        );
    }

    // Namespaces.
    match target {
        Dialect::Sqlite if src.namespaces.len() > 1 => {
            let at = At {
                object: src.name.clone(),
                file: Some("schema/namespaces.json".into()),
                json_path: None,
                id: None,
            };
            cx.note(
                report::NAMESPACE,
                Class::Manual,
                &at,
                format!(
                    "SQLite has one namespace (`main`), the model has {}; merge the namespaces in the source model first",
                    src.namespaces.len()
                ),
            );
        }
        Dialect::Sqlite => {
            if let Some(ns) = out.namespaces.first_mut()
                && ns.name != "main"
            {
                let at = At {
                    object: ns.name.clone(),
                    file: Some("schema/namespaces.json".into()),
                    json_path: None,
                    id: Some(ns.id),
                };
                cx.note(
                    report::NAMESPACE,
                    Class::Equivalent,
                    &at,
                    format!(
                        "namespace {} becomes `main`, the one namespace of SQLite",
                        ns.name
                    ),
                );
                ns.name = "main".into();
            }
        }
        _ => {}
    }
    for ns in &mut out.namespaces {
        let data = ext_data(&ns.extensions, from);
        if !data.is_empty() {
            let at = At {
                object: ns.name.clone(),
                file: Some("schema/namespaces.json".into()),
                json_path: None,
                id: Some(ns.id),
            };
            let keys: Vec<String> = data.keys().cloned().collect();
            cx.note(
                report::DROPPED,
                Class::Equivalent,
                &at,
                format!(
                    "namespace properties are not carried: {}",
                    describe(&data, &keys)
                ),
            );
        }
        ns.extensions = Extensions::default();
        if target == Dialect::Sqlite {
            ns.comment = None;
        }
    }

    // Types.
    for t in &src.types {
        let at = At {
            object: t.name.clone(),
            file: Some("schema/types.json".into()),
            json_path: None,
            id: Some(t.id),
        };
        match (&t.kind, target) {
            (TypeKind::Enum { values }, Dialect::Mysql) => {
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    &at,
                    format!(
                        "enum type {} becomes ENUM(...) columns ({} values)",
                        t.name,
                        values.len()
                    ),
                );
            }
            (TypeKind::Enum { .. }, _) => {
                cx.note(
                    report::TYPE,
                    Class::Lossy,
                    &at,
                    format!("enum type {} becomes TEXT columns without a check", t.name),
                );
            }
            (TypeKind::Domain { .. }, _) => {
                cx.note(
                    report::UNSUPPORTED,
                    Class::Unsupported,
                    &at,
                    format!(
                        "domain {} has no counterpart; columns keep the base type of their own",
                        t.name
                    ),
                );
            }
        }
    }
    for t in &mut out.types {
        t.extensions = Extensions::default();
    }
    out.types
        .retain(|t| matches!(t.kind, TypeKind::Enum { .. }));

    for e in &src.entities {
        let te = entity(&mut cx, e);
        out.entities.push(te);
    }
    cx.unused_mapping();
    out.canonicalize();
    let report = Report::new(from, target, cx.out);
    let data = DataPlan {
        columns: cx.rules,
        sequences: cx.sequences,
        id_map: id_map(&sp, &out),
        documents: Default::default(),
    };
    Transformed {
        project: out,
        report,
        data,
    }
}

fn put(map: &mut Map<String, Value>, key: &str, value: Value) {
    map.insert(key.to_owned(), value);
}

fn entity(cx: &mut Ctx<'_>, e: &Entity) -> Entity {
    let target = cx.target;
    let from = cx.source;
    let at_table = cx.at_table(e);
    let mut te = e.clone();
    let table_ext = ext_data(&e.extensions, from);
    if !table_ext.is_empty() {
        let keys: Vec<String> = table_ext.keys().cloned().collect();
        cx.note(
            report::DROPPED,
            Class::Lossy,
            &at_table,
            format!(
                "table properties are not carried: {}",
                describe(&table_ext, &keys)
            ),
        );
    }
    te.extensions = Extensions::default();
    if target == Dialect::Sqlite {
        te.comment = None;
    }
    let mut dropped_comments: Vec<String> = Vec::new();
    if target == Dialect::Sqlite && e.comment.is_some() {
        dropped_comments.push("table".into());
    }

    let pk_single = e
        .primary_key
        .as_ref()
        .filter(|k| k.fields.len() == 1)
        .map(|k| k.fields[0]);

    let mut fields = Vec::new();
    for (i, f) in e.fields.iter().enumerate() {
        let at = cx.at_field(e, i);
        let mut src = ext_data(&f.extensions, from);
        let mut nf = f.clone();
        let mut tx: Map<String, Value> = Map::new();
        let mut rules: Vec<ValueRule> = Vec::new();
        if target == Dialect::Sqlite {
            if f.comment.is_some() {
                dropped_comments.push(format!("column {}", f.name));
            }
            nf.comment = None;
        }

        // Type.
        let native_type = src.get("type").and_then(Value::as_str).map(str::to_owned);
        src.remove("type");
        src.remove("precision");
        match &f.ty {
            LogicalType::Bool => {
                if target == Dialect::Mysql {
                    cx.note(
                        report::TYPE,
                        Class::Equivalent,
                        &at,
                        "boolean becomes tinyint(1)",
                    );
                } else {
                    cx.note(
                        report::TYPE,
                        Class::Equivalent,
                        &at,
                        "boolean becomes BOOLEAN (stored as 0 and 1)",
                    );
                }
                rules.push(ValueRule::BoolToInt);
            }
            LogicalType::Uuid => {
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    &at,
                    if target == Dialect::Mysql {
                        "uuid becomes char(36)"
                    } else {
                        "uuid becomes TEXT"
                    },
                );
            }
            LogicalType::Text { max_len: None } if target == Dialect::Mysql => {
                put(&mut tx, "type", json!("longtext"));
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    &at,
                    "text becomes longtext",
                );
            }
            LogicalType::Bytes if target == Dialect::Mysql => {
                put(&mut tx, "type", json!("longblob"));
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    &at,
                    "bytea becomes longblob",
                );
            }
            LogicalType::Timestamp { tz: true } => {
                cx.note(
                    report::TYPE,
                    Class::Lossy,
                    &at,
                    if target == Dialect::Mysql {
                        "timestamptz becomes timestamp (UTC); the range ends 2038-01-19"
                    } else {
                        "timestamptz becomes TIMESTAMP text; the zone offset is not a type of its own"
                    },
                );
            }
            LogicalType::Time { tz: true } => {
                cx.note(
                    report::TYPE,
                    Class::Lossy,
                    &at,
                    "time with time zone becomes time; the zone is dropped",
                );
            }
            LogicalType::Interval => {
                nf.ty = LogicalType::Text { max_len: None };
                cx.note(
                    report::TYPE,
                    Class::Lossy,
                    &at,
                    "interval has no counterpart; the column becomes text",
                );
            }
            LogicalType::Array { .. } => {
                nf.ty = LogicalType::Json;
                cx.note(
                    report::TYPE,
                    Class::Lossy,
                    &at,
                    "array has no counterpart; the column becomes JSON (the values need a conversion the data rules do not cover yet)",
                );
            }
            LogicalType::Object | LogicalType::Union { .. } => {
                nf.ty = LogicalType::Json;
                cx.note(
                    report::TYPE,
                    Class::Lossy,
                    &at,
                    "nested or union type becomes JSON",
                );
            }
            LogicalType::Enum { .. } => {
                if target == Dialect::Sqlite {
                    nf.ty = LogicalType::Text { max_len: None };
                    cx.note(
                        report::TYPE,
                        Class::Lossy,
                        &at,
                        "enum becomes TEXT without a check",
                    );
                } else {
                    cx.note(
                        report::TYPE,
                        Class::Equivalent,
                        &at,
                        "enum becomes ENUM(...)",
                    );
                }
            }
            LogicalType::Native if cx.decide_field(e, f, |d| d.target_type.clone()).is_some() => {
                let t = cx
                    .decide_field(e, f, |d| d.target_type.clone())
                    .expect("decided");
                put(&mut tx, "type", json!(t));
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    &at,
                    format!(
                        "native type {} becomes {t} as the mapping says",
                        native_type.as_deref().unwrap_or("(unnamed)")
                    ),
                )
                .decision = Some("target_type");
            }
            LogicalType::Native => {
                nf.ty = LogicalType::Text { max_len: None };
                let c = cx.note(
                    report::TYPE,
                    Class::Manual,
                    &at,
                    format!(
                        "native type {} has no counterpart in {target}; text is the placeholder",
                        native_type.as_deref().unwrap_or("(unnamed)")
                    ),
                );
                c.original = native_type.clone();
                c.decision = Some("target_type");
                c.options = vec!["a type of the target"];
            }
            LogicalType::Json if target == Dialect::Sqlite => {
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    &at,
                    "jsonb becomes JSON text",
                );
            }
            _ => {
                cx.note(report::TYPE, Class::Exact, &at, "type kept");
            }
        }

        // Identity and serial.
        let identity = src.remove("identity");
        let serial = src.remove("sequence");
        if identity.is_some() || serial.is_some() {
            let integer = matches!(f.ty, LogicalType::Int { .. });
            let single = pk_single == Some(f.id);
            match (target, integer, single) {
                (Dialect::Mysql, true, true) => {
                    put(&mut tx, "auto_increment", json!(true));
                    cx.note(
                        report::IDENTITY,
                        Class::Equivalent,
                        &at,
                        "identity becomes AUTO_INCREMENT",
                    );
                }
                (Dialect::Sqlite, true, true) => {
                    nf.ty = LogicalType::Int { bits: IntBits::B64 };
                    put(&mut tx, "autoincrement", json!(true));
                    cx.note(
                        report::IDENTITY,
                        Class::Equivalent,
                        &at,
                        "identity becomes INTEGER PRIMARY KEY AUTOINCREMENT (the column becomes a 64-bit integer)",
                    );
                }
                _ => {
                    cx.note(
                        report::IDENTITY,
                        Class::Lossy,
                        &at,
                        format!("identity is not kept: {target} needs a single-column integer primary key for it"),
                    );
                }
            }
            if serial.is_some() || identity.is_some() {
                cx.sequences.push(crate::ctx::SequenceSync {
                    entity: e.id,
                    field: f.id,
                    table: cx.table_name(e),
                    column: f.name.clone(),
                });
            }
        }

        // Generated.
        if let Some(g) = src
            .remove("generated")
            .and_then(|g| g.as_str().map(str::to_owned))
        {
            let gat = at.aspect("generated");
            match translate_expr(cx, &gat, &g) {
                Some(text) => {
                    put(&mut tx, "generated", json!(text));
                    put(&mut tx, "storage", json!("stored"));
                    cx.note(
                        report::GENERATED,
                        Class::Equivalent,
                        &gat,
                        format!("generated column becomes ({text}) STORED"),
                    );
                }
                None => nf.nullable = true,
            }
        }
        src.remove("storage");

        // Default.
        if let Some(d) = &f.default {
            let dat = at.aspect("default");
            let text = expr_text(d);
            if text.eq_ignore_ascii_case("null")
                || text.to_ascii_lowercase().starts_with("nextval(")
            {
                nf.default = None;
            } else {
                nf.default = translate_expr(cx, &dat, text).map(|t| {
                    // MySQL wants an expression default in parentheses.
                    let lower = t.to_ascii_lowercase();
                    let timestamp =
                        lower.starts_with("now(") || lower.starts_with("current_timestamp");
                    Expr::new(
                        if target == Dialect::Mysql
                            && t.contains('(')
                            && !t.starts_with('(')
                            && !timestamp
                        {
                            format!("({t})")
                        } else {
                            t
                        },
                    )
                });
            }
        }
        if let Some(c) = src.remove("collation") {
            cx.note(
                report::DROPPED,
                Class::Lossy,
                &at,
                format!("collation {c} is not kept"),
            );
        }
        leftovers(cx, &at, &src);
        nf.extensions = ext_of(target, tx);
        cx.rules_for(e, f, rules);
        fields.push(nf);
    }
    te.fields = fields;

    if !dropped_comments.is_empty() {
        cx.note(
            report::COMMENT,
            Class::Lossy,
            &at_table,
            format!(
                "SQLite has no comments: {} comment(s) are left out",
                dropped_comments.len()
            ),
        );
    }

    if let Some(pk) = &mut te.primary_key {
        pk.extensions = Extensions::default();
    }
    for (i, k) in te.unique_keys.iter_mut().enumerate() {
        let data = ext_data(&e.unique_keys[i].extensions, from);
        if !data.is_empty() {
            let at = cx.at_unique(e, i);
            leftovers(cx, &at, &data);
        }
        k.extensions = Extensions::default();
    }
    for (i, fk) in te.foreign_keys.iter_mut().enumerate() {
        let data = ext_data(&e.foreign_keys[i].extensions, from);
        if !data.is_empty() {
            let at = cx.at_foreign_key(e, i);
            leftovers(cx, &at, &data);
        }
        fk.extensions = Extensions::default();
    }

    // Checks.
    let mut checks: Vec<Check> = Vec::new();
    for (i, c) in e.checks.iter().enumerate() {
        let at = cx.at_check(e, i);
        let data = ext_data(&c.extensions, from);
        leftovers(cx, &at, &data);
        if let Some(text) = translate_expr(cx, &at, expr_text(&c.expr)) {
            let mut nc = c.clone();
            nc.expr = Expr::new(text);
            nc.extensions = Extensions::default();
            checks.push(nc);
        }
    }
    te.checks = checks;

    // Indexes.
    let mut indexes: Vec<Index> = Vec::new();
    for (i, ix) in e.indexes.iter().enumerate() {
        let at = cx.at_index(e, i);
        let mut data = ext_data(&ix.extensions, from);
        let method = data
            .remove("method")
            .and_then(|m| m.as_str().map(str::to_ascii_lowercase));
        let include = data.remove("include");
        data.remove("definition");
        let parts_ext = data.remove("parts");
        let mut nix = ix.clone();
        let mut tx = Map::new();
        if let Some(pred) = &ix.predicate {
            if target == Dialect::Mysql {
                cx.note(
                    report::INDEX,
                    Class::Unsupported,
                    &at,
                    "partial index has no counterpart in MySQL; the index is left out",
                );
                continue;
            }
            let pat = at.aspect("predicate");
            match translate_expr(cx, &pat, expr_text(pred)) {
                Some(t) => nix.predicate = Some(Expr::new(t)),
                None => continue,
            }
        }
        if let Some(m) = method.as_deref()
            && !matches!(m, "btree" | "hash")
        {
            cx.note(
                report::INDEX,
                Class::Lossy,
                &at,
                format!("index method {m} has no counterpart; a B-tree index is created"),
            );
        }
        if include.is_some() {
            cx.note(
                report::INDEX,
                Class::Lossy,
                &at,
                "INCLUDE columns are not kept",
            );
        }
        let mut parts = Vec::new();
        let mut broken = false;
        for (n, p) in ix.parts.iter().enumerate() {
            match p {
                IndexPart::Field(_) => parts.push(p.clone()),
                IndexPart::Expr(x) => {
                    let level = capability(target, Capability::ExpressionIndex);
                    if level == Support::None {
                        cx.note(
                            report::INDEX,
                            Class::Unsupported,
                            &at,
                            "expression index has no counterpart here; the index is left out",
                        );
                        broken = true;
                        break;
                    }
                    let pat = at.aspect(&format!("part{}", n + 1));
                    match translate_expr(cx, &pat, expr_text(x)) {
                        Some(t) => parts.push(IndexPart::Expr(Expr::new(t))),
                        None => {
                            broken = true;
                            break;
                        }
                    }
                }
            }
        }
        if broken {
            continue;
        }
        nix.parts = parts;
        if let Some(Value::Array(list)) = parts_ext {
            let dirs: Vec<Value> = list
                .iter()
                .map(|p| {
                    if p.get("desc") == Some(&Value::Bool(true)) {
                        json!({"desc": true})
                    } else {
                        json!({})
                    }
                })
                .collect();
            if dirs.iter().any(|d| d.get("desc").is_some()) {
                put(&mut tx, "parts", Value::Array(dirs));
            }
        }
        leftovers(cx, &at, &data);
        nix.extensions = ext_of(target, tx);
        indexes.push(nix);
    }
    te.indexes = indexes;
    te
}

/// Translates an expression for the target; a failure is a `Manual` conversion that keeps the
/// original text (or the translation the mapping gives).
fn translate_expr(cx: &mut Ctx<'_>, at: &At, text: &str) -> Option<String> {
    match translate(text, cx.source, cx.target, ExprOptions::default()) {
        Translated::Ok { text: out, exact } => {
            if !exact {
                cx.note(
                    report::EXPRESSION,
                    Class::Equivalent,
                    at,
                    format!("expression becomes {out}"),
                );
            }
            Some(out)
        }
        Translated::Manual(reason) => {
            if let Some(d) = cx.expression_decision(at) {
                if d.drop {
                    cx.note(
                        report::EXPRESSION,
                        Class::Lossy,
                        at,
                        "left out as the mapping says",
                    )
                    .decision = Some("expressions");
                    return None;
                }
                if let Some(t) = &d.translate {
                    cx.note(
                        report::EXPRESSION,
                        Class::Equivalent,
                        at,
                        format!("expression becomes {t} as the mapping says"),
                    )
                    .decision = Some("expressions");
                    return Some(t.clone());
                }
            }
            let c = cx.note(
                report::EXPRESSION,
                Class::Manual,
                at,
                format!("expression cannot be translated ({reason}); it is left out until the mapping gives its translation"),
            );
            c.original = Some(text.to_owned());
            c.decision = Some("expressions");
            None
        }
    }
}
