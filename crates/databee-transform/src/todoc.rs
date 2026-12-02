//! PostgreSQL to MongoDB. A table becomes a collection. Every relationship (foreign key) is
//! a decision (`relationship`): `embed` puts the rows of the child into the parent document
//! (an array, an object for a 1:1 relationship, an array of keys for a pure junction table),
//! `reference` keeps the child a collection that holds the key of the parent. MongoDB does not
//! enforce foreign keys: a reference is documented, never enforced. An open decision is a
//! `Manual` conversion with a recommendation from the access patterns of the domain overlay.

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{
    Dialect, Entity, EntityKind, Extensions, Field, ForeignKey, Id, Index, IndexPart, Key,
    LogicalType, Mapping, Meta, Project, Relationship, TypeKind,
};
use serde_json::{Map, Value, json};

use crate::ctx::{At, Ctx, derive_id, expr_text, ext_data, ext_of, id_map};
use crate::docdata::{DocField, DocumentAssembly, DocumentPlan, Embed, KeyCopy, Shape, Wrap};
use crate::recommend::{self, Pick, RelationFacts};
use crate::report::{self, Class, Report};
use crate::{DataPlan, Transformed};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Embed,
    Reference,
    /// No decision: the placeholder is a reference.
    Open,
    /// The decision cannot be carried out; the placeholder is a reference.
    Conflict,
}

struct Rel {
    child: usize,
    fk: usize,
    parent: usize,
    junction: bool,
    one_to_one: bool,
    mode: Mode,
    pick: Pick,
    /// Why a decision cannot be carried out.
    problem: Option<String>,
}

struct Conv<'a, 'b> {
    cx: &'b mut Ctx<'a>,
    src: &'a Project,
    tabs: Vec<&'a Entity>,
    rels: Vec<Rel>,
}

pub(crate) fn to_mongodb(source: &Project, mapping: &Mapping) -> Transformed {
    let mut sp = source.clone();
    sp.canonicalize();
    let src = &sp;
    let mut cx = Ctx::new(src, Dialect::Mongodb, mapping);

    let mut target = Project {
        format_version: src.format_version,
        name: format!("{}-mongodb", src.name),
        dialect: Dialect::Mongodb,
        extensions: Extensions::default(),
        namespaces: src.namespaces.clone(),
        entities: Vec::new(),
        types: Vec::new(),
        domains: src.domains.clone(),
        lint: src.lint.clone(),
    };
    for ns in &mut target.namespaces {
        ns.extensions = Extensions::default();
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
            format!("schema {} becomes a database of the same name", ns.name),
        );
    }
    let settings = ext_data(&src.extensions, src.dialect);
    if !settings.is_empty() {
        let at = At {
            object: src.name.clone(),
            file: Some("project.toml".into()),
            json_path: Some(format!("/extensions/{}", src.dialect)),
            id: None,
        };
        cx.note(
            report::DROPPED,
            Class::Equivalent,
            &at,
            format!(
                "source settings are not part of the target model: {}",
                settings.keys().cloned().collect::<Vec<_>>().join(", ")
            ),
        );
    }
    for t in src
        .types
        .iter()
        .filter(|t| matches!(t.kind, TypeKind::Domain { .. }))
    {
        let at = At {
            object: t.name.clone(),
            file: Some("schema/types.json".into()),
            json_path: None,
            id: Some(t.id),
        };
        cx.note(
            report::UNSUPPORTED,
            Class::Unsupported,
            &at,
            "domain types have no counterpart; columns of the domain use its base type",
        );
    }

    let tabs: Vec<&Entity> = src
        .entities
        .iter()
        .filter(|e| e.kind == EntityKind::Table)
        .collect();
    for e in src.entities.iter().filter(|e| e.kind != EntityKind::Table) {
        let at = cx.at_table(e);
        cx.note(
            report::UNSUPPORTED,
            Class::Unsupported,
            &at,
            "only tables have a counterpart in the target",
        );
    }
    let mut c = Conv {
        cx: &mut cx,
        src,
        tabs,
        rels: Vec::new(),
    };
    c.relationships();
    let (entities, plan) = c.collections();
    // An embedded table is no entity any more: its domain keeps the collection that holds it.
    let holder: BTreeMap<Id, Id> = (0..c.tabs.len())
        .map(|ti| {
            let mut top = ti;
            while let Some(r) = c.embedded_rel(top) {
                top = r.parent;
            }
            (c.tabs[ti].id, c.tabs[top].id)
        })
        .collect();
    if let Some(overlay) = &mut target.domains {
        for d in &mut overlay.domains {
            let mut ids: Vec<Id> = d
                .entities
                .iter()
                .map(|id| holder.get(id).copied().unwrap_or(*id))
                .collect();
            ids.sort();
            ids.dedup();
            d.entities = ids;
        }
    }
    target.entities = entities;
    cx.unused_mapping();
    target.canonicalize();

    let report = Report::new(Dialect::Postgres, Dialect::Mongodb, cx.out);
    let data = DataPlan {
        columns: cx.rules,
        sequences: cx.sequences,
        documents: DocumentPlan {
            to_rows: Vec::new(),
            to_documents: plan,
        },
        id_map: id_map(&sp, &target),
    };
    Transformed {
        project: target,
        report,
        data,
    }
}

fn names(e: &Entity, ids: &[Id]) -> Vec<String> {
    ids.iter()
        .filter_map(|id| e.fields.iter().find(|f| f.id == *id))
        .map(|f| f.name.clone())
        .collect()
}

fn same_set(a: &[Id], b: &[Id]) -> bool {
    a.len() == b.len() && a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

/// A table that only holds the keys of two other tables.
fn is_junction(e: &Entity) -> bool {
    if e.foreign_keys.len() != 2 {
        return false;
    }
    let fk_cols: BTreeSet<Id> = e
        .foreign_keys
        .iter()
        .flat_map(|k| k.fields.iter().copied())
        .collect();
    fk_cols.len() == e.fields.len()
        && e.fields.iter().all(|f| fk_cols.contains(&f.id))
        && e.primary_key.as_ref().is_some_and(|pk| {
            same_set(
                &pk.fields,
                &e.fields.iter().map(|f| f.id).collect::<Vec<_>>(),
            )
        })
}

fn unique_on(e: &Entity, cols: &[Id]) -> bool {
    e.primary_key
        .as_ref()
        .is_some_and(|k| same_set(&k.fields, cols))
        || e.unique_keys.iter().any(|k| same_set(&k.fields, cols))
}

fn bson_ext(name: &str) -> Extensions {
    let mut m = Map::new();
    m.insert("bson_type".into(), json!(name));
    ext_of(Dialect::Mongodb, m)
}

struct Mapped {
    ty: LogicalType,
    bson: Option<String>,
    class: Class,
    code: &'static str,
    msg: String,
    decision: Option<&'static str>,
    options: Vec<&'static str>,
    enum_values: Option<Vec<String>>,
}

fn simple(ty: LogicalType, class: Class, msg: &str) -> Mapped {
    Mapped {
        ty,
        bson: None,
        class,
        code: report::TYPE,
        msg: msg.to_owned(),
        decision: None,
        options: Vec::new(),
        enum_values: None,
    }
}

/// A BSON type name to the logical type of the model.
fn bson_logical(name: &str) -> LogicalType {
    use databee_model::IntBits;
    match name {
        "string" => LogicalType::Text { max_len: None },
        "int" => LogicalType::Int { bits: IntBits::B32 },
        "long" => LogicalType::Int { bits: IntBits::B64 },
        "double" => LogicalType::Float { bits: 64 },
        "bool" => LogicalType::Bool,
        "date" => LogicalType::Timestamp { tz: true },
        "uuid" => LogicalType::Uuid,
        "binData" => LogicalType::Bytes,
        "object" => LogicalType::Object,
        _ => LogicalType::Native,
    }
}

impl<'a> Conv<'a, '_> {
    fn ns(&self, e: &Entity) -> &'a str {
        self.cx.ns_name(e.namespace)
    }

    fn tab_index(&self, id: Id) -> Option<usize> {
        self.tabs.iter().position(|e| e.id == id)
    }

    /// Decides every relationship and finds the ones that cannot be carried out.
    fn relationships(&mut self) {
        let mut raw: Vec<Rel> = Vec::new();
        for (ci, e) in self.tabs.iter().enumerate() {
            let mut fks: Vec<(usize, &ForeignKey)> = e.foreign_keys.iter().enumerate().collect();
            fks.sort_by(|a, b| a.1.name.cmp(&b.1.name));
            for (i, fk) in fks {
                let Some(pi) = self.tab_index(fk.target_entity) else {
                    continue;
                };
                let parent = self.tabs[pi];
                let tags = recommend::access_tags(self.src, &[e.id, parent.id]);
                let dependents = self
                    .tabs
                    .iter()
                    .flat_map(|t| t.foreign_keys.iter())
                    .filter(|k| k.target_entity == e.id)
                    .count();
                let junction = is_junction(e);
                let facts = RelationFacts {
                    child: e.name.clone(),
                    parent: parent.name.clone(),
                    one_to_one: unique_on(e, &fk.fields),
                    dependents,
                    parents: if junction {
                        1
                    } else {
                        e.foreign_keys
                            .iter()
                            .map(|k| k.target_entity)
                            .collect::<BTreeSet<_>>()
                            .len()
                    },
                    identifying: e
                        .primary_key
                        .as_ref()
                        .is_some_and(|pk| fk.fields.iter().all(|c| pk.fields.contains(c))),
                    children_per_parent: None,
                    tags,
                };
                let pick = if junction {
                    let mut p = recommend::relationship(&facts);
                    p.reason = format!(
                        "{} only joins {} and its other side; {}",
                        e.name, parent.name, p.reason
                    );
                    p
                } else {
                    recommend::relationship(&facts)
                };
                let first = names(e, &fk.fields).first().cloned().unwrap_or_default();
                let ns = self.ns(e);
                let mode = match self.cx.decide(ns, &e.name, &first, |d| d.relationship) {
                    Some(Relationship::Embed) => Mode::Embed,
                    Some(Relationship::Reference) => Mode::Reference,
                    None => Mode::Open,
                };
                raw.push(Rel {
                    child: ci,
                    fk: i,
                    parent: pi,
                    junction,
                    one_to_one: facts.one_to_one,
                    mode,
                    pick,
                    problem: None,
                });
            }
        }
        // Embedding needs a tree: one parent per child, no cycles, no self reference.
        let mut embedded_in: BTreeMap<usize, usize> = BTreeMap::new();
        for r in &mut raw {
            if r.mode != Mode::Embed {
                continue;
            }
            let problem = if r.child == r.parent {
                Some("a table cannot be embedded in itself".to_owned())
            } else if let Some(other) = embedded_in.get(&r.child) {
                Some(format!(
                    "{} is already embedded in {}; a table can be embedded in one parent only",
                    self.tabs[r.child].name, self.tabs[*other].name
                ))
            } else {
                let mut up = r.parent;
                let mut cycle = false;
                while let Some(next) = embedded_in.get(&up) {
                    if *next == r.child {
                        cycle = true;
                        break;
                    }
                    up = *next;
                }
                cycle.then(|| {
                    format!(
                        "{} is embedded (directly or not) in {}; embedding it there would make a cycle",
                        self.tabs[r.parent].name, self.tabs[r.child].name
                    )
                })
            };
            match problem {
                Some(p) => {
                    r.mode = Mode::Conflict;
                    r.problem = Some(p);
                }
                None => {
                    embedded_in.insert(r.child, r.parent);
                }
            }
        }
        self.rels = raw;
    }

    fn embedded_rel(&self, child: usize) -> Option<&Rel> {
        self.rels
            .iter()
            .find(|r| r.child == child && r.mode == Mode::Embed)
    }

    fn children_of(&self, parent: usize) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .rels
            .iter()
            .enumerate()
            .filter(|(_, r)| r.parent == parent && r.mode == Mode::Embed)
            .map(|(i, _)| i)
            .collect();
        v.sort_by(|a, b| {
            let (ra, rb) = (&self.rels[*a], &self.rels[*b]);
            self.tabs[ra.child].name.cmp(&self.tabs[rb.child].name)
        });
        v
    }

    fn map_type(&mut self, e: &Entity, f: &Field, ty: &LogicalType, path: &str) -> Mapped {
        use databee_model::IntBits;
        let pg = ext_data(&f.extensions, Dialect::Postgres);
        let pg_type = pg
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match ty {
            LogicalType::Bool => simple(LogicalType::Bool, Class::Exact, "boolean becomes bool"),
            LogicalType::Int { bits } => match bits {
                IntBits::B16 => simple(
                    LogicalType::Int { bits: IntBits::B32 },
                    Class::Equivalent,
                    "smallint becomes int; BSON has no 16-bit integer",
                ),
                IntBits::B32 => simple(ty.clone(), Class::Exact, "integer becomes int"),
                IntBits::B64 => simple(ty.clone(), Class::Exact, "bigint becomes long"),
            },
            LogicalType::Decimal { .. } => {
                let mut m = simple(
                    LogicalType::Native,
                    Class::Equivalent,
                    "numeric becomes Decimal128 (34 significant digits; the declared precision and scale are not enforced)",
                );
                m.bson = Some("decimal".into());
                m
            }
            LogicalType::Float { bits } => simple(
                LogicalType::Float { bits: 64 },
                if *bits == 64 {
                    Class::Exact
                } else {
                    Class::Equivalent
                },
                if *bits == 64 {
                    "double precision becomes double"
                } else {
                    "real becomes double (widened)"
                },
            ),
            LogicalType::Text { max_len } => {
                if pg_type == "citext" {
                    simple(
                        LogicalType::Text { max_len: None },
                        Class::Lossy,
                        "citext becomes string; MongoDB compares case-sensitively unless a collation says otherwise",
                    )
                } else {
                    simple(
                        LogicalType::Text { max_len: *max_len },
                        if max_len.is_some() {
                            Class::Equivalent
                        } else {
                            Class::Exact
                        },
                        if max_len.is_some() {
                            "varchar(n) becomes string with maxLength in the validator"
                        } else {
                            "text becomes string"
                        },
                    )
                }
            }
            LogicalType::Bytes => simple(LogicalType::Bytes, Class::Exact, "bytea becomes binData"),
            LogicalType::Uuid => simple(
                LogicalType::Uuid,
                Class::Exact,
                "uuid becomes binData subtype 4",
            ),
            LogicalType::Date => simple(
                LogicalType::Timestamp { tz: true },
                Class::Lossy,
                "date becomes a BSON date (midnight UTC); the value no longer says that only the day counts",
            ),
            LogicalType::Time { .. } => simple(
                LogicalType::Text { max_len: None },
                Class::Lossy,
                "time has no BSON type; it becomes the string `HH:MM:SS`",
            ),
            LogicalType::Timestamp { tz } => simple(
                LogicalType::Timestamp { tz: true },
                if *tz { Class::Equivalent } else { Class::Lossy },
                if *tz {
                    "timestamptz becomes date (UTC milliseconds)"
                } else {
                    "timestamp without time zone becomes date; the value is taken as UTC"
                },
            ),
            LogicalType::Interval => simple(
                LogicalType::Text { max_len: None },
                Class::Lossy,
                "interval has no BSON type; it becomes the ISO 8601 duration string",
            ),
            LogicalType::Json => simple(
                LogicalType::Json,
                Class::Equivalent,
                "jsonb becomes an embedded document of any shape (no declared fields)",
            ),
            LogicalType::Array { item } => {
                let inner = self.map_type(e, f, item, path);
                let mut m = simple(
                    LogicalType::Array {
                        item: Box::new(inner.ty.clone()),
                    },
                    if inner.class == Class::Exact {
                        Class::Equivalent
                    } else {
                        inner.class
                    },
                    "array becomes an array",
                );
                m.bson = inner.bson.map(|b| format!("array<{b}>"));
                m
            }
            LogicalType::Enum { type_id } => {
                let values = self
                    .src
                    .types
                    .iter()
                    .find(|t| t.id == *type_id)
                    .and_then(|t| match &t.kind {
                        TypeKind::Enum { values } => Some(values.clone()),
                        TypeKind::Domain { .. } => None,
                    })
                    .unwrap_or_default();
                let mut m = simple(
                    LogicalType::Text { max_len: None },
                    Class::Equivalent,
                    "enum becomes string with the values as `enum` in the validator",
                );
                m.enum_values = Some(values);
                m
            }
            LogicalType::Object | LogicalType::Union { .. } | LogicalType::Native => {
                let ns = self.ns(e);
                let what = if pg_type.is_empty() {
                    "type".to_owned()
                } else {
                    pg_type
                };
                match self.cx.decide(ns, &e.name, path, |d| d.target_type.clone()) {
                    Some(name) => {
                        let mut m = simple(
                            bson_logical(&name),
                            Class::Equivalent,
                            &format!("{what} becomes {name} as the mapping says"),
                        );
                        m.bson = Some(name);
                        m.decision = Some("target_type");
                        m
                    }
                    None => {
                        let mut m = simple(
                            LogicalType::Text { max_len: None },
                            Class::Manual,
                            &format!(
                                "{what} has no known BSON counterpart; string is the placeholder"
                            ),
                        );
                        m.decision = Some("target_type");
                        m.options = vec!["a BSON type name, e.g. string, decimal, objectId, date"];
                        m
                    }
                }
            }
        }
    }

    /// The field of a column; notes the conversion.
    fn column(&mut self, ti: usize, fi: usize, name: Option<&str>) -> Field {
        let e = self.tabs[ti];
        let f = &e.fields[fi];
        let at = self.cx.at_field(e, fi);
        let m = self.map_type(e, f, &f.ty, &f.name);
        let mut notes: Vec<String> = Vec::new();
        let mut class = m.class;
        let pg = ext_data(&f.extensions, Dialect::Postgres);
        if pg.contains_key("identity") || pg.contains_key("sequence") {
            notes.push(
                "auto-numbering is not carried: MongoDB has no identity or sequence, new documents need their own key".to_owned(),
            );
            if class == Class::Exact || class == Class::Equivalent {
                class = Class::Lossy;
            }
        }
        if let Some(d) = &f.default {
            notes.push(format!(
                "default {} is not carried: documents have no defaults, the application supplies the value",
                expr_text(d)
            ));
            if class == Class::Exact || class == Class::Equivalent {
                class = Class::Lossy;
            }
        }
        if pg.contains_key("generated") {
            notes.push(
                "a generated column becomes a plain field that the application fills".to_owned(),
            );
            class = Class::Lossy;
        }
        let message = if notes.is_empty() {
            m.msg.clone()
        } else {
            format!("{}; {}", m.msg, notes.join("; "))
        };
        let c = self.cx.note(m.code, class, &at, message);
        c.decision = m.decision;
        c.options = m.options.clone();

        let mut ext = Map::new();
        if let Some(b) = &m.bson {
            ext.insert("bson_type".into(), json!(b));
        }
        if let Some(values) = &m.enum_values {
            ext.insert("enum".into(), json!(values));
            ext.insert("bson_type".into(), json!("string"));
        }
        Field {
            id: f.id,
            name: name.unwrap_or(&f.name).to_owned(),
            ty: m.ty,
            nullable: f.nullable,
            optional: false,
            sensitive: false,
            default: None,
            comment: f.comment.clone(),
            children: Vec::new(),
            meta: Meta::default(),
            extensions: ext_of(Dialect::Mongodb, ext),
        }
    }

    fn wrap_of(f: &Field) -> Wrap {
        match &f.ty {
            LogicalType::Timestamp { .. } => Wrap::Date,
            LogicalType::Json => Wrap::Json,
            LogicalType::Int { bits } if u8::from(*bits) == 64 => Wrap::Long,
            LogicalType::Float { .. } => Wrap::Double,
            LogicalType::Native
                if ext_data(&f.extensions, Dialect::Mongodb)
                    .get("bson_type")
                    .and_then(Value::as_str)
                    == Some("decimal") =>
            {
                Wrap::Decimal
            }
            _ => Wrap::AsIs,
        }
    }

    fn doc_fields(fields: &[(&Field, String)]) -> Vec<DocField> {
        fields
            .iter()
            .map(|(f, column)| DocField {
                field: f.name.clone(),
                column: column.clone(),
                wrap: Self::wrap_of(f),
                omit_null: false,
            })
            .collect()
    }

    /// The fields of table `ti` without the columns of the key that embeds it; with its own
    /// embedded children. Also builds the data rules of its children.
    fn body(
        &mut self,
        ti: usize,
        skip: &[Id],
        out_fields: &mut Vec<(Field, String)>,
    ) -> Vec<Embed> {
        let e = self.tabs[ti];
        let mut embeds = Vec::new();
        for (fi, f) in e.fields.iter().enumerate() {
            if skip.contains(&f.id) {
                continue;
            }
            let field = self.column(ti, fi, None);
            out_fields.push((field, f.name.clone()));
        }
        for ri in self.children_of(ti) {
            let (child, fk_i, junction, one_to_one) = {
                let r = &self.rels[ri];
                (r.child, r.fk, r.junction, r.one_to_one)
            };
            let ce = self.tabs[child];
            let fk = &ce.foreign_keys[fk_i];
            let taken: BTreeSet<String> = out_fields.iter().map(|(f, _)| f.name.clone()).collect();
            let group_by: Vec<KeyCopy> = fk
                .fields
                .iter()
                .zip(&fk.target_fields)
                .map(|(c, p)| KeyCopy {
                    column: names(ce, &[*c]).remove(0),
                    parent_column: names(e, &[*p]).remove(0),
                })
                .collect();
            let field_id = derive_id(fk.id, "embedded");
            if junction {
                let other = ce
                    .foreign_keys
                    .iter()
                    .find(|k| k.id != fk.id)
                    .expect("junction has two keys");
                let other_col = other.fields[0];
                let col = ce
                    .fields
                    .iter()
                    .find(|f| f.id == other_col)
                    .expect("column");
                let other_name = self
                    .tabs
                    .iter()
                    .find(|t| t.id == other.target_entity)
                    .map_or(ce.name.clone(), |t| t.name.clone());
                let mut name = format!("{other_name}_ids");
                let mut n = 2;
                while taken.contains(&name) {
                    name = format!("{other_name}_ids_{n}");
                    n += 1;
                }
                let m = self.map_type(ce, col, &col.ty, &col.name);
                let item_bson = m.bson.clone();
                let item_ty = m.ty.clone();
                let mut ext = Map::new();
                if let Some(b) = &item_bson {
                    ext.insert("bson_type".into(), json!(format!("array<{b}>")));
                }
                let field = Field {
                    id: field_id,
                    name: name.clone(),
                    ty: LogicalType::Array {
                        item: Box::new(m.ty),
                    },
                    nullable: false,
                    optional: false,
                    sensitive: false,
                    default: None,
                    comment: None,
                    children: Vec::new(),
                    meta: Meta::default(),
                    extensions: ext_of(Dialect::Mongodb, ext),
                };
                embeds.push(Embed {
                    table: self.qual(ce),
                    field: name,
                    shape: Shape::Array,
                    group_by,
                    order_by: names(ce, &[other_col]),
                    values_of: Some(col.name.clone()),
                    values_wrap: Self::wrap_of(&Field {
                        id: col.id,
                        name: String::new(),
                        ty: item_ty.clone(),
                        nullable: false,
                        optional: false,
                        sensitive: false,
                        default: None,
                        comment: None,
                        children: Vec::new(),
                        meta: Meta::default(),
                        extensions: Extensions::default(),
                    }),
                    fields: Vec::new(),
                    embeds: Vec::new(),
                });
                out_fields.push((field, String::new()));
                continue;
            }
            let mut name = ce.name.clone();
            let mut n = 2;
            while taken.contains(&name) {
                name = format!("{}_{n}", ce.name);
                n += 1;
            }
            let mut inner: Vec<(Field, String)> = Vec::new();
            let nested = self.body(child, &fk.fields, &mut inner);
            let order_by = ce
                .primary_key
                .as_ref()
                .map(|pk| {
                    names(
                        ce,
                        &pk.fields
                            .iter()
                            .copied()
                            .filter(|id| !fk.fields.contains(id))
                            .collect::<Vec<_>>(),
                    )
                })
                .unwrap_or_default();
            let fields = Self::doc_fields(
                &inner
                    .iter()
                    .filter(|(_, c)| !c.is_empty())
                    .map(|(f, c)| (f, c.clone()))
                    .collect::<Vec<_>>(),
            );
            let array = !one_to_one;
            let field = Field {
                id: field_id,
                name: name.clone(),
                ty: if array {
                    LogicalType::Array {
                        item: Box::new(LogicalType::Object),
                    }
                } else {
                    LogicalType::Object
                },
                nullable: false,
                optional: !array,
                sensitive: false,
                default: None,
                comment: ce.comment.clone(),
                children: inner.into_iter().map(|(f, _)| f).collect(),
                meta: Meta::default(),
                extensions: ext_of(Dialect::Mongodb, {
                    let mut m = Map::new();
                    m.insert(
                        "bson_type".into(),
                        json!(if array { "array<object>" } else { "object" }),
                    );
                    m
                }),
            };
            embeds.push(Embed {
                table: self.qual(ce),
                field: name,
                shape: if array { Shape::Array } else { Shape::Object },
                group_by,
                order_by,
                values_of: None,
                values_wrap: Wrap::AsIs,
                fields,
                embeds: nested,
            });
            out_fields.push((field, String::new()));
        }
        embeds
    }

    fn qual(&self, e: &Entity) -> String {
        format!("{}.{}", self.ns(e), e.name)
    }

    /// Notes one conversion per relationship.
    fn explain(&mut self, ri: usize) {
        let (child, fk_i, parent, junction, one_to_one, mode) = {
            let r = &self.rels[ri];
            (r.child, r.fk, r.parent, r.junction, r.one_to_one, r.mode)
        };
        let ce = self.tabs[child];
        let pe = self.tabs[parent];
        let fk = &ce.foreign_keys[fk_i];
        let mut at = self.cx.at_foreign_key(ce, fk_i);
        at.object = format!(
            "{}.{} -> {}",
            self.qual(ce),
            names(ce, &fk.fields).join("+"),
            self.qual(pe)
        );
        let cols = names(ce, &fk.fields).join(", ");
        let pick = self.rels[ri].pick.clone();
        let problem = self.rels[ri].problem.clone();
        let kind = if junction {
            "n:m (junction table)"
        } else if one_to_one {
            "1:1"
        } else {
            "1:n"
        };
        let (class, msg, decision, options): (
            Class,
            String,
            Option<&'static str>,
            Vec<&'static str>,
        ) = match mode {
            Mode::Embed => {
                let how = if junction {
                    let other = ce
                        .foreign_keys
                        .iter()
                        .find(|k| k.id != fk.id)
                        .and_then(|k| self.tabs.iter().find(|t| t.id == k.target_entity))
                        .map_or(ce.name.clone(), |t| t.name.clone());
                    format!(
                        "the junction table {} collapses into the array of keys `{other}_ids` in {}; the other side stays a collection",
                        ce.name, pe.name
                    )
                } else if one_to_one {
                    format!(
                        "{} is embedded in {} as an object `{}` (the key columns {cols} fall away)",
                        ce.name, pe.name, ce.name
                    )
                } else {
                    format!(
                        "{} is embedded in {} as the array `{}` (the key columns {cols} fall away)",
                        ce.name, pe.name, ce.name
                    )
                };
                (
                    if junction {
                        Class::Lossy
                    } else {
                        Class::Equivalent
                    },
                    format!(
                        "{kind}: {how}. Document size: the {} document grows with {} (BSON limit 16 MB per document). Write paths: every write to {} goes through the {} document (`$push`, `$pull`, positional `$set`), {} cannot be read or indexed on its own without `$unwind`, and {}",
                        pe.name,
                        if one_to_one {
                            "its one row"
                        } else {
                            "every row"
                        },
                        ce.name,
                        pe.name,
                        ce.name,
                        if junction {
                            "the keys are not checked against the other side (no foreign key)"
                        } else if one_to_one {
                            "the object exists only with its parent"
                        } else {
                            "uniqueness holds across documents only, not between the elements of one array"
                        }
                    ),
                    Some("relationship"),
                    vec![],
                )
            }
            Mode::Reference => (
                Class::Lossy,
                format!(
                    "{kind}: {}; MongoDB enforces no foreign keys (no check on insert, no cascade on delete or update, `$lookup` for joins)",
                    match self
                        .embedded_rel(child)
                        .map(|r| self.tabs[r.parent].name.clone())
                    {
                        Some(host) if junction => format!(
                            "the keys in `{}_ids` of {host} refer to {}",
                            pe.name, pe.name
                        ),
                        Some(host) => format!(
                            "{}, embedded in {host}, keeps {cols} as a reference to {}",
                            ce.name, pe.name
                        ),
                        None => format!(
                            "{} stays a collection and keeps {cols} as a reference to {}",
                            ce.name, pe.name
                        ),
                    }
                ),
                Some("relationship"),
                vec![],
            ),
            Mode::Open => (
                Class::Manual,
                format!(
                    "{kind}: {} to {} needs a decision; reference is the placeholder (the child stays a collection)",
                    ce.name, pe.name
                ),
                Some("relationship"),
                vec!["embed", "reference"],
            ),
            Mode::Conflict => (
                Class::Manual,
                format!(
                    "{kind}: embed cannot be carried out: {}; reference is the placeholder",
                    problem.unwrap_or_default()
                ),
                Some("relationship"),
                vec!["reference"],
            ),
        };
        let c = self.cx.note(report::RELATIONSHIP, class, &at, msg);
        c.decision = decision;
        c.options = options;
        c.recommendation = Some(pick.text());
    }

    fn collections(&mut self) -> (Vec<Entity>, Vec<DocumentAssembly>) {
        for ri in 0..self.rels.len() {
            self.explain(ri);
        }
        let mut out = Vec::new();
        let mut plans = Vec::new();
        let embedded_tables: BTreeSet<usize> = self
            .rels
            .iter()
            .filter(|r| r.mode == Mode::Embed)
            .map(|r| r.child)
            .collect();
        // Every table that ends up inside another one: the root that holds it.
        let mut root_of: BTreeMap<usize, usize> = BTreeMap::new();
        for ti in 0..self.tabs.len() {
            let mut top = ti;
            while let Some(r) = self.embedded_rel(top) {
                top = r.parent;
            }
            root_of.insert(ti, top);
        }
        for ti in 0..self.tabs.len() {
            if embedded_tables.contains(&ti) {
                continue;
            }
            let (entity, plan) = self.collection(ti, &root_of, &embedded_tables);
            out.push(entity);
            plans.push(plan);
        }
        (out, plans)
    }

    fn collection(
        &mut self,
        ti: usize,
        root_of: &BTreeMap<usize, usize>,
        embedded_tables: &BTreeSet<usize>,
    ) -> (Entity, DocumentAssembly) {
        let e = self.tabs[ti];
        let at = self.cx.at_table(e);
        let pk_cols: Vec<Id> = e
            .primary_key
            .as_ref()
            .map(|k| k.fields.clone())
            .unwrap_or_default();
        let mut collected: Vec<(Field, String)> = Vec::new();
        let embeds = self.body(ti, &[], &mut collected);

        // The key.
        let mut id_source: Option<String> = None;
        let single_pk = pk_cols.len() == 1;
        let mut extra_unique: Option<Index> = None;
        let mut fields: Vec<Field> = Vec::new();
        let id_field: Field;
        if single_pk {
            let pos = collected
                .iter()
                .position(|(f, _)| f.id == pk_cols[0])
                .expect("primary key column");
            let (mut f, column) = collected.remove(pos);
            let old = f.name.clone();
            f.name = "_id".into();
            id_source = Some(column);
            self.cx.note(
                report::DOCUMENT_KEY,
                Class::Equivalent,
                &at,
                format!("primary key column {old} becomes the document key _id (MongoDB indexes _id and requires it to be unique)"),
            );
            id_field = f;
        } else {
            let (msg, class) = if pk_cols.is_empty() {
                (
                    "the table has no primary key: documents get a generated ObjectId as _id"
                        .to_owned(),
                    Class::Lossy,
                )
            } else {
                (
                    format!(
                        "the primary key ({}) has several columns: documents get a generated ObjectId as _id and the key becomes a unique index",
                        names(e, &pk_cols).join(", ")
                    ),
                    Class::Lossy,
                )
            };
            self.cx.note(report::DOCUMENT_KEY, class, &at, msg);
            id_field = Field {
                id: derive_id(e.id, "_id"),
                name: "_id".into(),
                ty: LogicalType::Native,
                nullable: false,
                optional: false,
                sensitive: false,
                default: None,
                comment: None,
                children: Vec::new(),
                meta: Meta::default(),
                extensions: bson_ext("objectId"),
            };
            if !pk_cols.is_empty() {
                extra_unique = Some(Index {
                    id: derive_id(e.id, "pk-index"),
                    name: format!("{}_pk", e.name),
                    name_generated: false,
                    unique: true,
                    parts: pk_cols.iter().map(|id| IndexPart::Field(*id)).collect(),
                    predicate: None,
                    extensions: Extensions::default(),
                });
            }
        }
        fields.push(id_field);
        let plan_fields: Vec<(Field, String)> = collected.clone();
        fields.extend(collected.into_iter().map(|(f, _)| f));

        // The collection: references, unique keys, checks, indexes.
        let mut entity = Entity {
            id: e.id,
            namespace: e.namespace,
            name: e.name.clone(),
            kind: EntityKind::Collection,
            comment: e.comment.clone(),
            fields,
            primary_key: Some(Key {
                id: e
                    .primary_key
                    .as_ref()
                    .map_or_else(|| derive_id(e.id, "pk"), |k| k.id),
                name: None,
                name_generated: false,
                fields: Vec::new(),
                extensions: Extensions::default(),
            }),
            unique_keys: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            indexes: Vec::new(),
            meta: Meta::default(),
            extensions: ext_of(Dialect::Mongodb, {
                let mut m = Map::new();
                m.insert("collection_type".into(), json!("collection"));
                m
            }),
        };
        entity.primary_key.as_mut().expect("key").fields = vec![entity.fields[0].id];

        let group: Vec<usize> = (0..self.tabs.len())
            .filter(|t| root_of.get(t) == Some(&ti))
            .collect();
        let paths = field_paths(&entity.fields);
        for gi in &group {
            self.constraints(*gi, ti, &mut entity, &paths, embedded_tables, root_of);
        }
        if let Some(ix) = extra_unique {
            let at = self.cx.at_table(e);
            self.cx.note(
                report::INDEX,
                Class::Equivalent,
                &at,
                format!("the primary key becomes the unique index {}", ix.name),
            );
            entity.indexes.push(ix);
        }
        for ix in &mut entity.indexes {
            let keys = index_keys(ix, &paths);
            let mut m = Map::new();
            m.insert("kind".into(), json!("standard"));
            m.insert("keys".into(), json!(keys));
            // Directions of descending parts come from the source index.
            ix.extensions = merge_ext(&ix.extensions, m);
        }

        let mut doc_fields = vec![];
        if let Some(c) = id_source {
            doc_fields.push(DocField {
                field: "_id".into(),
                column: c,
                wrap: Self::wrap_of(&entity.fields[0]),
                omit_null: false,
            });
        }
        doc_fields.extend(Self::doc_fields(
            &plan_fields
                .iter()
                .filter(|(_, c)| !c.is_empty())
                .map(|(f, c)| (f, c.clone()))
                .collect::<Vec<_>>(),
        ));
        let plan = DocumentAssembly {
            collection: self.qual(e),
            table: self.qual(e),
            fields: doc_fields,
            embeds,
        };
        (entity, plan)
    }

    /// Unique keys, checks, references and indexes of table `gi`, which lives in the collection
    /// of `root`.
    fn constraints(
        &mut self,
        gi: usize,
        root: usize,
        entity: &mut Entity,
        paths: &BTreeMap<Id, String>,
        embedded_tables: &BTreeSet<usize>,
        _root_of: &BTreeMap<usize, usize>,
    ) {
        let e = self.tabs[gi];
        let embedded = gi != root;
        let field_exists = |entity: &Entity, id: Id| {
            paths.contains_key(&id) || entity.fields.iter().any(|f| f.id == id)
        };
        for (i, k) in e.unique_keys.iter().enumerate() {
            let at = self.cx.at_unique(e, i);
            if !k.fields.iter().all(|id| field_exists(entity, *id)) {
                self.cx.note(
                    report::INDEX,
                    Class::Lossy,
                    &at,
                    "unique key is not carried: its columns are not fields of the document",
                );
                continue;
            }
            let name = match (&k.name, k.name_generated) {
                (Some(n), false) => n.clone(),
                _ => format!("{}_{}_key", e.name, names(e, &k.fields).join("_")),
            };
            let mut msg = "unique key becomes a unique index".to_owned();
            let mut class = Class::Equivalent;
            if embedded {
                class = Class::Lossy;
                msg.push_str("; the rows are embedded, so MongoDB only checks uniqueness across documents, not between the elements of one array");
            }
            self.cx.note(report::INDEX, class, &at, msg);
            entity.indexes.push(Index {
                id: k.id,
                name,
                name_generated: false,
                unique: true,
                parts: k.fields.iter().map(|id| IndexPart::Field(*id)).collect(),
                predicate: None,
                extensions: Extensions::default(),
            });
        }
        for (i, c) in e.checks.iter().enumerate() {
            let at = self.cx.at_check(e, i);
            let n = self.cx.note(
                report::CHECK,
                Class::Lossy,
                &at,
                "check constraint is not carried: a MongoDB validator could express it with $expr, the transformation does not translate SQL",
            );
            n.original = Some(expr_text(&c.expr).to_owned());
        }
        for (i, fk) in e.foreign_keys.iter().enumerate() {
            let Some(pi) = self.tab_index(fk.target_entity) else {
                continue;
            };
            let Some(r) = self.rels.iter().find(|r| r.child == gi && r.fk == i) else {
                continue;
            };
            if r.mode == Mode::Embed {
                continue;
            }
            let at = self.cx.at_foreign_key(e, i);
            if embedded_tables.contains(&pi) {
                self.cx.note(
                    report::FOREIGN_KEY,
                    Class::Lossy,
                    &at,
                    format!(
                        "{} is embedded in another collection: the field keeps the key value but there is no collection to refer to",
                        self.tabs[pi].name
                    ),
                );
                continue;
            }
            if !fk.fields.iter().all(|id| field_exists(entity, *id)) {
                continue;
            }
            entity.foreign_keys.push(ForeignKey {
                id: fk.id,
                name: fk.name.clone(),
                name_generated: fk.name_generated,
                fields: fk.fields.clone(),
                target_entity: fk.target_entity,
                target_fields: fk.target_fields.clone(),
                on_delete: databee_model::RefAction::NoAction,
                on_update: databee_model::RefAction::NoAction,
                meta: Meta::default(),
                extensions: Extensions::default(),
            });
        }
        for (i, ix) in e.indexes.iter().enumerate() {
            let at = self.cx.at_index(e, i);
            let x = ext_data(&ix.extensions, Dialect::Postgres);
            let method = x
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("btree")
                .to_owned();
            if ix.parts.iter().any(|p| matches!(p, IndexPart::Expr(_))) {
                self.cx.note(
                    report::INDEX,
                    Class::Unsupported,
                    &at,
                    "index with an expression is not created: MongoDB indexes fields, not expressions",
                );
                continue;
            }
            if !ix
                .parts
                .iter()
                .all(|p| matches!(p, IndexPart::Field(id) if field_exists(entity, *id)))
            {
                self.cx.note(
                    report::INDEX,
                    Class::Lossy,
                    &at,
                    "index is not created: a column of it is not a field of the document (it fell away with an embedded key)",
                );
                continue;
            }
            if method != "btree" && method != "hash" {
                self.cx.note(
                    report::INDEX,
                    Class::Unsupported,
                    &at,
                    format!("{method} index has no counterpart; it is not created"),
                );
                continue;
            }
            let mut out = Index {
                id: ix.id,
                name: ix.name.clone(),
                name_generated: false,
                unique: ix.unique,
                parts: ix.parts.clone(),
                predicate: None,
                extensions: Extensions::default(),
            };
            let mut notes = Vec::new();
            let mut class = Class::Equivalent;
            if embedded {
                class = Class::Lossy;
                notes.push("the index covers the rows embedded in the parent document (a multikey index over the array); uniqueness holds across documents only".to_owned());
            }
            if let Some(p) = &ix.predicate {
                let pat = at.aspect("predicate");
                match self.cx.expression_decision(&pat) {
                    Some(d) if d.translate.is_some() => {
                        out.predicate = d.translate.as_deref().map(databee_model::Expr::new);
                        notes.push(
                            "the predicate becomes the partialFilterExpression the mapping gives"
                                .to_owned(),
                        );
                    }
                    Some(d) if d.drop => {
                        class = Class::Lossy;
                        notes.push("the predicate is left out as the mapping says; the index covers every document".to_owned());
                    }
                    _ => {
                        let n = self.cx.note(
                            report::EXPRESSION,
                            Class::Manual,
                            &pat,
                            "the SQL predicate of the index cannot be translated into a partialFilterExpression; the index is left out until the mapping gives it as JSON",
                        );
                        n.original = Some(expr_text(p).to_owned());
                        n.decision = Some("expressions");
                        continue;
                    }
                }
            }
            let mut m = Map::new();
            let desc: Vec<bool> = x
                .get("parts")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|p| p.get("desc").and_then(Value::as_bool) == Some(true))
                        .collect()
                })
                .unwrap_or_default();
            if method == "hash" {
                m.insert("kind".into(), json!("hashed"));
            }
            if !desc.is_empty() {
                m.insert("desc".into(), json!(desc));
            }
            out.extensions = ext_of(Dialect::Mongodb, m);
            if !notes.is_empty() || class != Class::Equivalent {
                self.cx.note(report::INDEX, class, &at, notes.join("; "));
            }
            entity.indexes.push(out);
        }
    }
}

fn merge_ext(base: &Extensions, add: Map<String, Value>) -> Extensions {
    let mut data = ext_data(base, Dialect::Mongodb);
    let desc: Vec<bool> = data
        .remove("desc")
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let mut add = add;
    if let (Some(Value::Array(keys)), true) = (add.get_mut("keys"), !desc.is_empty()) {
        for (k, d) in keys.iter_mut().zip(&desc) {
            if *d
                && let Some(a) = k.as_array_mut()
                && a.len() == 2
            {
                a[1] = json!(-1);
            }
        }
    }
    data.extend(add);
    ext_of(Dialect::Mongodb, data)
}

/// Dotted path of every field (also nested ones).
fn field_paths(fields: &[Field]) -> BTreeMap<Id, String> {
    fn walk(fields: &[Field], prefix: &str, out: &mut BTreeMap<Id, String>) {
        for f in fields {
            let p = if prefix.is_empty() {
                f.name.clone()
            } else {
                format!("{prefix}.{}", f.name)
            };
            out.insert(f.id, p.clone());
            walk(&f.children, &p, out);
        }
    }
    let mut out = BTreeMap::new();
    walk(fields, "", &mut out);
    out
}

fn index_keys(ix: &Index, paths: &BTreeMap<Id, String>) -> Vec<Value> {
    ix.parts
        .iter()
        .filter_map(|p| match p {
            IndexPart::Field(id) => paths.get(id).map(|path| json!([path, 1])),
            IndexPart::Expr(_) => None,
        })
        .collect()
}
