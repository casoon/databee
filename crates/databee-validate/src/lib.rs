//! Structural validation of the DBIR.
//!
//! Rules: `DB-VAL-001` duplicate id, `DB-VAL-002` reference to an unknown id,
//! `DB-VAL-003` duplicate name, `DB-VAL-004` key field of another entity,
//! `DB-VAL-005` nullable primary key field, `DB-VAL-006` foreign key arity,
//! `DB-VAL-007` incompatible foreign key types, `DB-VAL-008` foreign key target
//! is not a key, `DB-VAL-009` empty name, `DB-VAL-010` bad enum value,
//! `DB-VAL-011` foreign key cycle without a way to insert.

use std::collections::{HashMap, HashSet};

use databee_model::{
    DOMAINS_PATH, Diagnostic, Domain, Entity, EntityPaths, Field, Fix, ForeignKey, Id, Index,
    IndexPart, Key, LogicalType, NAMESPACES_PATH, Namespace, Origin, PatchOp, Project, Severity,
    TYPES_PATH, TypeDef, TypeKind, json_path_to_pointer,
};

pub const DUPLICATE_ID: &str = "DB-VAL-001";
pub const UNKNOWN_REFERENCE: &str = "DB-VAL-002";
pub const DUPLICATE_NAME: &str = "DB-VAL-003";
pub const KEY_FIELD_OWNER: &str = "DB-VAL-004";
pub const PRIMARY_KEY_NULLABLE: &str = "DB-VAL-005";
pub const FOREIGN_KEY_ARITY: &str = "DB-VAL-006";
pub const FOREIGN_KEY_TYPE: &str = "DB-VAL-007";
pub const FOREIGN_KEY_TARGET: &str = "DB-VAL-008";
pub const EMPTY_NAME: &str = "DB-VAL-009";
pub const ENUM_VALUE: &str = "DB-VAL-010";
pub const FOREIGN_KEY_CYCLE: &str = "DB-VAL-011";

/// All rules of the file and model level with a one-line description.
pub const RULES: &[(&str, &str)] = &[
    (
        "DB-FMT-001",
        "Project format version is newer than supported",
    ),
    ("DB-FMT-002", "Two objects map to the same project file"),
    (
        "DB-FMT-003",
        "Project file is unreadable or does not match its schema",
    ),
    ("DB-FMT-004", "Project manifest is missing or invalid"),
    ("DB-FMT-005", "Entity references an unknown namespace"),
    (DUPLICATE_ID, "Two objects share the same id"),
    (UNKNOWN_REFERENCE, "Reference to an id that does not exist"),
    (DUPLICATE_NAME, "Two objects share a name within one scope"),
    (
        KEY_FIELD_OWNER,
        "Key or index field belongs to another entity",
    ),
    (PRIMARY_KEY_NULLABLE, "Primary key field is nullable"),
    (
        FOREIGN_KEY_ARITY,
        "Foreign key source and target field counts differ",
    ),
    (
        FOREIGN_KEY_TYPE,
        "Foreign key source and target types are incompatible",
    ),
    (
        FOREIGN_KEY_TARGET,
        "Foreign key target fields are neither the primary key nor a unique key",
    ),
    (EMPTY_NAME, "Object has an empty name"),
    (ENUM_VALUE, "Enum value is empty or duplicated"),
    (
        FOREIGN_KEY_CYCLE,
        "Foreign keys form a cycle of NOT NULL, non-deferrable columns",
    ),
];

/// Checks ids, references, keys, names and cycles across the whole project.
pub fn validate(project: &Project) -> Vec<Diagnostic> {
    let mut v = Validator::new(project);
    v.check_duplicate_ids();
    v.check_references();
    v.check_keys();
    v.check_duplicate_names();
    v.check_empty_names();
    v.check_enum_values();
    v.check_cycles();
    v.diags
}

#[derive(Clone, Copy)]
enum Where<'a> {
    Entity(&'a Entity),
    File(&'static str),
}

struct Validator<'a> {
    project: &'a Project,
    paths: EntityPaths,
    fields: HashMap<Id, (&'a Entity, &'a Field)>,
    entities: HashMap<Id, &'a Entity>,
    enums: HashSet<Id>,
    namespaces: HashSet<Id>,
    diags: Vec<Diagnostic>,
}

fn walk_fields<'a>(fields: &'a [Field], prefix: &str, f: &mut dyn FnMut(&'a Field, &str)) {
    for (i, field) in fields.iter().enumerate() {
        let path = format!("{prefix}[{i}]");
        f(field, &path);
        walk_fields(&field.children, &format!("{path}.children"), f);
    }
}

fn find_field<'a>(fields: &'a [Field], prefix: &str, id: Id) -> Option<(&'a Field, String)> {
    for (i, field) in fields.iter().enumerate() {
        let path = format!("{prefix}[{i}]");
        if field.id == id {
            return Some((field, path));
        }
        if let Some(found) = find_field(&field.children, &format!("{path}.children"), id) {
            return Some(found);
        }
    }
    None
}

fn is_blank(name: &str) -> bool {
    name.trim().is_empty()
}

/// Indices of items whose name already occurred earlier.
fn duplicate_indices<'n>(names: impl Iterator<Item = &'n str>) -> Vec<usize> {
    let mut seen = HashSet::new();
    names
        .enumerate()
        .filter(|(_, n)| !seen.insert(*n))
        .map(|(i, _)| i)
        .collect()
}

/// Types are compatible if they only differ in `Text.max_len`.
fn normalize(ty: &LogicalType) -> LogicalType {
    match ty {
        LogicalType::Text { .. } => LogicalType::Text { max_len: None },
        LogicalType::Array { item } => LogicalType::Array {
            item: Box::new(normalize(item)),
        },
        LogicalType::Union { variants } => LogicalType::Union {
            variants: variants.iter().map(normalize).collect(),
        },
        other => other.clone(),
    }
}

fn same_family(a: &LogicalType, b: &LogicalType) -> bool {
    use LogicalType::*;
    matches!(
        (a, b),
        (Int { .. }, Int { .. })
            | (Decimal { .. }, Decimal { .. })
            | (Float { .. }, Float { .. })
            | (Time { .. }, Time { .. })
            | (Timestamp { .. }, Timestamp { .. })
    )
}

fn is_deferrable(fk: &ForeignKey) -> bool {
    fk.extensions
        .0
        .values()
        .any(|x| x.data.get("deferrable") == Some(&serde_json::Value::Bool(true)))
}

impl<'a> Validator<'a> {
    fn new(project: &'a Project) -> Self {
        let mut fields = HashMap::new();
        for e in &project.entities {
            walk_fields(&e.fields, "", &mut |f, _| {
                fields.entry(f.id).or_insert((e, f));
            });
        }
        Validator {
            project,
            paths: EntityPaths::new(project),
            fields,
            entities: project.entities.iter().map(|e| (e.id, e)).collect(),
            enums: project
                .types
                .iter()
                .filter(|t| matches!(t.kind, TypeKind::Enum { .. }))
                .map(|t| t.id)
                .collect(),
            namespaces: project.namespaces.iter().map(|n| n.id).collect(),
            diags: Vec::new(),
        }
    }

    /// The field `id` if it belongs to `owner`.
    fn field_of<'o>(&self, id: &Id, owner: &'o Entity) -> Option<&'o Field>
    where
        'a: 'o,
    {
        match self.fields.get(id) {
            Some((e, f)) if e.id == owner.id => Some(*f),
            Some(_) => find_field(&owner.fields, "", *id).map(|(f, _)| f),
            None => None,
        }
    }

    fn diag(
        &self,
        rule: &str,
        severity: Severity,
        message: String,
        target: Id,
        at: Where<'_>,
        path: String,
    ) -> Diagnostic {
        let mut d = Diagnostic::new(rule, severity, message)
            .with_target(target)
            .with_json_path(path);
        d.file = match at {
            Where::Entity(e) => self.paths.get(e.id).map(str::to_owned),
            Where::File(f) => Some(f.to_owned()),
        };
        d
    }

    fn error(&mut self, rule: &str, message: String, target: Id, at: Where<'_>, path: String) {
        let d = self.diag(rule, Severity::Error, message, target, at, path);
        self.diags.push(d);
    }

    fn unknown(&mut self, target: Id, what: &str, id: Id, at: Where<'_>, path: String) {
        self.error(
            UNKNOWN_REFERENCE,
            format!("Unknown {what} {id} referenced by {target}"),
            target,
            at,
            path,
        );
    }

    // --- DB-VAL-001 ---------------------------------------------------------------

    fn check_duplicate_ids(&mut self) {
        enum Src<'a> {
            Namespace(&'a Namespace),
            Type(&'a TypeDef),
            Entity(&'a Entity),
            Field(&'a Entity, &'a Field),
            PrimaryKey(&'a Entity),
            UniqueKey(&'a Entity),
            ForeignKey(&'a Entity, &'a ForeignKey),
            Check(&'a Entity, &'a databee_model::Check),
            Index(&'a Entity, &'a Index),
            Domain(&'a Domain),
        }
        impl Src<'_> {
            fn describe(&self) -> String {
                match self {
                    Src::Namespace(n) => format!("namespace `{}`", n.name),
                    Src::Type(t) => format!("type `{}`", t.name),
                    Src::Entity(e) => format!("entity `{}`", e.name),
                    Src::Field(e, f) => format!("field `{}.{}`", e.name, f.name),
                    Src::PrimaryKey(e) | Src::UniqueKey(e) => {
                        format!("key of entity `{}`", e.name)
                    }
                    Src::ForeignKey(_, fk) => format!("foreign key `{}`", fk.name),
                    Src::Check(_, c) => format!("check `{}`", c.name),
                    Src::Index(_, i) => format!("index `{}`", i.name),
                    Src::Domain(d) => format!("domain `{}`", d.name),
                }
            }

            fn location(&self, v: &Validator<'_>, id: Id) -> (Where<'_>, String) {
                let pos = |found: Option<usize>| found.unwrap_or(0);
                match self {
                    Src::Namespace(_) => (
                        Where::File(NAMESPACES_PATH),
                        format!(
                            "$.namespaces[{}].id",
                            pos(v.project.namespaces.iter().position(|n| n.id == id))
                        ),
                    ),
                    Src::Type(_) => (
                        Where::File(TYPES_PATH),
                        format!(
                            "$.types[{}].id",
                            pos(v.project.types.iter().position(|t| t.id == id))
                        ),
                    ),
                    Src::Entity(e) => (Where::Entity(e), "$.id".to_owned()),
                    Src::Field(e, _) => {
                        let path = find_field(&e.fields, "$.fields", id)
                            .map(|(_, p)| p)
                            .unwrap_or_default();
                        (Where::Entity(e), format!("{path}.id"))
                    }
                    Src::PrimaryKey(e) => (Where::Entity(e), "$.primary_key.id".to_owned()),
                    Src::UniqueKey(e) => (
                        Where::Entity(e),
                        format!(
                            "$.unique_keys[{}].id",
                            pos(e.unique_keys.iter().position(|k| k.id == id))
                        ),
                    ),
                    Src::ForeignKey(e, _) => (
                        Where::Entity(e),
                        format!(
                            "$.foreign_keys[{}].id",
                            pos(e.foreign_keys.iter().position(|k| k.id == id))
                        ),
                    ),
                    Src::Check(e, _) => (
                        Where::Entity(e),
                        format!(
                            "$.checks[{}].id",
                            pos(e.checks.iter().position(|k| k.id == id))
                        ),
                    ),
                    Src::Index(e, _) => (
                        Where::Entity(e),
                        format!(
                            "$.indexes[{}].id",
                            pos(e.indexes.iter().position(|k| k.id == id))
                        ),
                    ),
                    Src::Domain(_) => (
                        Where::File(DOMAINS_PATH),
                        format!("$.domains[{}].id", pos(self_domain_position(v.project, id))),
                    ),
                }
            }
        }
        fn self_domain_position(project: &Project, id: Id) -> Option<usize> {
            project
                .domains
                .as_ref()?
                .domains
                .iter()
                .position(|d| d.id == id)
        }

        let p = self.project;
        let mut seen: HashMap<Id, Src<'a>> = HashMap::with_capacity(p.entities.len() * 8);
        let mut dups: Vec<(Id, Src<'a>, String)> = Vec::new();
        let mut add = |id: Id, src: Src<'a>| {
            if let Some(first) = seen.get(&id) {
                dups.push((id, src, first.describe()));
            } else {
                seen.insert(id, src);
            }
        };
        for ns in &p.namespaces {
            add(ns.id, Src::Namespace(ns));
        }
        for t in &p.types {
            add(t.id, Src::Type(t));
        }
        for e in &p.entities {
            add(e.id, Src::Entity(e));
            walk_fields(&e.fields, "", &mut |f, _| add(f.id, Src::Field(e, f)));
            if let Some(k) = &e.primary_key {
                add(k.id, Src::PrimaryKey(e));
            }
            for k in &e.unique_keys {
                add(k.id, Src::UniqueKey(e));
            }
            for fk in &e.foreign_keys {
                add(fk.id, Src::ForeignKey(e, fk));
            }
            for c in &e.checks {
                add(c.id, Src::Check(e, c));
            }
            for i in &e.indexes {
                add(i.id, Src::Index(e, i));
            }
        }
        for d in p.domains.iter().flat_map(|o| &o.domains) {
            add(d.id, Src::Domain(d));
        }
        for (id, src, first) in dups {
            let (at, path) = src.location(self, id);
            let message = format!(
                "Duplicate id {id}: {} reuses the id of {first}",
                src.describe()
            );
            self.error(DUPLICATE_ID, message, id, at, path);
        }
    }

    // --- DB-VAL-002 and DB-VAL-004 -----------------------------------------------

    fn check_type_refs(&mut self, ty: &LogicalType, owner: Id, at: Where<'_>, path: &str) {
        match ty {
            LogicalType::Enum { type_id } if !self.enums.contains(type_id) => {
                self.unknown(owner, "type", *type_id, at, format!("{path}.type_id"));
            }
            LogicalType::Array { item } => {
                self.check_type_refs(item, owner, at, &format!("{path}.item"));
            }
            LogicalType::Union { variants } => {
                for (i, v) in variants.iter().enumerate() {
                    self.check_type_refs(v, owner, at, &format!("{path}.variants[{i}]"));
                }
            }
            _ => {}
        }
    }

    /// Reports ids that are not fields of `owner`: unknown ids as DB-VAL-002,
    /// fields of another entity as DB-VAL-004.
    #[allow(clippy::too_many_arguments)]
    fn check_owned_fields(
        &mut self,
        owner: &Entity,
        at: &Entity,
        target: Id,
        ids: &[Id],
        what: &str,
        path: &dyn Fn(usize) -> String,
    ) {
        for (j, id) in ids.iter().enumerate() {
            if self.field_of(id, owner).is_some() {
                continue;
            }
            match self.fields.get(id) {
                Some((other, _)) => {
                    let message = format!(
                        "{what} uses field {id}, which belongs to entity `{}` instead of `{}`",
                        other.name, owner.name
                    );
                    self.error(KEY_FIELD_OWNER, message, target, Where::Entity(at), path(j));
                }
                None => self.unknown(target, "field", *id, Where::Entity(at), path(j)),
            }
        }
    }

    fn check_references(&mut self) {
        let project = self.project;
        for (i, t) in project.types.iter().enumerate() {
            if !self.namespaces.contains(&t.namespace) {
                self.unknown(
                    t.id,
                    "namespace",
                    t.namespace,
                    Where::File(TYPES_PATH),
                    format!("$.types[{i}].namespace"),
                );
            }
            if let TypeKind::Domain { base, .. } = &t.kind {
                self.check_type_refs(
                    base,
                    t.id,
                    Where::File(TYPES_PATH),
                    &format!("$.types[{i}].base"),
                );
            }
        }

        for e in &project.entities {
            let at = Where::Entity(e);
            if !self.namespaces.contains(&e.namespace) {
                self.unknown(e.id, "namespace", e.namespace, at, "$.namespace".into());
            }
            let mut typed = Vec::new();
            walk_fields(&e.fields, "$.fields", &mut |f, path| {
                typed.push((f, format!("{path}.type")));
            });
            for (f, path) in typed {
                self.check_type_refs(&f.ty, f.id, at, &path);
            }
            if let Some(k) = &e.primary_key {
                self.check_owned_fields(e, e, k.id, &k.fields, "Primary key", &|j| {
                    format!("$.primary_key.fields[{j}]")
                });
            }
            for (i, k) in e.unique_keys.iter().enumerate() {
                self.check_owned_fields(e, e, k.id, &k.fields, "Unique key", &|j| {
                    format!("$.unique_keys[{i}].fields[{j}]")
                });
            }
            for (i, fk) in e.foreign_keys.iter().enumerate() {
                let base = format!("$.foreign_keys[{i}]");
                self.check_owned_fields(e, e, fk.id, &fk.fields, "Foreign key", &|j| {
                    format!("{base}.fields[{j}]")
                });
                match self.entities.get(&fk.target_entity).copied() {
                    None => self.unknown(
                        fk.id,
                        "entity",
                        fk.target_entity,
                        at,
                        format!("{base}.target_entity"),
                    ),
                    Some(target) => self.check_owned_fields(
                        target,
                        e,
                        fk.id,
                        &fk.target_fields,
                        "Foreign key target",
                        &|j| format!("{base}.target_fields[{j}]"),
                    ),
                }
            }
            for (i, index) in e.indexes.iter().enumerate() {
                for (j, part) in index.parts.iter().enumerate() {
                    if let IndexPart::Field(id) = part {
                        self.check_owned_fields(
                            e,
                            e,
                            index.id,
                            std::slice::from_ref(id),
                            "Index",
                            &|_| format!("$.indexes[{i}].parts[{j}].field"),
                        );
                    }
                }
            }
        }

        for (i, d) in project.domains.iter().flat_map(|o| &o.domains).enumerate() {
            for (j, id) in d.entities.iter().enumerate() {
                if !self.entities.contains_key(id) {
                    self.unknown(
                        d.id,
                        "entity",
                        *id,
                        Where::File(DOMAINS_PATH),
                        format!("$.domains[{i}].entities[{j}]"),
                    );
                }
            }
        }
    }

    // --- DB-VAL-005 to 008 --------------------------------------------------------

    fn check_keys(&mut self) {
        for e in &self.project.entities {
            if let Some(pk) = &e.primary_key {
                for id in &pk.fields {
                    let Some((f, path)) = find_field(&e.fields, "$.fields", *id) else {
                        continue;
                    };
                    if !f.nullable {
                        continue;
                    }
                    let path = format!("{path}.nullable");
                    let mut d = self.diag(
                        PRIMARY_KEY_NULLABLE,
                        Severity::Error,
                        format!(
                            "Primary key field `{}.{}` must not be nullable",
                            e.name, f.name
                        ),
                        f.id,
                        Where::Entity(e),
                        path.clone(),
                    );
                    if let Some(file) = &d.file {
                        d.fix = Some(Fix::Patch {
                            file: file.clone(),
                            ops: vec![PatchOp::Replace {
                                path: json_path_to_pointer(&path),
                                value: serde_json::Value::Bool(false),
                            }],
                        });
                    }
                    self.diags.push(d);
                }
            }
            for (i, fk) in e.foreign_keys.iter().enumerate() {
                self.check_foreign_key(e, i, fk);
            }
        }
    }

    fn check_foreign_key(&mut self, e: &'a Entity, i: usize, fk: &'a ForeignKey) {
        let base = format!("$.foreign_keys[{i}]");
        let at = Where::Entity(e);
        if fk.fields.is_empty() || fk.fields.len() != fk.target_fields.len() {
            let message = format!(
                "Foreign key `{}` has {} source and {} target fields",
                fk.name,
                fk.fields.len(),
                fk.target_fields.len()
            );
            self.error(FOREIGN_KEY_ARITY, message, fk.id, at, base);
            return;
        }
        let Some(target) = self.entities.get(&fk.target_entity).copied() else {
            return;
        };
        // A reference found in data (document databases) does not have to be typed like a
        // constraint: the field may hold other types besides the key.
        if fk.meta.origin == Origin::Inferred {
            return;
        }
        let pairs: Option<Vec<(&Field, &Field)>> = fk
            .fields
            .iter()
            .zip(&fk.target_fields)
            .map(|(s, t)| Some((self.field_of(s, e)?, self.field_of(t, target)?)))
            .collect();
        let Some(pairs) = pairs else { return };

        for (j, (source, dest)) in pairs.iter().enumerate() {
            if normalize(&source.ty) != normalize(&dest.ty) {
                let message = format!(
                    "Foreign key `{}`: type of `{}.{}` is not compatible with `{}.{}`",
                    fk.name, e.name, source.name, target.name, dest.name
                );
                // Same family with different width or precision (e.g. int4 -> int8) is valid
                // in PostgreSQL, so it is only a warning.
                let severity = if same_family(&source.ty, &dest.ty) {
                    Severity::Warning
                } else {
                    Severity::Error
                };
                let d = self.diag(
                    FOREIGN_KEY_TYPE,
                    severity,
                    message,
                    fk.id,
                    at,
                    format!("{base}.fields[{j}]"),
                );
                self.diags.push(d);
            }
        }

        let wanted = sorted(&fk.target_fields);
        let is_key = target
            .primary_key
            .iter()
            .chain(&target.unique_keys)
            .any(|k| sorted(&k.fields) == wanted)
            || target.indexes.iter().any(|ix| {
                ix.unique
                    && ix.predicate.is_none()
                    && ix
                        .parts
                        .iter()
                        .map(|p| match p {
                            IndexPart::Field(id) => Some(*id),
                            IndexPart::Expr(_) => None,
                        })
                        .collect::<Option<Vec<_>>>()
                        .is_some_and(|ids| sorted(&ids) == wanted)
            });
        if !is_key {
            let names: Vec<&str> = pairs.iter().map(|(_, d)| d.name.as_str()).collect();
            let message = format!(
                "Foreign key `{}` targets ({}) of `{}`, which is neither its primary key nor a unique key",
                fk.name,
                names.join(", "),
                target.name
            );
            self.error(
                FOREIGN_KEY_TARGET,
                message,
                fk.id,
                at,
                format!("{base}.target_fields"),
            );
        }
    }

    // --- DB-VAL-003 and DB-VAL-009 ------------------------------------------------

    fn check_duplicate_names(&mut self) {
        let project = self.project;
        for i in duplicate_indices(project.namespaces.iter().map(|n| n.name.as_str())) {
            let n = &project.namespaces[i];
            self.error(
                DUPLICATE_NAME,
                format!("Duplicate namespace name `{}` in project", n.name),
                n.id,
                Where::File(NAMESPACES_PATH),
                format!("$.namespaces[{i}].name"),
            );
        }
        let ns_names: HashMap<Id, &str> = project
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.as_str()))
            .collect();

        let mut seen = HashSet::new();
        for (i, t) in project.types.iter().enumerate() {
            if ns_names.contains_key(&t.namespace) && !seen.insert((t.namespace, t.name.as_str())) {
                self.error(
                    DUPLICATE_NAME,
                    format!(
                        "Duplicate type name `{}` in namespace `{}`",
                        t.name, ns_names[&t.namespace]
                    ),
                    t.id,
                    Where::File(TYPES_PATH),
                    format!("$.types[{i}].name"),
                );
            }
        }
        let mut seen = HashSet::new();
        for e in &project.entities {
            if ns_names.contains_key(&e.namespace) && !seen.insert((e.namespace, e.name.as_str())) {
                self.error(
                    DUPLICATE_NAME,
                    format!(
                        "Duplicate entity name `{}` in namespace `{}`",
                        e.name, ns_names[&e.namespace]
                    ),
                    e.id,
                    Where::Entity(e),
                    "$.name".into(),
                );
            }
        }

        for e in &project.entities {
            let scope = format!("entity `{}`", e.name);
            self.check_field_names(e, &e.fields, "$.fields", &scope);

            // (name, id, path) of every constraint, in a stable order.
            let mut constraints: Vec<(&str, Id, String)> = Vec::new();
            if let Some(Key {
                name: Some(n), id, ..
            }) = &e.primary_key
            {
                constraints.push((n, *id, "$.primary_key.name".into()));
            }
            for (i, k) in e.unique_keys.iter().enumerate() {
                if let Some(n) = &k.name {
                    constraints.push((n, k.id, format!("$.unique_keys[{i}].name")));
                }
            }
            for (i, k) in e.foreign_keys.iter().enumerate() {
                constraints.push((&k.name, k.id, format!("$.foreign_keys[{i}].name")));
            }
            for (i, c) in e.checks.iter().enumerate() {
                constraints.push((&c.name, c.id, format!("$.checks[{i}].name")));
            }
            for i in duplicate_indices(constraints.iter().map(|c| c.0)) {
                let (name, id, path) = &constraints[i];
                self.error(
                    DUPLICATE_NAME,
                    format!("Duplicate constraint name `{name}` in {scope}"),
                    *id,
                    Where::Entity(e),
                    path.clone(),
                );
            }
            for i in duplicate_indices(e.indexes.iter().map(|x| x.name.as_str())) {
                let ix = &e.indexes[i];
                self.error(
                    DUPLICATE_NAME,
                    format!("Duplicate index name `{}` in {scope}", ix.name),
                    ix.id,
                    Where::Entity(e),
                    format!("$.indexes[{i}].name"),
                );
            }
        }
    }

    fn check_field_names(&mut self, e: &Entity, fields: &[Field], prefix: &str, scope: &str) {
        for i in duplicate_indices(fields.iter().map(|f| f.name.as_str())) {
            let f = &fields[i];
            self.error(
                DUPLICATE_NAME,
                format!("Duplicate field name `{}` in {scope}", f.name),
                f.id,
                Where::Entity(e),
                format!("{prefix}[{i}].name"),
            );
        }
        for (i, f) in fields.iter().enumerate() {
            if !f.children.is_empty() {
                self.check_field_names(
                    e,
                    &f.children,
                    &format!("{prefix}[{i}].children"),
                    &format!("{scope}.{}", f.name),
                );
            }
        }
    }

    fn check_empty_names(&mut self) {
        let project = self.project;
        let report = |v: &mut Self, what: &str, id: Id, at: Where<'_>, path: String| {
            v.error(
                EMPTY_NAME,
                format!("The name of {what} must not be empty"),
                id,
                at,
                path,
            );
        };
        for (i, n) in project.namespaces.iter().enumerate() {
            if is_blank(&n.name) {
                report(
                    self,
                    "a namespace",
                    n.id,
                    Where::File(NAMESPACES_PATH),
                    format!("$.namespaces[{i}].name"),
                );
            }
        }
        for (i, t) in project.types.iter().enumerate() {
            if is_blank(&t.name) {
                report(
                    self,
                    "a type",
                    t.id,
                    Where::File(TYPES_PATH),
                    format!("$.types[{i}].name"),
                );
            }
        }
        for (i, d) in project.domains.iter().flat_map(|o| &o.domains).enumerate() {
            if is_blank(&d.name) {
                report(
                    self,
                    "a domain",
                    d.id,
                    Where::File(DOMAINS_PATH),
                    format!("$.domains[{i}].name"),
                );
            }
        }
        for e in &project.entities {
            let at = Where::Entity(e);
            if is_blank(&e.name) {
                report(self, "an entity", e.id, at, "$.name".into());
            }
            let mut blank_fields = Vec::new();
            walk_fields(&e.fields, "$.fields", &mut |f, path| {
                if is_blank(&f.name) {
                    blank_fields.push((f.id, format!("{path}.name")));
                }
            });
            for (id, path) in blank_fields {
                report(self, "a field", id, at, path);
            }
            if let Some(k) = &e.primary_key
                && k.name.as_deref().is_some_and(is_blank)
            {
                report(self, "a key", k.id, at, "$.primary_key.name".into());
            }
            for (i, k) in e.unique_keys.iter().enumerate() {
                if k.name.as_deref().is_some_and(is_blank) {
                    report(self, "a key", k.id, at, format!("$.unique_keys[{i}].name"));
                }
            }
            for (i, k) in e.foreign_keys.iter().enumerate() {
                if is_blank(&k.name) {
                    report(
                        self,
                        "a foreign key",
                        k.id,
                        at,
                        format!("$.foreign_keys[{i}].name"),
                    );
                }
            }
            for (i, c) in e.checks.iter().enumerate() {
                if is_blank(&c.name) {
                    report(self, "a check", c.id, at, format!("$.checks[{i}].name"));
                }
            }
            for (i, x) in e.indexes.iter().enumerate() {
                if is_blank(&x.name) {
                    report(self, "an index", x.id, at, format!("$.indexes[{i}].name"));
                }
            }
        }
    }

    // --- DB-VAL-010 ---------------------------------------------------------------

    fn check_enum_values(&mut self) {
        for (i, t) in self.project.types.iter().enumerate() {
            let TypeKind::Enum { values } = &t.kind else {
                continue;
            };
            let mut seen = HashSet::new();
            for (j, value) in values.iter().enumerate() {
                let problem = if value.is_empty() {
                    Some(format!("Enum `{}` has an empty value", t.name))
                } else if !seen.insert(value.as_str()) {
                    Some(format!(
                        "Enum `{}` has the duplicate value `{value}`",
                        t.name
                    ))
                } else {
                    None
                };
                if let Some(message) = problem {
                    self.error(
                        ENUM_VALUE,
                        message,
                        t.id,
                        Where::File(TYPES_PATH),
                        format!("$.types[{i}].values[{j}]"),
                    );
                }
            }
        }
    }

    // --- DB-VAL-011 ---------------------------------------------------------------

    fn check_cycles(&mut self) {
        let entities = &self.project.entities;
        let index: HashMap<Id, usize> = entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id, i))
            .collect();
        // Edges: (target entity index, foreign key index).
        let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); entities.len()];
        for (i, e) in entities.iter().enumerate() {
            for (k, fk) in e.foreign_keys.iter().enumerate() {
                let Some(&target) = index.get(&fk.target_entity) else {
                    continue;
                };
                let all_required = !fk.fields.is_empty()
                    && fk
                        .fields
                        .iter()
                        .all(|id| self.field_of(id, e).is_some_and(|f| !f.nullable));
                // An inferred reference is never enforced, so it cannot deadlock inserts.
                if all_required && !is_deferrable(fk) && fk.meta.origin != Origin::Inferred {
                    adj[i].push((target, k));
                }
            }
        }

        for scc in strongly_connected(&adj) {
            let first = *scc.iter().min().expect("components are not empty");
            let self_loop = scc.len() == 1 && adj[first].iter().any(|(t, _)| *t == first);
            if scc.len() == 1 && !self_loop {
                continue;
            }
            let members: HashSet<usize> = scc.iter().copied().collect();
            let mut sorted_members = scc.clone();
            sorted_members.sort_unstable();
            let names: Vec<String> = sorted_members
                .iter()
                .take(5)
                .map(|i| format!("`{}`", entities[*i].name))
                .collect();
            let more = sorted_members.len().saturating_sub(5);
            let list = if more > 0 {
                format!("{} and {more} more", names.join(", "))
            } else {
                names.join(", ")
            };
            let fk_index = adj[first]
                .iter()
                .find(|(t, _)| members.contains(t))
                .map(|(_, k)| *k)
                .expect("component members have an edge into the component");
            let e = &entities[first];
            let d = self.diag(
                FOREIGN_KEY_CYCLE,
                Severity::Warning,
                format!(
                    "Foreign keys between {list} form a cycle of NOT NULL, non-deferrable columns; no row can be inserted"
                ),
                e.id,
                Where::Entity(e),
                format!("$.foreign_keys[{fk_index}]"),
            );
            self.diags.push(d);
        }
    }
}

fn sorted(ids: &[Id]) -> Vec<Id> {
    let mut v = ids.to_vec();
    v.sort_unstable();
    v
}

/// Tarjan's algorithm without recursion.
fn strongly_connected(adj: &[Vec<(usize, usize)>]) -> Vec<Vec<usize>> {
    let n = adj.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut counter = 0;
    let mut out = Vec::new();
    for start in 0..n {
        if index[start] != usize::MAX {
            continue;
        }
        index[start] = counter;
        low[start] = counter;
        counter += 1;
        stack.push(start);
        on_stack[start] = true;
        let mut calls: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some(&(v, next)) = calls.last() {
            if next < adj[v].len() {
                calls.last_mut().expect("non-empty").1 += 1;
                let w = adj[v][next].0;
                if index[w] == usize::MAX {
                    index[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    calls.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                calls.pop();
                if low[v] == index[v] {
                    let mut component = Vec::new();
                    loop {
                        let w = stack.pop().expect("v is on the stack");
                        on_stack[w] = false;
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    out.push(component);
                }
                if let Some(&(parent, _)) = calls.last() {
                    low[parent] = low[parent].min(low[v]);
                }
            }
        }
    }
    out
}
