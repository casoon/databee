//! Semantic comparison of two projects. Pure: no I/O, no database.
//!
//! `compare` works on qualified names (for live databases); `diff` works on
//! model IDs and yields a `ChangeSet` (for evolution between model stages).
//!
//! Objects are matched by qualified name, never by ID. Column order is
//! semantic; the order of constraints, indexes and types is not. Constraints
//! and indexes whose name is marked as generated are matched by structure
//! when both sides generated it. IDs, `meta`, the domain overlay and the
//! `definition` of indexes are ignored. Expressions compare as `canonical`,
//! else `source`.

mod changes;

use std::collections::{BTreeMap, BTreeSet};

pub use changes::{Change, ChangeSet, Forced, ObjectKind, Op, RENAME_THRESHOLD, diff, diff_with};

use databee_model::{
    Check, Entity, Expr, Extensions, Field, ForeignKey, Id, Index, IndexPart, Key, LogicalType,
    Project, TypeDef, TypeKind,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// Qualified path, e.g. `public.order.columns.status.default`.
    pub path: String,
    pub left: Option<String>,
    pub right: Option<String>,
}

struct Obj {
    parent: Option<String>,
    props: BTreeMap<String, String>,
    name_generated: bool,
    /// Column names in model order (entities only).
    columns: Vec<String>,
}

type Objs = BTreeMap<String, Obj>;

#[derive(Default)]
struct Names {
    namespaces: BTreeMap<Id, String>,
    fields: BTreeMap<Id, String>,
    entities: BTreeMap<Id, String>,
    types: BTreeMap<Id, String>,
}

impl Names {
    fn of(p: &Project) -> Names {
        fn fields(out: &mut BTreeMap<Id, String>, fs: &[Field]) {
            for f in fs {
                out.insert(f.id, f.name.clone());
                fields(out, &f.children);
            }
        }
        let mut n = Names::default();
        for ns in &p.namespaces {
            n.namespaces.insert(ns.id, ns.name.clone());
        }
        for t in &p.types {
            n.types.insert(t.id, n.qualified(t.namespace, &t.name));
        }
        for e in &p.entities {
            n.entities.insert(e.id, n.qualified(e.namespace, &e.name));
            fields(&mut n.fields, &e.fields);
        }
        n
    }

    fn qualified(&self, ns: Id, name: &str) -> String {
        format!(
            "{}.{name}",
            self.namespaces.get(&ns).map_or("?", String::as_str)
        )
    }

    fn field(&self, id: &Id) -> String {
        self.fields
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    fn fields(&self, ids: &[Id]) -> String {
        let names: Vec<String> = ids.iter().map(|i| self.field(i)).collect();
        format!("({})", names.join(", "))
    }

    fn entity(&self, id: &Id) -> String {
        self.entities
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }
}

fn expr(e: &Expr) -> String {
    e.canonical.clone().unwrap_or_else(|| e.source.clone())
}

fn render_type(ty: &LogicalType, n: &Names) -> String {
    match ty {
        LogicalType::Bool => "bool".into(),
        LogicalType::Int { bits } => format!("int{}", u8::from(*bits)),
        LogicalType::Decimal { precision, scale } => format!("decimal({precision},{scale})"),
        LogicalType::Float { bits } => format!("float{bits}"),
        LogicalType::Text { max_len: None } => "text".into(),
        LogicalType::Text { max_len: Some(l) } => format!("text({l})"),
        LogicalType::Bytes => "bytes".into(),
        LogicalType::Uuid => "uuid".into(),
        LogicalType::Date => "date".into(),
        LogicalType::Time { tz } => if *tz { "timetz" } else { "time" }.into(),
        LogicalType::Timestamp { tz } => if *tz { "timestamptz" } else { "timestamp" }.into(),
        LogicalType::Interval => "interval".into(),
        LogicalType::Json => "json".into(),
        LogicalType::Array { item } => format!("array<{}>", render_type(item, n)),
        LogicalType::Object => "object".into(),
        LogicalType::Enum { type_id } => format!(
            "enum({})",
            n.types
                .get(type_id)
                .map_or_else(|| type_id.to_string(), Clone::clone)
        ),
        LogicalType::Union { variants } => {
            let v: Vec<String> = variants.iter().map(|v| render_type(v, n)).collect();
            format!("union<{}>", v.join("|"))
        }
        LogicalType::Native => "native".into(),
    }
}

type Props = BTreeMap<String, String>;

fn ext_props(props: &mut Props, exts: &Extensions, skip: &[&str]) {
    for (dialect, ext) in &exts.0 {
        match ext.data.as_object() {
            Some(map) => {
                for (k, v) in map.iter().filter(|(k, _)| !skip.contains(&k.as_str())) {
                    let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                    props.insert(format!("ext.{dialect}.{k}"), text);
                }
            }
            None => {
                props.insert(format!("ext.{dialect}"), ext.data.to_string());
            }
        }
    }
}

fn add(objs: &mut Objs, path: String, parent: &str, props: Props) {
    objs.insert(
        path,
        Obj {
            parent: Some(parent.to_owned()),
            props,
            name_generated: false,
            columns: vec![],
        },
    );
}

fn add_fields(objs: &mut Objs, n: &Names, parent: &str, segment: &str, fields: &[Field]) {
    for f in fields {
        let path = format!("{parent}.{segment}.{}", f.name);
        let mut props = Props::new();
        props.insert("type".into(), render_type(&f.ty, n));
        props.insert("nullable".into(), f.nullable.to_string());
        if f.optional {
            props.insert("optional".into(), "true".into());
        }
        if f.sensitive {
            props.insert("sensitive".into(), "true".into());
        }
        if let Some(d) = &f.default {
            props.insert("default".into(), expr(d));
        }
        if let Some(c) = &f.comment {
            props.insert("comment".into(), c.clone());
        }
        ext_props(&mut props, &f.extensions, &[]);
        add(objs, path.clone(), parent, props);
        add_fields(objs, n, &path, "children", &f.children);
    }
}

fn named(objs: &mut Objs, path: String, parent: &str, props: Props, name: &str, generated: bool) {
    let mut props = props;
    props.insert("name".into(), name.to_owned());
    objs.insert(
        path,
        Obj {
            parent: Some(parent.to_owned()),
            props,
            name_generated: generated,
            columns: vec![],
        },
    );
}

/// Path segment: the name, or the structure if the name was generated.
fn ident(name: &str, generated: bool, signature: &str) -> String {
    if generated {
        format!("<generated {signature}>")
    } else {
        name.to_owned()
    }
}

fn add_key(objs: &mut Objs, n: &Names, parent: &str, segment: &str, k: &Key) {
    let cols = n.fields(&k.fields);
    let mut props = Props::new();
    props.insert("columns".into(), cols.clone());
    ext_props(&mut props, &k.extensions, &[]);
    let name = k.name.as_deref().unwrap_or("");
    let path = format!(
        "{parent}.{segment}.{}",
        ident(name, k.name_generated, &cols)
    );
    named(objs, path, parent, props, name, k.name_generated);
}

fn add_foreign_key(objs: &mut Objs, n: &Names, parent: &str, k: &ForeignKey) {
    let mut props = Props::new();
    let cols = n.fields(&k.fields);
    props.insert("columns".into(), cols.clone());
    props.insert("references".into(), n.entity(&k.target_entity));
    props.insert("target_columns".into(), n.fields(&k.target_fields));
    props.insert("on_delete".into(), format!("{:?}", k.on_delete));
    props.insert("on_update".into(), format!("{:?}", k.on_update));
    ext_props(&mut props, &k.extensions, &[]);
    let sig = format!(
        "{cols} -> {}{}",
        n.entity(&k.target_entity),
        n.fields(&k.target_fields)
    );
    let path = format!(
        "{parent}.foreign_keys.{}",
        ident(&k.name, k.name_generated, &sig)
    );
    named(objs, path, parent, props, &k.name, k.name_generated);
}

fn add_check(objs: &mut Objs, parent: &str, c: &Check) {
    let mut props = Props::new();
    props.insert("expr".into(), expr(&c.expr));
    ext_props(&mut props, &c.extensions, &[]);
    let path = format!(
        "{parent}.checks.{}",
        ident(&c.name, c.name_generated, &expr(&c.expr))
    );
    named(objs, path, parent, props, &c.name, c.name_generated);
}

fn add_index(objs: &mut Objs, n: &Names, parent: &str, i: &Index) {
    let parts: Vec<String> = i
        .parts
        .iter()
        .map(|p| match p {
            IndexPart::Field(id) => n.field(id),
            IndexPart::Expr(e) => format!("expr:{}", expr(e)),
        })
        .collect();
    let parts = format!("({})", parts.join(", "));
    let mut props = Props::new();
    props.insert("unique".into(), i.unique.to_string());
    props.insert("parts".into(), parts.clone());
    if let Some(p) = &i.predicate {
        props.insert("predicate".into(), expr(p));
    }
    ext_props(&mut props, &i.extensions, &["definition"]);
    let sig = format!("{parts} unique={}", i.unique);
    let path = format!(
        "{parent}.indexes.{}",
        ident(&i.name, i.name_generated, &sig)
    );
    named(objs, path, parent, props, &i.name, i.name_generated);
}

fn add_type(objs: &mut Objs, n: &Names, ns_path: &str, t: &TypeDef) {
    let mut props = Props::new();
    match &t.kind {
        TypeKind::Enum { values } => {
            props.insert("kind".into(), "enum".into());
            props.insert("values".into(), format!("{values:?}"));
        }
        TypeKind::Domain { base, check } => {
            props.insert("kind".into(), "domain".into());
            props.insert("base".into(), render_type(base, n));
            if let Some(c) = check {
                props.insert("check".into(), expr(c));
            }
        }
    }
    ext_props(&mut props, &t.extensions, &[]);
    add(objs, format!("{ns_path}.types.{}", t.name), ns_path, props);
}

fn add_entity(objs: &mut Objs, n: &Names, ns_path: &str, e: &Entity) {
    let path = format!("{ns_path}.{}", e.name);
    let mut props = Props::new();
    props.insert("kind".into(), format!("{:?}", e.kind));
    if let Some(c) = &e.comment {
        props.insert("comment".into(), c.clone());
    }
    ext_props(&mut props, &e.extensions, &[]);
    objs.insert(
        path.clone(),
        Obj {
            parent: Some(ns_path.to_owned()),
            props,
            name_generated: false,
            columns: e.fields.iter().map(|f| f.name.clone()).collect(),
        },
    );
    add_fields(objs, n, &path, "columns", &e.fields);
    if let Some(pk) = &e.primary_key {
        let mut props = Props::new();
        props.insert("columns".into(), n.fields(&pk.fields));
        ext_props(&mut props, &pk.extensions, &[]);
        let name = pk.name.as_deref().unwrap_or("");
        named(
            objs,
            format!("{path}.primary_key"),
            &path,
            props,
            name,
            pk.name_generated,
        );
    }
    for k in &e.unique_keys {
        add_key(objs, n, &path, "unique_keys", k);
    }
    for k in &e.foreign_keys {
        add_foreign_key(objs, n, &path, k);
    }
    for c in &e.checks {
        add_check(objs, &path, c);
    }
    for i in &e.indexes {
        add_index(objs, n, &path, i);
    }
}

fn flatten(p: &Project) -> Objs {
    let n = Names::of(p);
    let mut objs = Objs::new();
    for ns in &p.namespaces {
        let mut props = Props::new();
        if let Some(c) = &ns.comment {
            props.insert("comment".into(), c.clone());
        }
        ext_props(&mut props, &ns.extensions, &[]);
        objs.insert(
            ns.name.clone(),
            Obj {
                parent: None,
                props,
                name_generated: false,
                columns: vec![],
            },
        );
    }
    for t in &p.types {
        add_type(&mut objs, &n, &n.namespaces[&t.namespace], t);
    }
    for e in &p.entities {
        add_entity(&mut objs, &n, &n.namespaces[&e.namespace], e);
    }
    objs
}

fn describe(o: &Obj) -> String {
    let parts: Vec<String> = o.props.iter().map(|(k, v)| format!("{k}={v}")).collect();
    parts.join("; ")
}

fn diff_obj(path: &str, l: &Obj, r: &Obj, out: &mut Vec<Difference>) {
    let both_generated = l.name_generated && r.name_generated;
    let keys: BTreeSet<&String> = l.props.keys().chain(r.props.keys()).collect();
    for k in keys {
        if both_generated && k == "name" {
            continue;
        }
        let (a, b) = (l.props.get(k), r.props.get(k));
        if a != b {
            out.push(Difference {
                path: format!("{path}.{k}"),
                left: a.cloned(),
                right: b.cloned(),
            });
        }
    }
    // Column order, judged only over the columns both sides have.
    let in_both = |c: &&String| l.columns.contains(c) && r.columns.contains(c);
    let lo: Vec<&String> = l.columns.iter().filter(in_both).collect();
    let ro: Vec<&String> = r.columns.iter().filter(in_both).collect();
    if lo != ro {
        let join = |v: Vec<&String>| v.into_iter().cloned().collect::<Vec<_>>().join(", ");
        out.push(Difference {
            path: format!("{path}.columns"),
            left: Some(join(lo)),
            right: Some(join(ro)),
        });
    }
}

/// Differences between two projects; an empty list means semantically equal.
/// Children of an object missing on one side are not reported separately.
pub fn compare(left: &Project, right: &Project) -> Vec<Difference> {
    let (l, r) = (flatten(left), flatten(right));
    let paths: BTreeSet<&String> = l.keys().chain(r.keys()).collect();
    let mut skipped: BTreeSet<&String> = BTreeSet::new();
    let mut out = Vec::new();
    for path in paths {
        let (a, b) = (l.get(path), r.get(path));
        let parent = a.or(b).and_then(|o| o.parent.as_ref());
        if parent.is_some_and(|p| skipped.contains(p)) {
            skipped.insert(path);
            continue;
        }
        match (a, b) {
            (Some(a), Some(b)) => diff_obj(path, a, b, &mut out),
            _ => {
                skipped.insert(path);
                out.push(Difference {
                    path: path.clone(),
                    left: a.map(describe),
                    right: b.map(describe),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use databee_model::{
        EntityKind, Extension, IdGen, IntBits, Meta, Namespace, RefAction, SeqIdGen,
    };

    fn field(ids: &mut SeqIdGen, name: &str) -> Field {
        Field {
            optional: false,
            sensitive: false,
            id: ids.next_id(),
            name: name.into(),
            ty: LogicalType::Int { bits: IntBits::B32 },
            nullable: false,
            default: None,
            comment: None,
            children: vec![],
            meta: Meta::default(),
            extensions: Extensions::default(),
        }
    }

    /// `public.t(a, b, c)` with check `c > 0` and index `t_a_idx (a)`, built from `ids`.
    fn project(ids: &mut SeqIdGen) -> Project {
        let mut p = Project::new("p");
        let ns = ids.next_id();
        p.namespaces.push(Namespace {
            id: ns,
            name: "public".into(),
            comment: None,
            extensions: Extensions::default(),
        });
        let fields: Vec<Field> = ["a", "b", "c"].iter().map(|n| field(ids, n)).collect();
        let (a, b) = (fields[0].id, fields[1].id);
        p.entities.push(Entity {
            id: ids.next_id(),
            namespace: ns,
            name: "t".into(),
            kind: EntityKind::Table,
            comment: None,
            fields,
            primary_key: None,
            unique_keys: vec![],
            foreign_keys: vec![],
            checks: vec![Check {
                id: ids.next_id(),
                name: "t_c_check".into(),
                name_generated: false,
                expr: Expr::new("c > 0"),
                extensions: Extensions::default(),
            }],
            indexes: vec![index(ids, "t_a_idx", a), index(ids, "t_b_idx", b)],
            meta: Meta::default(),
            extensions: Extensions::default(),
        });
        p
    }

    fn index(ids: &mut SeqIdGen, name: &str, field: Id) -> Index {
        Index {
            id: ids.next_id(),
            name: name.into(),
            name_generated: false,
            unique: false,
            parts: vec![IndexPart::Field(field)],
            predicate: None,
            extensions: Extensions::default(),
        }
    }

    fn two() -> (Project, Project) {
        let mut ids = SeqIdGen::new();
        let a = project(&mut ids);
        let b = project(&mut ids);
        (a, b)
    }

    #[test]
    fn a_sensitive_mark_is_a_difference() {
        let (a, mut b) = two();
        b.entities[0].fields[1].sensitive = true;
        let d = compare(&a, &b);
        assert!(
            d.iter().any(|x| x.path.contains(".b.")
                && x.path.ends_with("sensitive")
                && x.left.is_none()
                && x.right.as_deref() == Some("true")),
            "{d:?}"
        );
    }

    #[test]
    fn equal_projects_with_different_ids_have_no_differences() {
        let (a, b) = two();
        assert_ne!(a.entities[0].id, b.entities[0].id);
        assert!(compare(&a, &b).is_empty());
    }

    #[test]
    fn missing_column_is_one_difference() {
        let (a, mut b) = two();
        b.entities[0].fields.remove(2);
        let d = compare(&a, &b);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].path, "public.t.columns.c");
        assert!(d[0].left.is_some() && d[0].right.is_none());
    }

    #[test]
    fn column_order_is_semantic() {
        let (a, mut b) = two();
        b.entities[0].fields.swap(0, 2);
        let d = compare(&a, &b);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].path, "public.t.columns");
        assert_eq!(d[0].left.as_deref(), Some("a, b, c"));
        assert_eq!(d[0].right.as_deref(), Some("c, b, a"));
    }

    #[test]
    fn different_default_is_reported_at_the_column() {
        let (mut a, mut b) = two();
        a.entities[0].fields[0].default = Some(Expr::new("1"));
        b.entities[0].fields[0].default = Some(Expr::new("2"));
        let d = compare(&a, &b);
        assert_eq!(
            d,
            [Difference {
                path: "public.t.columns.a.default".into(),
                left: Some("1".into()),
                right: Some("2".into()),
            }]
        );
        // Only the canonical form counts when present on both sides.
        a.entities[0].fields[0].default = Some(Expr {
            source: "1".into(),
            canonical: Some("2".into()),
        });
        assert!(compare(&a, &b).is_empty());
    }

    #[test]
    fn index_and_constraint_order_does_not_matter() {
        let (a, mut b) = two();
        b.entities[0].indexes.reverse();
        b.entities.reverse();
        b.types.reverse();
        assert!(compare(&a, &b).is_empty());
    }

    #[test]
    fn missing_constraint_is_one_difference() {
        let (a, mut b) = two();
        b.entities[0].checks.clear();
        let d = compare(&a, &b);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].path, "public.t.checks.t_c_check");
        assert_eq!(d[0].right, None);
    }

    #[test]
    fn index_definition_is_ignored_but_method_is_not() {
        let (mut a, mut b) = two();
        let ext = |definition: &str, method: &str| {
            let mut m = BTreeMap::new();
            m.insert(
                "postgres".to_owned(),
                Extension {
                    version: 1,
                    data: serde_json::json!({"definition": definition, "method": method}),
                },
            );
            Extensions(m)
        };
        a.entities[0].indexes[0].extensions = ext("CREATE INDEX x", "btree");
        b.entities[0].indexes[0].extensions = ext("CREATE INDEX y", "btree");
        assert!(compare(&a, &b).is_empty());
        b.entities[0].indexes[0].extensions = ext("CREATE INDEX y", "hash");
        let d = compare(&a, &b);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].path, "public.t.indexes.t_a_idx.ext.postgres.method");
    }

    #[test]
    fn generated_names_are_ignored_when_generated_on_both_sides() {
        let (mut a, mut b) = two();
        let fk = |ids: &mut SeqIdGen, p: &Project, name: &str| ForeignKey {
            meta: Default::default(),
            id: ids.next_id(),
            name: name.into(),
            name_generated: true,
            fields: vec![p.entities[0].fields[1].id],
            target_entity: p.entities[0].id,
            target_fields: vec![p.entities[0].fields[0].id],
            on_delete: RefAction::NoAction,
            on_update: RefAction::NoAction,
            extensions: Extensions::default(),
        };
        let mut ids = SeqIdGen::new();
        let fa = fk(&mut ids, &a, "t_b_fkey");
        let fb = fk(&mut ids, &b, "other_name");
        a.entities[0].foreign_keys.push(fa);
        b.entities[0].foreign_keys.push(fb);
        assert!(compare(&a, &b).is_empty());
        b.entities[0].foreign_keys[0].name_generated = false;
        assert_eq!(compare(&a, &b).len(), 2);
    }

    #[test]
    fn comments_are_compared() {
        let (a, mut b) = two();
        b.namespaces[0].comment = Some("x".into());
        let d = compare(&a, &b);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].path, "public.comment");
    }
}
