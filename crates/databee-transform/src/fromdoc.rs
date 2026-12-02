//! MongoDB to PostgreSQL. A collection becomes a table; every embedded object or array is a
//! decision (`embedded`: `jsonb`, `flatten`, `normalize`, `array`), as are `ObjectId` columns
//! (`object_id`), fields with several types (`union`) and inferred references
//! (`reference_fk`). Nothing is guessed: an open decision is a `Manual` conversion with a
//! placeholder and a recommendation (access patterns of the domain overlay, structure).

use std::collections::{BTreeMap, BTreeSet};

use databee_model::{
    Dialect, Embedded, Entity, EntityKind, Expr, Extensions, Field, ForeignKey, Id, Index,
    IndexPart, Key, LogicalType, Mapping, Meta, ObjectIdType, Project, RefAction, UnionStrategy,
};
use serde_json::{Map, Value, json};

use crate::ctx::{At, Ctx, derive_id, expr_text, ext_data, ext_of, id_map};
use crate::docdata::{DocumentPlan, KeyCopy, Kind, RowColumn, RowSource, Shape};
use crate::recommend::{self, ShapeFacts};
use crate::report::{self, Class, Report};
use crate::topg::fit_name;
use crate::{DataPlan, Transformed};

/// A key column of a table, as the tables embedded in it repeat it.
#[derive(Clone)]
struct KeyCol {
    /// The column in this table.
    column: String,
    /// The name of the repeating column in an embedded table.
    expose: String,
    id: Id,
    ty: LogicalType,
    ext: Extensions,
}

struct TableB {
    entity: Entity,
    /// `namespace.table`
    qual: String,
    /// Index into `Build::sources`.
    source: usize,
    keys: Vec<KeyCol>,
    /// The collection the table comes from.
    root: Id,
}

#[derive(Clone, Copy)]
enum Landing {
    /// The field is this column.
    Column { table: Id, column: Id },
    /// The field is somewhere inside this `jsonb` column.
    Json,
}

/// Where a field is being converted.
#[derive(Clone)]
struct Place {
    table: usize,
    /// Path from the element of the table (document, object or array element).
    rel: Vec<String>,
    /// Dotted path of the parent from the collection (`items`, `address`), decisions are keyed
    /// `namespace.collection.<path>`.
    dpath: String,
    /// Prefix of flattened column names.
    prefix: String,
    /// The parents may be absent: flattened columns cannot be NOT NULL.
    null_all: bool,
    /// JSON pointer of the field in the source file.
    ptr: String,
}

struct Sc {
    ty: LogicalType,
    pg: Option<String>,
    class: Class,
    code: &'static str,
    msg: String,
    decision: Option<&'static str>,
    options: Vec<&'static str>,
}

struct Build<'a, 'b> {
    cx: &'b mut Ctx<'a>,
    src: &'a Project,
    tables: Vec<TableB>,
    sources: Vec<RowSource>,
    landing: BTreeMap<Id, Landing>,
    /// Table index of the main table of every collection.
    main: BTreeMap<Id, usize>,
    /// Dotted path of every source field, by ID.
    paths: BTreeMap<Id, String>,
}

pub(crate) fn to_postgres(source: &Project, mapping: &Mapping) -> Transformed {
    let mut sp = source.clone();
    sp.canonicalize();
    let src = &sp;
    let mut cx = Ctx::new(src, Dialect::Postgres, mapping);

    let mut target = Project {
        format_version: src.format_version,
        name: format!("{}-postgres", src.name),
        dialect: Dialect::Postgres,
        extensions: Extensions::default(),
        namespaces: src.namespaces.clone(),
        entities: Vec::new(),
        types: Vec::new(),
        domains: src.domains.clone(),
        lint: src.lint.clone(),
    };

    let settings = ext_data(&src.extensions, Dialect::Mongodb);
    if !settings.is_empty() {
        let at = At {
            object: src.name.clone(),
            file: Some("project.toml".into()),
            json_path: Some("/extensions/mongodb".into()),
            id: None,
        };
        let keys: Vec<String> = settings.keys().cloned().collect();
        cx.note(
            report::DROPPED,
            Class::Equivalent,
            &at,
            format!(
                "server settings of the source are not part of the target model: {}",
                keys.join(", ")
            ),
        );
    }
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
            format!("database {} becomes a schema of the same name", ns.name),
        );
    }

    let mut b = Build {
        cx: &mut cx,
        src,
        tables: Vec::new(),
        sources: Vec::new(),
        landing: BTreeMap::new(),
        main: BTreeMap::new(),
        paths: BTreeMap::new(),
    };
    for e in &src.entities {
        b.collection(e);
    }
    for e in &src.entities {
        b.references(e);
        b.indexes(e);
    }
    b.reference_types();
    // The tables made from a collection belong to the domains of the collection.
    if let Some(overlay) = &mut target.domains {
        for d in &mut overlay.domains {
            let extra: Vec<Id> = b
                .tables
                .iter()
                .filter(|t| t.entity.id != t.root && d.entities.contains(&t.root))
                .map(|t| t.entity.id)
                .collect();
            d.entities.extend(extra);
            d.entities.sort();
            d.entities.dedup();
        }
    }
    let mut tables: Vec<Entity> = b.tables.into_iter().map(|t| t.entity).collect();
    let sources = b.sources;
    unique_index_names(&mut cx, src, &mut tables);
    cx.unused_mapping();
    target.entities = tables;
    target.canonicalize();

    let report = Report::new(Dialect::Mongodb, Dialect::Postgres, cx.out);
    let data = DataPlan {
        columns: cx.rules,
        sequences: cx.sequences,
        documents: DocumentPlan {
            to_rows: sources,
            to_documents: Vec::new(),
        },
        id_map: id_map(&sp, &target),
    };
    Transformed {
        project: target,
        report,
        data,
    }
}

fn bson_of(f: &Field) -> String {
    ext_data(&f.extensions, Dialect::Mongodb)
        .get("bson_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// `array<objectId>` gives `objectId`.
fn element_bson(bson: &str) -> &str {
    bson.strip_prefix("array<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(bson)
}

fn describe_types(f: &Field) -> String {
    let ext = ext_data(&f.extensions, Dialect::Mongodb);
    match ext.get("types").and_then(Value::as_object) {
        Some(types) => {
            let mut parts: Vec<String> = types
                .iter()
                .filter(|(k, _)| *k != "null")
                .map(|(k, n)| format!("{k} {n}"))
                .collect();
            parts.sort();
            parts.join(", ")
        }
        None => bson_of(f).replace('|', ", "),
    }
}

/// Why the column is or is not NOT NULL.
fn presence_note(f: &Field, null_all: bool) -> String {
    let ext = ext_data(&f.extensions, Dialect::Mongodb);
    let requirement = ext
        .get("requirement")
        .and_then(Value::as_str)
        .unwrap_or(if f.optional { "optional" } else { "required" });
    let why = ext
        .get("rationale")
        .and_then(Value::as_str)
        .map(|r| format!(": {r}"))
        .unwrap_or_default();
    if f.optional || f.nullable || null_all {
        let mut reasons = Vec::new();
        if f.optional {
            reasons.push("may be absent");
        }
        if f.nullable {
            reasons.push("may be null");
        }
        if null_all && reasons.is_empty() {
            reasons.push("the object it belongs to may be absent");
        }
        format!("nullable ({}{why})", reasons.join(", "))
    } else if requirement == "primary key" {
        "NOT NULL (primary key)".to_owned()
    } else {
        format!("NOT NULL ({requirement}{why})")
    }
}

fn is_nested(f: &Field) -> bool {
    f.children
        .iter()
        .any(|c| matches!(c.ty, LogicalType::Object | LogicalType::Array { .. }))
}

impl<'a> Build<'a, '_> {
    fn note_at(&self, e: &Entity, f: &Field, place: &Place, path: &str) -> At {
        let mut at = self.cx.at_table(e);
        at.object = format!("{}.{path}", at.object);
        at.json_path = Some(place.ptr.clone());
        at.id = Some(f.id);
        at
    }

    fn ns(&self, e: &Entity) -> &'a str {
        self.cx.ns_name(e.namespace)
    }

    fn collection(&mut self, e: &'a Entity) {
        let ns = self.ns(e);
        let qual = format!("{ns}.{}", e.name);
        let at_table = self.cx.at_table(e);

        let ext = ext_data(&e.extensions, Dialect::Mongodb);
        if let Some(options) = ext.get("options").and_then(Value::as_object)
            && !options.is_empty()
        {
            let keys: Vec<String> = options.keys().cloned().collect();
            let capped = options.contains_key("capped");
            self.cx.note(
                report::DROPPED,
                if capped {
                    Class::Lossy
                } else {
                    Class::Equivalent
                },
                &at_table,
                format!(
                    "collection options are not carried: {}{}",
                    keys.join(", "),
                    if capped {
                        "; a capped collection evicts old documents, a table keeps every row"
                    } else {
                        ""
                    }
                ),
            );
        }
        if ext.get("collection_type").and_then(Value::as_str) == Some("timeseries") {
            self.cx.note(
                report::UNSUPPORTED,
                Class::Lossy,
                &at_table,
                "a time series collection becomes an ordinary table (no bucketing, no automatic expiry)",
            );
        }
        if ext.contains_key("validator") {
            self.cx.note(
                report::DROPPED,
                Class::Equivalent,
                &at_table,
                "the $jsonSchema validator is not carried; the types and the required fields it states are in the columns, other keywords (ranges, patterns) are left out",
            );
        }

        let source = self.sources.len();
        self.sources.push(RowSource {
            table: qual.clone(),
            collection: qual.clone(),
            parent: None,
            path: Vec::new(),
            shape: Shape::Document,
            parent_key: Vec::new(),
            ordinal: None,
            columns: Vec::new(),
        });
        let entity = Entity {
            id: e.id,
            namespace: e.namespace,
            name: e.name.clone(),
            kind: EntityKind::Table,
            comment: e.comment.clone(),
            fields: Vec::new(),
            primary_key: None,
            unique_keys: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            indexes: Vec::new(),
            meta: Meta::default(),
            extensions: Extensions::default(),
        };
        let ti = self.tables.len();
        self.tables.push(TableB {
            entity,
            qual,
            source,
            keys: Vec::new(),
            root: e.id,
        });
        self.main.insert(e.id, ti);
        self.index_paths(&e.fields, "");

        for (i, f) in e.fields.iter().enumerate() {
            let place = Place {
                table: ti,
                rel: Vec::new(),
                dpath: String::new(),
                prefix: String::new(),
                null_all: false,
                ptr: format!("/fields/{i}"),
            };
            self.field(e, &place, f);
            self.set_primary_key(e, ti);
        }

        if self.tables[ti].entity.primary_key.is_some() {
            let at = self.cx.at_table(e);
            self.cx.note(
                report::DOCUMENT_KEY,
                Class::Equivalent,
                &at,
                "the document key _id is the primary key; every document has one",
            );
        }
    }

    /// Once the key fields are converted, the tables embedded in the collection repeat them.
    fn set_primary_key(&mut self, e: &Entity, ti: usize) {
        let Some(pk) = &e.primary_key else {
            return;
        };
        if self.tables[ti].entity.primary_key.is_some() {
            return;
        }
        let cols: Vec<Id> = pk
            .fields
            .iter()
            .filter_map(|id| match self.landing.get(id) {
                Some(Landing::Column { column, .. }) => Some(*column),
                _ => None,
            })
            .collect();
        if cols.len() != pk.fields.len() {
            return;
        }
        let t = &mut self.tables[ti];
        t.entity.primary_key = Some(Key {
            id: pk.id,
            name: None,
            name_generated: false,
            fields: cols.clone(),
            extensions: Extensions::default(),
        });
        t.keys = cols
            .iter()
            .filter_map(|c| t.entity.fields.iter().find(|f| f.id == *c))
            .map(|f| KeyCol {
                column: f.name.clone(),
                expose: format!("{}_{}", e.name, f.name.trim_start_matches('_')),
                id: f.id,
                ty: f.ty.clone(),
                ext: f.extensions.clone(),
            })
            .collect();
    }

    fn index_paths(&mut self, fields: &'a [Field], prefix: &str) {
        for f in fields {
            let path = if prefix.is_empty() {
                f.name.clone()
            } else {
                format!("{prefix}.{}", f.name)
            };
            self.paths.insert(f.id, path.clone());
            self.index_paths(&f.children, &path);
        }
    }

    fn unique_name(&mut self, ti: usize, base: &str, at: &At) -> String {
        let taken: BTreeSet<String> = self.tables[ti]
            .entity
            .fields
            .iter()
            .map(|f| f.name.clone())
            .collect();
        if !taken.contains(base) {
            return base.to_owned();
        }
        let mut n = 2;
        loop {
            let candidate = format!("{base}_{n}");
            if !taken.contains(&candidate) {
                self.cx.note(
                    report::RENAMED,
                    Class::Equivalent,
                    at,
                    format!(
                        "column {base} is taken in {}; it becomes {candidate}",
                        self.tables[ti].qual
                    ),
                );
                return candidate;
            }
            n += 1;
        }
    }

    /// Adds a column; returns its name.
    #[allow(clippy::too_many_arguments)]
    fn add_column(
        &mut self,
        place: &Place,
        id: Id,
        base_name: String,
        ty: LogicalType,
        pg: Option<String>,
        nullable: bool,
        comment: Option<String>,
        at: &At,
        value_path: Vec<String>,
        kind: Kind,
    ) -> String {
        let name = self.unique_name(place.table, &base_name, at);
        let mut ext = Map::new();
        if let Some(t) = pg {
            if matches!(ty, LogicalType::Array { .. }) {
                ext.insert("item".into(), json!({"type": t}));
            } else {
                ext.insert("type".into(), json!(t));
            }
        }
        let table_id = self.tables[place.table].entity.id;
        let t = &mut self.tables[place.table];
        t.entity.fields.push(Field {
            id,
            name: name.clone(),
            ty,
            nullable,
            optional: false,
            sensitive: false,
            default: None,
            comment,
            children: Vec::new(),
            meta: Meta::default(),
            extensions: ext_of(Dialect::Postgres, ext),
        });
        let source = t.source;
        self.sources[source].columns.push(RowColumn {
            column: name.clone(),
            path: value_path,
            kind,
        });
        self.landing.insert(
            id,
            Landing::Column {
                table: table_id,
                column: id,
            },
        );
        name
    }

    fn mark_json(&mut self, f: &Field) {
        for c in &f.children {
            self.landing.insert(c.id, Landing::Json);
            self.mark_json(c);
        }
    }

    fn scalar(&mut self, e: &Entity, at: &At, path: &str, ty: &LogicalType, bson: &str) -> Sc {
        let ns = self.ns(e);
        let sc = |ty: LogicalType, pg: Option<&str>, class, msg: &str| Sc {
            ty,
            pg: pg.map(str::to_owned),
            class,
            code: report::TYPE,
            msg: msg.to_owned(),
            decision: None,
            options: Vec::new(),
        };
        match ty {
            LogicalType::Text { .. } => sc(
                LogicalType::Text { max_len: None },
                None,
                Class::Exact,
                "string becomes text",
            ),
            LogicalType::Bool => sc(
                LogicalType::Bool,
                None,
                Class::Exact,
                "bool becomes boolean",
            ),
            LogicalType::Int { bits } => sc(
                LogicalType::Int { bits: *bits },
                None,
                Class::Exact,
                if u8::from(*bits) == 64 {
                    "long becomes bigint"
                } else {
                    "int becomes integer"
                },
            ),
            LogicalType::Float { .. } => sc(
                LogicalType::Float { bits: 64 },
                None,
                Class::Exact,
                "double becomes double precision",
            ),
            LogicalType::Timestamp { .. } => sc(
                LogicalType::Timestamp { tz: true },
                None,
                Class::Equivalent,
                "date (UTC milliseconds) becomes timestamptz (microseconds)",
            ),
            LogicalType::Uuid => sc(
                LogicalType::Uuid,
                None,
                Class::Exact,
                "UUID (binary subtype 4) becomes uuid",
            ),
            LogicalType::Bytes => sc(
                LogicalType::Bytes,
                None,
                Class::Equivalent,
                "binary data becomes bytea; the binary subtype is not kept",
            ),
            LogicalType::Native if bson == "decimal" => sc(
                LogicalType::Native,
                Some("numeric"),
                Class::Equivalent,
                "Decimal128 becomes numeric (any precision; the special values NaN and Infinity are numeric values too)",
            ),
            LogicalType::Native if bson == "objectId" => {
                let choice = self.cx.decide(ns, &e.name, path, |d| d.object_id);
                let mut s = Sc {
                    ty: LogicalType::Native,
                    pg: Some("character(24)".into()),
                    class: Class::Equivalent,
                    code: report::OBJECT_ID,
                    msg: String::new(),
                    decision: Some("object_id"),
                    options: Vec::new(),
                };
                match choice {
                    Some(ObjectIdType::Char24) => {
                        s.msg = "ObjectId becomes character(24), its hex text (fixed length, sorts like the ObjectId)".into();
                    }
                    Some(ObjectIdType::Text) => {
                        s.ty = LogicalType::Text { max_len: None };
                        s.pg = None;
                        s.msg = "ObjectId becomes text, its 24 hex characters".into();
                    }
                    Some(ObjectIdType::Bytea) => {
                        s.ty = LogicalType::Bytes;
                        s.pg = None;
                        s.msg = "ObjectId becomes bytea, its 12 bytes".into();
                    }
                    None => {
                        s.class = Class::Manual;
                        s.msg = "ObjectId has no PostgreSQL counterpart; character(24) is the placeholder".into();
                        s.options = vec!["char24", "text", "bytea"];
                    }
                }
                s
            }
            _ => {
                let what = if bson.is_empty() { "value" } else { bson };
                match self.cx.decide(ns, &e.name, path, |d| d.target_type.clone()) {
                    Some(t) => Sc {
                        ty: LogicalType::Native,
                        pg: Some(t.clone()),
                        class: Class::Equivalent,
                        code: report::TYPE,
                        msg: format!("{what} becomes {t} as the mapping says"),
                        decision: Some("target_type"),
                        options: Vec::new(),
                    },
                    None => {
                        let _ = at;
                        Sc {
                            ty: LogicalType::Text { max_len: None },
                            pg: None,
                            class: Class::Manual,
                            code: report::TYPE,
                            msg: format!(
                                "BSON type {what} has no known counterpart; text is the placeholder"
                            ),
                            decision: Some("target_type"),
                            options: vec!["a PostgreSQL type, e.g. text, numeric, jsonb"],
                        }
                    }
                }
            }
        }
    }

    fn report(&mut self, at: &At, sc: &Sc, extra: &str) {
        let message = if extra.is_empty() {
            sc.msg.clone()
        } else {
            format!("{}; {extra}", sc.msg)
        };
        let c = self.cx.note(sc.code, sc.class, at, message);
        c.decision = sc.decision;
        c.options = sc.options.clone();
    }

    fn field(&mut self, e: &'a Entity, place: &Place, f: &'a Field) {
        let path = if place.dpath.is_empty() {
            f.name.clone()
        } else {
            format!("{}.{}", place.dpath, f.name)
        };
        let at = self.note_at(e, f, place, &path);
        let nullable = f.nullable || f.optional || place.null_all;
        let mut value_path = place.rel.clone();
        value_path.push(f.name.clone());
        let bson = bson_of(f);
        if f.optional && f.nullable {
            self.cx.note(
                report::PRESENCE,
                Class::Lossy,
                &at,
                "the field is sometimes absent and sometimes null; both become NULL",
            );
        }
        match &f.ty {
            LogicalType::Object => self.object(e, place, f, &path, &at, nullable, value_path),
            LogicalType::Array { item } => {
                self.array(e, place, f, item, &path, &at, nullable, value_path);
            }
            LogicalType::Union { .. } => self.union(e, place, f, &path, &at, nullable, value_path),
            ty => {
                let sc = self.scalar(e, &at, &path, ty, &bson);
                let extra = presence_note(f, place.null_all);
                self.report(&at, &sc, &extra);
                let name = format!("{}{}", place.prefix, f.name);
                self.add_column(
                    place,
                    f.id,
                    name,
                    sc.ty,
                    sc.pg,
                    nullable,
                    f.comment.clone(),
                    &at,
                    value_path,
                    Kind::Scalar,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn union(
        &mut self,
        e: &'a Entity,
        place: &Place,
        f: &'a Field,
        path: &str,
        at: &At,
        nullable: bool,
        value_path: Vec<String>,
    ) {
        let ns = self.ns(e);
        let choice = self.cx.decide(ns, &e.name, path, |d| d.union_strategy);
        let types = describe_types(f);
        let extra = presence_note(f, place.null_all);
        let (ty, pg, class, kind, msg, decision, options): (
            _,
            Option<String>,
            _,
            _,
            String,
            _,
            Vec<&'static str>,
        ) = match choice {
            Some(UnionStrategy::Jsonb) => (
                LogicalType::Json,
                None,
                Class::Equivalent,
                Kind::Json,
                format!(
                    "values of several types ({types}) are kept as jsonb; every value keeps its JSON type"
                ),
                Some("union"),
                vec![],
            ),
            Some(UnionStrategy::Text) => (
                LogicalType::Text { max_len: None },
                None,
                Class::Lossy,
                Kind::Text,
                format!(
                    "values of several types ({types}) become text; the type of a single value is lost"
                ),
                Some("union"),
                vec![],
            ),
            Some(UnionStrategy::TargetType) => {
                match self.cx.decide(ns, &e.name, path, |d| d.target_type.clone()) {
                    Some(t) => (
                        LogicalType::Native,
                        Some(t.clone()),
                        Class::Lossy,
                        Kind::Scalar,
                        format!(
                            "values of several types ({types}) become {t}; a value that does not convert fails the transfer"
                        ),
                        Some("union"),
                        vec![],
                    ),
                    None => (
                        LogicalType::Json,
                        None,
                        Class::Manual,
                        Kind::Json,
                        format!(
                            "union = target_type needs a target_type for the field; jsonb is the placeholder ({types})"
                        ),
                        Some("target_type"),
                        vec!["a PostgreSQL type, e.g. numeric, text"],
                    ),
                }
            }
            None => (
                LogicalType::Json,
                None,
                Class::Manual,
                Kind::Json,
                format!(
                    "values of several types ({types}) have no single PostgreSQL type; jsonb is the placeholder"
                ),
                Some("union"),
                vec!["jsonb", "text", "target_type"],
            ),
        };
        let c = self
            .cx
            .note(report::UNION, class, at, format!("{msg}; {extra}"));
        c.decision = decision;
        c.options = options;
        if matches!(f.ty, LogicalType::Union { .. }) {
            self.mark_json(f);
        }
        let name = format!("{}{}", place.prefix, f.name);
        self.add_column(
            place,
            f.id,
            name,
            ty,
            pg,
            nullable,
            f.comment.clone(),
            at,
            value_path,
            kind,
        );
    }

    fn facts(&self, e: &Entity, f: &Field, is_array: bool) -> ShapeFacts {
        let ids = {
            let mut v = Vec::new();
            fn walk(f: &Field, v: &mut Vec<Id>) {
                for c in &f.children {
                    v.push(c.id);
                    walk(c, v);
                }
            }
            walk(f, &mut v);
            v
        };
        let references = self
            .src
            .entities
            .iter()
            .flat_map(|x| &x.foreign_keys)
            .any(|k| k.fields.iter().any(|id| ids.contains(id)));
        let items_per_array = ext_data(&f.extensions, Dialect::Mongodb)
            .get("array")
            .and_then(|a| {
                let arrays = a.get("arrays")?.as_f64()?;
                let items = a.get("items")?.as_f64()?;
                (arrays > 0.0).then_some(items / arrays)
            });
        ShapeFacts {
            field: f.name.clone(),
            is_array,
            fields: f.children.len(),
            nested: is_nested(f),
            references,
            items_per_array,
            tags: recommend::access_tags(self.src, &[e.id]),
        }
    }

    /// A new table for an embedded object or array. Returns its index.
    fn child_table(&mut self, e: &Entity, place: &Place, f: &Field, array: bool) -> usize {
        let parent = &self.tables[place.table];
        let name = format!("{}_{}", parent.entity.name, f.name);
        let qual = format!("{}.{}", self.ns(e), name);
        let id = derive_id(f.id, "table");
        let parent_qual = parent.qual.clone();
        let parent_id = parent.entity.id;
        let parent_keys = parent.keys.clone();
        let mut fields = Vec::new();
        let mut key_cols = Vec::new();
        let mut copies = Vec::new();
        let mut fk_cols = Vec::new();
        for k in &parent_keys {
            let cid = derive_id(f.id, &format!("key:{}", k.expose));
            fields.push(Field {
                id: cid,
                name: k.expose.clone(),
                ty: k.ty.clone(),
                nullable: false,
                optional: false,
                sensitive: false,
                default: None,
                comment: None,
                children: Vec::new(),
                meta: Meta::default(),
                extensions: k.ext.clone(),
            });
            fk_cols.push(cid);
            key_cols.push(KeyCol {
                column: k.expose.clone(),
                expose: k.expose.clone(),
                id: cid,
                ty: k.ty.clone(),
                ext: k.ext.clone(),
            });
            copies.push(KeyCopy {
                column: k.expose.clone(),
                parent_column: k.column.clone(),
            });
        }
        let mut pk = fk_cols.clone();
        let ordinal = if array {
            let oid = derive_id(f.id, "ordinal");
            fields.push(Field {
                id: oid,
                name: "ordinal".into(),
                ty: LogicalType::Int {
                    bits: databee_model::IntBits::B32,
                },
                nullable: false,
                optional: false,
                sensitive: false,
                default: None,
                comment: Some("position in the array, counting from 0".into()),
                children: Vec::new(),
                meta: Meta::default(),
                extensions: Extensions::default(),
            });
            pk.push(oid);
            key_cols.push(KeyCol {
                column: "ordinal".into(),
                expose: format!("{}_ordinal", f.name),
                id: oid,
                ty: LogicalType::Int {
                    bits: databee_model::IntBits::B32,
                },
                ext: Extensions::default(),
            });
            Some("ordinal".to_owned())
        } else {
            None
        };
        let mut rel = place.rel.clone();
        rel.push(f.name.clone());
        let source = self.sources.len();
        self.sources.push(RowSource {
            table: qual.clone(),
            collection: format!("{}.{}", self.ns(e), e.name),
            parent: Some(parent_qual),
            path: rel,
            shape: if array { Shape::Array } else { Shape::Object },
            parent_key: copies,
            ordinal,
            columns: Vec::new(),
        });
        let fk = ForeignKey {
            id: derive_id(f.id, "fk"),
            name: fit_name(&format!(
                "fk_{name}_{}",
                self.tables[place.table].entity.name
            )),
            name_generated: false,
            fields: fk_cols.clone(),
            target_entity: parent_id,
            target_fields: parent_keys.iter().map(|k| k.id).collect(),
            on_delete: RefAction::Cascade,
            on_update: RefAction::NoAction,
            meta: Meta::default(),
            extensions: Extensions::default(),
        };
        let entity = Entity {
            id,
            namespace: e.namespace,
            name,
            kind: EntityKind::Table,
            comment: None,
            fields,
            primary_key: Some(Key {
                id: derive_id(f.id, "pk"),
                name: None,
                name_generated: false,
                fields: pk,
                extensions: Extensions::default(),
            }),
            unique_keys: Vec::new(),
            foreign_keys: vec![fk],
            checks: Vec::new(),
            indexes: Vec::new(),
            meta: Meta::default(),
            extensions: Extensions::default(),
        };
        let ti = self.tables.len();
        let root = self.tables[place.table].root;
        self.tables.push(TableB {
            entity,
            qual,
            source,
            keys: key_cols,
            root,
        });
        ti
    }

    #[allow(clippy::too_many_arguments)]
    fn object(
        &mut self,
        e: &'a Entity,
        place: &Place,
        f: &'a Field,
        path: &str,
        at: &At,
        nullable: bool,
        value_path: Vec<String>,
    ) {
        let ns = self.ns(e);
        let choice = self.cx.decide(ns, &e.name, path, |d| d.embedded);
        let rec = recommend::shape(&self.facts(e, f, false));
        let presence = presence_note(f, place.null_all);
        let placeholder = |s: &mut Self, class: Class, msg: String, options: Vec<&'static str>| {
            let c = s.cx.note(report::EMBEDDED, class, at, msg);
            c.decision = Some("embedded");
            c.options = options;
            c.recommendation = Some(rec.text());
        };
        let column_name = format!("{}{}", place.prefix, f.name);
        match choice {
            Some(Embedded::Jsonb) | None | Some(Embedded::Array) => {
                let (class, msg, options) = match choice {
                    Some(Embedded::Jsonb) => (
                        Class::Equivalent,
                        format!(
                            "embedded object ({} fields) is kept as one jsonb column; {presence}",
                            f.children.len()
                        ),
                        vec![],
                    ),
                    Some(Embedded::Array) => (
                        Class::Manual,
                        "`array` applies to arrays of simple values, not to an object; jsonb is the placeholder".to_owned(),
                        vec!["jsonb", "flatten", "normalize"],
                    ),
                    _ => (
                        Class::Manual,
                        format!(
                            "embedded object ({} fields) needs a decision; jsonb is the placeholder",
                            f.children.len()
                        ),
                        vec!["jsonb", "flatten", "normalize"],
                    ),
                };
                placeholder(self, class, msg, options);
                self.mark_json(f);
                self.add_column(
                    place,
                    f.id,
                    column_name,
                    LogicalType::Json,
                    None,
                    nullable,
                    f.comment.clone(),
                    at,
                    value_path,
                    Kind::Json,
                );
            }
            Some(Embedded::Flatten) if f.children.is_empty() => {
                placeholder(
                    self,
                    Class::Lossy,
                    "flatten of an object without known fields has no columns; it is kept as jsonb"
                        .to_owned(),
                    vec![],
                );
                self.add_column(
                    place,
                    f.id,
                    column_name,
                    LogicalType::Json,
                    None,
                    nullable,
                    f.comment.clone(),
                    at,
                    value_path,
                    Kind::Json,
                );
            }
            Some(Embedded::Flatten) => {
                let before = self.tables[place.table].entity.fields.len();
                let child_place = Place {
                    table: place.table,
                    rel: value_path.clone(),
                    dpath: path.to_owned(),
                    prefix: format!("{column_name}_"),
                    null_all: nullable,
                    ptr: place.ptr.clone(),
                };
                for (j, c) in f.children.iter().enumerate() {
                    let mut p = child_place.clone();
                    p.ptr = format!("{}/children/{j}", place.ptr);
                    self.field(e, &p, c);
                }
                let names: Vec<String> = self.tables[place.table].entity.fields[before..]
                    .iter()
                    .map(|c| c.name.clone())
                    .collect();
                let lossy = f.optional || f.nullable;
                let msg = format!(
                    "embedded object becomes the columns {}{}",
                    names.join(", "),
                    if lossy {
                        "; an absent object and an object whose fields are all NULL cannot be told apart"
                    } else {
                        ""
                    }
                );
                let c = self.cx.note(
                    report::EMBEDDED,
                    if lossy {
                        Class::Lossy
                    } else {
                        Class::Equivalent
                    },
                    at,
                    msg,
                );
                c.decision = Some("embedded");
                c.recommendation = Some(rec.text());
            }
            Some(Embedded::Normalize) => {
                let ti = self.child_table(e, place, f, false);
                let qual = self.tables[ti].qual.clone();
                let msg = format!(
                    "embedded object becomes the table {qual} with a foreign key to {} (one row per document at most); {presence}",
                    self.tables[place.table].qual
                );
                let c = self.cx.note(report::EMBEDDED, Class::Equivalent, at, msg);
                c.decision = Some("embedded");
                c.recommendation = Some(rec.text());
                self.fill_child(e, ti, path, at, f);
            }
        }
    }

    fn fill_child(&mut self, e: &'a Entity, ti: usize, path: &str, at: &At, f: &'a Field) {
        let _ = at;
        for (j, c) in f.children.iter().enumerate() {
            let place = Place {
                table: ti,
                rel: Vec::new(),
                dpath: path.to_owned(),
                prefix: String::new(),
                null_all: false,
                ptr: format!("{}/children/{j}", at.json_path.clone().unwrap_or_default()),
            };
            self.field(e, &place, c);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn array(
        &mut self,
        e: &'a Entity,
        place: &Place,
        f: &'a Field,
        item: &LogicalType,
        path: &str,
        at: &At,
        nullable: bool,
        value_path: Vec<String>,
    ) {
        let ns = self.ns(e);
        let choice = self.cx.decide(ns, &e.name, path, |d| d.embedded);
        let object_items = matches!(item, LogicalType::Object);
        let simple = !matches!(
            item,
            LogicalType::Object | LogicalType::Array { .. } | LogicalType::Union { .. }
        );
        let rec = if simple {
            recommend::Pick {
                choice: "array",
                reason: "a PostgreSQL array keeps the order and the values in one column".into(),
            }
        } else {
            recommend::shape(&self.facts(e, f, true))
        };
        let presence = presence_note(f, place.null_all);
        let column_name = format!("{}{}", place.prefix, f.name);
        let bson = element_bson(&bson_of(f)).to_owned();
        let effective = match choice {
            None if simple => Some(Embedded::Array),
            other => other,
        };
        match effective {
            Some(Embedded::Array) if simple => {
                let sc = self.scalar(e, at, path, item, &bson);
                let mut elem_ty = sc.ty.clone();
                let mut pg = sc.pg.clone();
                if pg.is_some() {
                    elem_ty = LogicalType::Native;
                } else if matches!(elem_ty, LogicalType::Native) {
                    pg = Some("text".into());
                }
                let class = if sc.class == Class::Exact {
                    Class::Equivalent
                } else {
                    sc.class
                };
                let mut msg = format!(
                    "array of simple values becomes a PostgreSQL array ({}); {presence}",
                    sc.msg
                );
                if choice.is_none() {
                    msg.push_str("; arrays of simple values default to a native array");
                }
                let c = self.cx.note(
                    if sc.code == report::OBJECT_ID {
                        report::OBJECT_ID
                    } else {
                        report::EMBEDDED
                    },
                    class,
                    at,
                    msg,
                );
                c.decision = sc.decision.or(Some("embedded"));
                c.options = sc.options.clone();
                c.recommendation = Some(rec.text());
                self.add_column(
                    place,
                    f.id,
                    column_name,
                    LogicalType::Array {
                        item: Box::new(elem_ty),
                    },
                    pg,
                    nullable,
                    f.comment.clone(),
                    at,
                    value_path,
                    Kind::Scalar,
                );
            }
            Some(Embedded::Jsonb) => {
                let c = self.cx.note(
                    report::EMBEDDED,
                    Class::Equivalent,
                    at,
                    format!("array is kept as one jsonb column; {presence}"),
                );
                c.decision = Some("embedded");
                c.recommendation = Some(rec.text());
                self.mark_json(f);
                self.add_column(
                    place,
                    f.id,
                    column_name,
                    LogicalType::Json,
                    None,
                    nullable,
                    f.comment.clone(),
                    at,
                    value_path,
                    Kind::Json,
                );
            }
            Some(Embedded::Normalize) if object_items || simple => {
                let ti = self.child_table(e, place, f, true);
                let qual = self.tables[ti].qual.clone();
                let c = self.cx.note(
                    report::EMBEDDED,
                    Class::Equivalent,
                    at,
                    format!(
                        "array becomes the table {qual} (foreign key to {}, ordinal column, primary key = parent key + ordinal); {presence}; an empty array and an absent array are both zero rows",
                        self.tables[place.table].qual
                    ),
                );
                c.decision = Some("embedded");
                c.recommendation = Some(rec.text());
                if object_items {
                    self.fill_child(e, ti, path, at, f);
                } else {
                    let sc = self.scalar(e, at, path, item, &bson);
                    self.report(at, &sc, "one row per element");
                    let child_place = Place {
                        table: ti,
                        rel: Vec::new(),
                        dpath: path.to_owned(),
                        prefix: String::new(),
                        null_all: false,
                        ptr: place.ptr.clone(),
                    };
                    let value_id = derive_id(f.id, "value");
                    self.add_column(
                        &child_place,
                        value_id,
                        "value".into(),
                        sc.ty,
                        sc.pg,
                        false,
                        None,
                        at,
                        Vec::new(),
                        Kind::Scalar,
                    );
                    // The array field itself is its `value` column.
                    let table_id = self.tables[ti].entity.id;
                    self.landing.insert(
                        f.id,
                        Landing::Column {
                            table: table_id,
                            column: value_id,
                        },
                    );
                }
            }
            other => {
                let (msg, options): (String, Vec<&'static str>) = match other {
                    None => (
                        format!(
                            "embedded array ({}) needs a decision; jsonb is the placeholder",
                            if object_items {
                                format!("{} fields per element", f.children.len())
                            } else {
                                "elements of several types or nested arrays".to_owned()
                            }
                        ),
                        if object_items {
                            vec!["jsonb", "normalize"]
                        } else {
                            vec!["jsonb"]
                        },
                    ),
                    Some(d) => (
                        format!(
                            "`{}` does not apply to this array; jsonb is the placeholder",
                            match d {
                                Embedded::Flatten => "flatten",
                                Embedded::Array => "array",
                                Embedded::Normalize => "normalize",
                                Embedded::Jsonb => "jsonb",
                            }
                        ),
                        if object_items {
                            vec!["jsonb", "normalize"]
                        } else {
                            vec!["jsonb"]
                        },
                    ),
                };
                let c = self.cx.note(report::EMBEDDED, Class::Manual, at, msg);
                c.decision = Some("embedded");
                c.options = options;
                c.recommendation = Some(rec.text());
                self.mark_json(f);
                self.add_column(
                    place,
                    f.id,
                    column_name,
                    LogicalType::Json,
                    None,
                    nullable,
                    f.comment.clone(),
                    at,
                    value_path,
                    Kind::Json,
                );
            }
        }
    }

    /// Foreign keys: a declared key is converted, an inferred reference is a decision.
    fn references(&mut self, e: &'a Entity) {
        let ns = self.ns(e);
        for (i, fk) in e.foreign_keys.iter().enumerate() {
            let mut at = self.cx.at_foreign_key(e, i);
            let path = self.paths.get(&fk.fields[0]).cloned().unwrap_or_default();
            let target_name = self
                .src
                .entities
                .iter()
                .find(|t| t.id == fk.target_entity)
                .map(|t| format!("{}.{}", self.cx.ns_name(t.namespace), t.name))
                .unwrap_or_default();
            let ext = ext_data(&fk.extensions, Dialect::Mongodb);
            let rationale = ext
                .get("rationale")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let confidence = fk.meta.confidence.unwrap_or(1.0);
            let decision = if fk.is_inferred() {
                self.cx.decide(ns, &e.name, &path, |d| d.reference_fk)
            } else {
                Some(true)
            };
            at.object = format!("{}.{} -> {target_name}", self.cx.table_name(e), path);
            let landing = self.landing.get(&fk.fields[0]).copied();
            let target_landing = self.landing.get(&fk.target_fields[0]).copied();
            let Some(decision) = decision else {
                let c = self.cx.note(
                    report::REFERENCE,
                    Class::Manual,
                    &at,
                    format!(
                        "{path} looks like a reference to {target_name} ({:.1} % of the sampled values match; {rationale}); no foreign key is created until the mapping decides",
                        confidence * 100.0
                    ),
                );
                c.decision = Some("reference_fk");
                c.options = vec!["true", "false"];
                c.recommendation = Some(if confidence >= 1.0 {
                    format!(
                        "true (every sampled value matches a document of {target_name}; the check also finds orphans before the load)"
                    )
                } else {
                    format!(
                        "false (only {:.1} % of the sampled values match: orphans would fail the foreign key)",
                        confidence * 100.0
                    )
                });
                continue;
            };
            if !decision {
                self.cx
                    .note(
                        report::REFERENCE,
                        Class::Equivalent,
                        &at,
                        format!("{path} stays a plain column; the reference to {target_name} is not enforced"),
                    )
                    .decision = Some("reference_fk");
                continue;
            }
            let (
                Some(Landing::Column { table, column }),
                Some(Landing::Column {
                    column: target_col, ..
                }),
            ) = (landing, target_landing)
            else {
                self.cx
                    .note(
                        report::REFERENCE,
                        Class::Lossy,
                        &at,
                        format!("{path} lies inside a jsonb column; a foreign key needs a column of its own, so none is created"),
                    )
                    .decision = Some("reference_fk");
                continue;
            };
            let Some(ti) = self.tables.iter().position(|t| t.entity.id == table) else {
                continue;
            };
            if matches!(
                self.tables[ti]
                    .entity
                    .fields
                    .iter()
                    .find(|f| f.id == column)
                    .map(|f| &f.ty),
                Some(LogicalType::Array { .. })
            ) {
                self.cx
                    .note(
                        report::REFERENCE,
                        Class::Lossy,
                        &at,
                        format!("{path} is an array column; a foreign key cannot check the elements of an array, so none is created"),
                    )
                    .decision = Some("reference_fk");
                continue;
            }
            self.tables[ti].entity.foreign_keys.push(ForeignKey {
                id: fk.id,
                name: fit_name(&fk.name),
                name_generated: fk.name_generated,
                fields: vec![column],
                target_entity: fk.target_entity,
                target_fields: vec![target_col],
                on_delete: RefAction::NoAction,
                on_update: RefAction::NoAction,
                meta: Meta::default(),
                extensions: Extensions::default(),
            });
            let (class, msg) = if fk.is_inferred() && confidence < 1.0 {
                (
                    Class::Lossy,
                    format!(
                        "{path} becomes a foreign key to {target_name}; only {:.1} % of the sampled values matched, an orphan fails the key (`validate` finds them)",
                        confidence * 100.0
                    ),
                )
            } else {
                (
                    Class::Equivalent,
                    format!("{path} becomes a foreign key to {target_name}(_id); {rationale}"),
                )
            };
            let c = self.cx.note(report::REFERENCE, class, &at, msg);
            c.decision = if fk.is_inferred() {
                Some("reference_fk")
            } else {
                None
            };
        }
    }

    /// Both ends of a foreign key need the same type.
    fn reference_types(&mut self) {
        let mut found: Vec<(At, String)> = Vec::new();
        for t in &self.tables {
            for fk in &t.entity.foreign_keys {
                let Some(target) = self.tables.iter().find(|x| x.entity.id == fk.target_entity)
                else {
                    continue;
                };
                for (a, b) in fk.fields.iter().zip(&fk.target_fields) {
                    let (Some(fa), Some(fb)) = (
                        t.entity.fields.iter().find(|f| f.id == *a),
                        target.entity.fields.iter().find(|f| f.id == *b),
                    ) else {
                        continue;
                    };
                    let (ta, tb) = (family(fa), family(fb));
                    if ta != tb {
                        let at = At {
                            object: format!("{}.{}", t.qual, fa.name),
                            file: None,
                            json_path: None,
                            id: Some(fk.id),
                        };
                        found.push((
                            at,
                            format!(
                                "column {} ({ta}) and the referenced column {}.{} ({tb}) have different types after the conversion; PostgreSQL refuses the key. Give both the same object_id decision",
                                fa.name, target.entity.name, fb.name
                            ),
                        ));
                    }
                }
            }
        }
        for (at, msg) in found {
            let c = self.cx.note(report::FOREIGN_KEY, Class::Manual, &at, msg);
            c.decision = Some("object_id");
            c.options = vec!["char24", "text", "bytea"];
        }
    }

    fn indexes(&mut self, e: &'a Entity) {
        for (i, ix) in e.indexes.iter().enumerate() {
            let at = self.cx.at_index(e, i);
            self.index(e, ix, &at);
        }
    }

    fn index(&mut self, e: &'a Entity, ix: &Index, at: &At) {
        let ext = ext_data(&ix.extensions, Dialect::Mongodb);
        let kind = ext
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("standard");
        let mut cols: Vec<(usize, Id)> = Vec::new();
        let mut inside_json = Vec::new();
        for p in &ix.parts {
            match p {
                IndexPart::Field(id) => match self.landing.get(id) {
                    Some(Landing::Column { table, column }) => {
                        if let Some(ti) = self.tables.iter().position(|t| t.entity.id == *table) {
                            cols.push((ti, *column));
                        }
                    }
                    _ => inside_json.push(self.paths.get(id).cloned().unwrap_or_default()),
                },
                IndexPart::Expr(x) => inside_json.push(expr_text(x).to_owned()),
            }
        }
        if !inside_json.is_empty() {
            self.cx.note(
                report::INDEX,
                Class::Unsupported,
                at,
                format!(
                    "index is not created: {} lies inside a jsonb column or is an expression (an expression index on the jsonb path can be added by hand)",
                    inside_json.join(", ")
                ),
            );
            return;
        }
        let tables: BTreeSet<usize> = cols.iter().map(|c| c.0).collect();
        if tables.len() != 1 {
            self.cx.note(
                report::INDEX,
                Class::Unsupported,
                at,
                "index is not created: its fields end up in different tables, and an index covers one table",
            );
            return;
        }
        let ti = cols[0].0;
        let mut out = Index {
            id: ix.id,
            name: ix.name.clone(),
            name_generated: false,
            unique: ix.unique,
            parts: cols.iter().map(|c| IndexPart::Field(c.1)).collect(),
            predicate: None,
            extensions: Extensions::default(),
        };
        let mut pg = Map::new();
        let mut notes: Vec<String> = Vec::new();
        let mut class = Class::Equivalent;
        match kind {
            "text" => {
                let ns = self.ns(e);
                let first = ix.parts.iter().find_map(|p| match p {
                    IndexPart::Field(id) => self.paths.get(id).cloned(),
                    _ => None,
                });
                let first = first.unwrap_or_default();
                let choice = self.cx.decide(ns, &e.name, &first, |d| d.fulltext);
                match choice {
                    Some(databee_model::Fulltext::Tsvector) => {
                        let config = self
                            .cx
                            .decide(ns, &e.name, &first, |d| d.fulltext_config.clone())
                            .unwrap_or_else(|| "simple".to_owned());
                        let names: Vec<String> = cols
                            .iter()
                            .filter_map(|c| {
                                self.tables[c.0].entity.fields.iter().find(|f| f.id == c.1)
                            })
                            .map(|f| format!("coalesce(\"{}\", '')", f.name))
                            .collect();
                        out.parts = vec![IndexPart::Expr(Expr::new(format!(
                            "to_tsvector('{config}', {})",
                            names.join(" || ' ' || ")
                        )))];
                        pg.insert("method".into(), json!("gin"));
                        out.extensions = ext_of(Dialect::Postgres, pg);
                        self.cx
                            .note(
                                report::FULLTEXT,
                                Class::Lossy,
                                at,
                                format!("text index becomes a GIN index over to_tsvector('{config}', ...); the weights and $text queries do not carry over, queries use @@"),
                            )
                            .decision = Some("fulltext");
                        self.tables[ti].entity.indexes.push(out);
                    }
                    Some(databee_model::Fulltext::Drop) => {
                        self.cx
                            .note(report::FULLTEXT, Class::Lossy, at, "text index is left out")
                            .decision = Some("fulltext");
                    }
                    None => {
                        let c = self.cx.note(
                            report::FULLTEXT,
                            Class::Manual,
                            at,
                            "a text index has no direct counterpart (tsvector with a GIN index); the index is left out until the mapping decides",
                        );
                        c.decision = Some("fulltext");
                        c.options = vec!["tsvector", "drop"];
                    }
                }
                return;
            }
            "hashed" => {
                if cols.len() == 1 {
                    pg.insert("method".into(), json!("hash"));
                    notes.push("hashed index becomes a hash index".to_owned());
                } else {
                    self.cx.note(
                        report::INDEX,
                        Class::Unsupported,
                        at,
                        "hashed index over several fields is not created",
                    );
                    return;
                }
            }
            "geospatial" | "wildcard" => {
                self.cx.note(
                    report::INDEX,
                    Class::Unsupported,
                    at,
                    format!("{kind} index has no counterpart in a plain PostgreSQL table; it is not created"),
                );
                return;
            }
            _ => {}
        }
        if let Some(keys) = ext.get("keys").and_then(Value::as_array)
            && keys.len() == ix.parts.len()
        {
            let dirs: Vec<Value> = keys
                .iter()
                .map(|k| {
                    if k.get(1).and_then(Value::as_i64) == Some(-1) {
                        json!({"desc": true})
                    } else {
                        json!({})
                    }
                })
                .collect();
            if dirs.iter().any(|d| d.get("desc").is_some()) {
                pg.insert("parts".into(), Value::Array(dirs));
            }
        }
        if ext.get("ttl_seconds").is_some() {
            class = Class::Lossy;
            notes.push(format!(
                "TTL ({} s) is not carried: PostgreSQL does not delete expired rows, a scheduled job has to",
                ext["ttl_seconds"]
            ));
        }
        if ext.get("hidden").and_then(Value::as_bool) == Some(true) {
            class = Class::Lossy;
            notes.push("a hidden index becomes visible".to_owned());
        }
        if ext.contains_key("collation") {
            class = Class::Lossy;
            notes.push("the index collation is not carried".to_owned());
        }
        if ix.unique
            && ext.get("sparse").and_then(Value::as_bool) != Some(true)
            && cols.iter().any(|c| {
                self.tables[c.0]
                    .entity
                    .fields
                    .iter()
                    .find(|f| f.id == c.1)
                    .is_some_and(|f| f.nullable)
            })
        {
            class = Class::Lossy;
            notes.push(
                "MongoDB admits one missing value in a unique index, PostgreSQL any number of NULLs".to_owned(),
            );
        }
        if let Some(p) = &ix.predicate {
            let pat = at.aspect("predicate");
            match self.cx.expression_decision(&pat) {
                Some(d) if d.translate.is_some() => {
                    out.predicate = d.translate.as_deref().map(Expr::new);
                    notes.push(format!(
                        "partial filter becomes the predicate {}",
                        d.translate.as_deref().unwrap_or("")
                    ));
                }
                Some(d) if d.drop => {
                    class = Class::Lossy;
                    notes.push("the partial filter is left out as the mapping says; the index covers every row".to_owned());
                }
                _ => {
                    let n = self.cx.note(
                        report::EXPRESSION,
                        Class::Manual,
                        &pat,
                        "the partial filter of the index cannot be translated into an SQL predicate; the index is left out until the mapping gives its translation",
                    );
                    n.original = Some(expr_text(p).to_owned());
                    n.decision = Some("expressions");
                    return;
                }
            }
        }
        if !pg.is_empty() {
            out.extensions = ext_of(Dialect::Postgres, pg);
        }
        if !notes.is_empty() || class != Class::Equivalent {
            self.cx.note(report::INDEX, class, at, notes.join("; "));
        }
        self.tables[ti].entity.indexes.push(out);
    }
}

fn family(f: &Field) -> String {
    let custom = ext_data(&f.extensions, Dialect::Postgres)
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match &f.ty {
        LogicalType::Int { .. } => "integer".into(),
        LogicalType::Text { .. } => "text".into(),
        other => custom.unwrap_or_else(|| {
            serde_json::to_value(other)
                .ok()
                .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default()
        }),
    }
}

/// Index names are unique per schema in PostgreSQL and at most 63 bytes long.
fn unique_index_names(cx: &mut Ctx<'_>, src: &Project, tables: &mut [Entity]) {
    let mut used: BTreeMap<Id, BTreeSet<String>> = BTreeMap::new();
    for t in tables.iter() {
        used.entry(t.namespace).or_default().insert(t.name.clone());
    }
    for t in tables.iter_mut() {
        let ns = t.namespace;
        let table = t.name.clone();
        t.indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for ix in &mut t.indexes {
            let set = used.entry(ns).or_default();
            let name = ix.name.clone();
            let mut candidate = fit_name(&name);
            if set.contains(&candidate) {
                let mut n = 2;
                candidate = fit_name(&format!("{table}_{name}"));
                while set.contains(&candidate) {
                    candidate = fit_name(&format!("{table}_{name}_{n}"));
                    n += 1;
                }
            }
            set.insert(candidate.clone());
            if candidate != name {
                let at = src
                    .entities
                    .iter()
                    .find_map(|e| {
                        e.indexes
                            .iter()
                            .position(|x| x.id == ix.id)
                            .map(|i| cx.at_index(e, i))
                    })
                    .unwrap_or_default();
                cx.note(
                    report::RENAMED,
                    Class::Equivalent,
                    &at,
                    format!(
                        "index {name} becomes {candidate}: PostgreSQL index names are unique per schema and at most 63 bytes"
                    ),
                );
                ix.name = candidate;
            }
        }
        for fk in &mut t.foreign_keys {
            fk.name = fit_name(&fk.name);
        }
    }
}
