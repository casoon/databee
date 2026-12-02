//! Language-neutral view of the model that every generator starts from.

use std::collections::BTreeMap;

use databee_model::{
    Diagnostic, Entity, EntityKind, EntityPaths, Field, ForeignKey, Id, LogicalType, Project,
    Severity, TYPES_PATH, TypeDef, TypeKind,
};
use serde_json::Value;

use crate::names::{Case, convert, plural};
use crate::{NESTED_FIELDS, NOT_GENERATED};

pub(crate) struct EnumIr<'a> {
    pub def: &'a TypeDef,
    pub ns: &'a str,
    pub values: &'a [String],
    /// Position in `Project::types`, for JSON paths.
    pub index: usize,
}

impl EnumIr<'_> {
    pub fn diag(&self, rule: &str, severity: Severity, msg: String) -> Diagnostic {
        Diagnostic::new(rule, severity, msg)
            .with_target(self.def.id)
            .with_file(TYPES_PATH)
            .with_json_path(format!("$.types[{}]", self.index))
    }
}

pub(crate) struct EntIr<'a> {
    pub e: &'a Entity,
    pub ns: &'a str,
    /// Project file of the entity.
    pub file: String,
}

impl EntIr<'_> {
    pub fn diag(&self, rule: &str, target: Id, path: String, msg: String) -> Diagnostic {
        Diagnostic::new(rule, Severity::Warning, msg)
            .with_target(target)
            .with_file(self.file.clone())
            .with_json_path(path)
    }

    pub fn field(&self, id: Id) -> Option<&Field> {
        self.e.fields.iter().find(|f| f.id == id)
    }
}

pub(crate) struct Ir<'a> {
    pub project: &'a Project,
    /// Enums sorted by namespace and name.
    pub enums: Vec<EnumIr<'a>>,
    /// Tables sorted by namespace and name.
    pub entities: Vec<EntIr<'a>>,
    /// Problems found while building, reported by every language.
    pub diags: Vec<Diagnostic>,
    enum_pos: BTreeMap<Id, usize>,
    ent_pos: BTreeMap<Id, usize>,
}

impl<'a> Ir<'a> {
    pub fn new(project: &'a Project) -> Self {
        let ns: BTreeMap<Id, &str> = project
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.as_str()))
            .collect();
        let ns_of = |id: &Id| ns.get(id).copied().unwrap_or("?");
        let paths = EntityPaths::new(project);
        let mut diags = Vec::new();

        let mut enums = Vec::new();
        for (index, def) in project.types.iter().enumerate() {
            match &def.kind {
                TypeKind::Enum { values } if values.is_empty() => diags.push(
                    Diagnostic::new(
                        NOT_GENERATED,
                        Severity::Warning,
                        format!(
                            "enum {} has no values and is not generated; its columns are generated as text",
                            def.name
                        ),
                    )
                    .with_target(def.id)
                    .with_file(TYPES_PATH)
                    .with_json_path(format!("$.types[{index}]")),
                ),
                TypeKind::Enum { values } => enums.push(EnumIr {
                    def,
                    ns: ns_of(&def.namespace),
                    values,
                    index,
                }),
                TypeKind::Domain { .. } => diags.push(
                    Diagnostic::new(
                        NOT_GENERATED,
                        Severity::Warning,
                        format!(
                            "domain {} is not generated",
                            def.name
                        ),
                    )
                    .with_target(def.id)
                    .with_file(TYPES_PATH)
                    .with_json_path(format!("$.types[{index}]")),
                ),
            }
        }
        enums.sort_by(|a, b| (a.ns, &a.def.name, a.def.id).cmp(&(b.ns, &b.def.name, b.def.id)));

        let mut entities = Vec::new();
        for e in &project.entities {
            let file = paths.get(e.id).unwrap_or("").to_owned();
            let ent = EntIr {
                e,
                ns: ns_of(&e.namespace),
                file,
            };
            if e.kind != EntityKind::Table {
                diags.push(ent.diag(
                    NOT_GENERATED,
                    e.id,
                    "$".into(),
                    format!("collection {} is not generated (only tables are)", e.name),
                ));
                continue;
            }
            for (i, f) in e.fields.iter().enumerate() {
                if !f.children.is_empty() {
                    diags.push(ent.diag(
                        NESTED_FIELDS,
                        f.id,
                        format!("$.fields[{i}]"),
                        format!(
                            "column {}.{}: nested fields are not generated",
                            e.name, f.name
                        ),
                    ));
                }
            }
            entities.push(ent);
        }
        entities.sort_by(|a, b| (a.ns, &a.e.name, a.e.id).cmp(&(b.ns, &b.e.name, b.e.id)));

        let enum_pos = enums
            .iter()
            .enumerate()
            .map(|(i, e)| (e.def.id, i))
            .collect();
        let ent_pos = entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.e.id, i))
            .collect();
        Ir {
            project,
            enums,
            entities,
            diags,
            enum_pos,
            ent_pos,
        }
    }

    /// The shape of a column; enums that are not generated fall back.
    pub fn shape(&self, field: &Field) -> Shape {
        self.resolve(shape_of(field))
    }

    fn resolve(&self, shape: Shape) -> Shape {
        match shape {
            Shape::Enum(id) if self.enum_index(id).is_none() => Shape::Fallback {
                pg: self
                    .project
                    .types
                    .iter()
                    .find(|t| t.id == id)
                    .map_or_else(|| "enum".to_owned(), |t| t.name.clone()),
                real: false,
            },
            Shape::Array(item) => match self.resolve(*item) {
                Shape::Fallback { pg, real } => Shape::Fallback {
                    pg: format!("{pg}[]"),
                    real,
                },
                inner => Shape::Array(Box::new(inner)),
            },
            other => other,
        }
    }

    pub fn enum_index(&self, id: Id) -> Option<usize> {
        self.enum_pos.get(&id).copied()
    }

    pub fn entity_index(&self, id: Id) -> Option<usize> {
        self.ent_pos.get(&id).copied()
    }

    /// Namespaces that hold at least one generated object, by name.
    pub fn namespaces(&self) -> Vec<&'a str> {
        let mut v: Vec<&str> = self
            .enums
            .iter()
            .map(|e| e.ns)
            .chain(self.entities.iter().map(|e| e.ns))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The model's foreign keys as relationships between generated entities. Keys that
    /// point at an object that is not generated are reported and left out.
    pub fn relations(&self, diags: &mut Vec<Diagnostic>) -> Vec<Rel<'_>> {
        let mut out: Vec<Rel<'_>> = Vec::new();
        for (child, ent) in self.entities.iter().enumerate() {
            for (fk_index, fk) in ent.e.foreign_keys.iter().enumerate() {
                let path = format!("$.foreign_keys[{fk_index}]");
                if fk.is_inferred() {
                    diags.push(ent.diag(
                        crate::FK_SETTING,
                        fk.id,
                        path,
                        format!(
                            "relationship {} is inferred from data, not a constraint: it is not generated",
                            fk.name
                        ),
                    ));
                    continue;
                }
                let Some(parent) = self.entity_index(fk.target_entity) else {
                    diags.push(ent.diag(
                        crate::FK_SETTING,
                        fk.id,
                        path,
                        format!(
                            "foreign key {} is not generated: its target is not a generated table",
                            fk.name
                        ),
                    ));
                    continue;
                };
                let target = &self.entities[parent];
                let cols: Option<Vec<&Field>> = fk.fields.iter().map(|i| ent.field(*i)).collect();
                let target_cols: Option<Vec<&Field>> =
                    fk.target_fields.iter().map(|i| target.field(*i)).collect();
                let (Some(cols), Some(target_cols)) = (cols, target_cols) else {
                    continue;
                };
                if cols.is_empty() || cols.len() != target_cols.len() {
                    continue;
                }
                out.push(Rel {
                    child,
                    fk,
                    fk_index,
                    parent,
                    cols,
                    target_cols,
                    forward: String::new(),
                    inverse: String::new(),
                    multi: false,
                });
            }
        }
        let counts: BTreeMap<(usize, usize), usize> =
            out.iter().fold(BTreeMap::new(), |mut m, r| {
                *m.entry((r.child, r.parent)).or_default() += 1;
                m
            });
        for r in &mut out {
            r.multi = counts[&(r.child, r.parent)] > 1;
            let target = convert(&self.entities[r.parent].e.name, Case::Snake);
            let child = plural(&convert(&self.entities[r.child].e.name, Case::Snake));
            let cols: Vec<String> = r
                .cols
                .iter()
                .map(|f| convert(&f.name, Case::Snake))
                .collect();
            let mut forward = if cols.len() == 1 {
                match cols[0].strip_suffix("_id") {
                    Some(stem) if !stem.is_empty() => stem.to_owned(),
                    _ => format!("{}_ref", cols[0]),
                }
            } else {
                target
            };
            if r.multi && cols.len() > 1 {
                forward = format!("{forward}_by_{}", cols.join("_"));
            }
            r.inverse = if r.multi {
                format!("{child}_by_{forward}")
            } else {
                child
            };
            r.forward = forward;
        }
        out
    }
}

/// A foreign key between two generated tables, with base names for both navigation sides
/// (snake case; the languages convert and make them unique).
pub(crate) struct Rel<'a> {
    pub child: usize,
    pub fk: &'a ForeignKey,
    pub fk_index: usize,
    pub parent: usize,
    pub cols: Vec<&'a Field>,
    pub target_cols: Vec<&'a Field>,
    /// Name of the reference on the table that holds the key.
    pub forward: String,
    /// Name of the collection on the referenced table.
    pub inverse: String,
    /// More than one key between the same two tables.
    pub multi: bool,
}

impl Rel<'_> {
    pub fn is_self(&self) -> bool {
        self.child == self.parent
    }
}

/// What a column's type means for code generation, independent of the language.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Shape {
    Bool,
    Int(u8),
    /// Precision and scale; `None` for an unconstrained `numeric`.
    Decimal(Option<(u32, u32)>),
    Float(u8),
    Text {
        len: Option<u32>,
        fixed: bool,
    },
    Bytes,
    Uuid,
    Date,
    Time {
        tz: bool,
        precision: Option<u32>,
    },
    Timestamp {
        tz: bool,
        precision: Option<u32>,
    },
    Interval,
    Json {
        binary: bool,
    },
    Object,
    Enum(Id),
    Array(Box<Shape>),
    /// No mapping; `pg` names the PostgreSQL type. `real` is false if `pg` is only a
    /// description, not a type name PostgreSQL knows.
    Fallback {
        pg: String,
        real: bool,
    },
}

impl Shape {
    pub fn contains_enum(&self) -> bool {
        match self {
            Shape::Enum(_) => true,
            Shape::Array(i) => i.contains_enum(),
            _ => false,
        }
    }

    /// False for a fallback whose `pg` is not a PostgreSQL type name.
    pub fn has_pg_type(&self) -> bool {
        !matches!(self, Shape::Fallback { real: false, .. })
    }

    pub fn fallback_pg(&self) -> Option<&str> {
        match self {
            Shape::Fallback { pg, .. } => Some(pg),
            _ => None,
        }
    }

    /// PostgreSQL type text; `enum_name` resolves an enum to its qualified name.
    pub fn pg_text(&self, enum_name: &dyn Fn(Id) -> String) -> String {
        match self {
            Shape::Bool => "boolean".into(),
            Shape::Int(16) => "smallint".into(),
            Shape::Int(32) => "integer".into(),
            Shape::Int(_) => "bigint".into(),
            Shape::Decimal(Some((p, s))) => format!("numeric({p},{s})"),
            Shape::Decimal(None) => "numeric".into(),
            Shape::Float(b) if *b <= 32 => "real".into(),
            Shape::Float(_) => "double precision".into(),
            Shape::Text { len: None, .. } => "text".into(),
            Shape::Text {
                len: Some(n),
                fixed: true,
            } => format!("character({n})"),
            Shape::Text {
                len: Some(n),
                fixed: false,
            } => format!("character varying({n})"),
            Shape::Bytes => "bytea".into(),
            Shape::Uuid => "uuid".into(),
            Shape::Date => "date".into(),
            Shape::Time { tz, precision } => format!(
                "time{} {} time zone",
                precision.map(|p| format!("({p})")).unwrap_or_default(),
                if *tz { "with" } else { "without" }
            ),
            Shape::Timestamp { tz, precision } => format!(
                "timestamp{} {} time zone",
                precision.map(|p| format!("({p})")).unwrap_or_default(),
                if *tz { "with" } else { "without" }
            ),
            Shape::Interval => "interval".into(),
            Shape::Json { binary: true } | Shape::Object => "jsonb".into(),
            Shape::Json { binary: false } => "json".into(),
            Shape::Enum(id) => enum_name(*id),
            Shape::Array(item) => format!("{}[]", item.pg_text(enum_name)),
            Shape::Fallback { pg, .. } => pg.clone(),
        }
    }
}

pub(crate) fn pg(ext: &databee_model::Extensions) -> Option<&Value> {
    ext.0.get("postgres").map(|e| &e.data)
}

pub(crate) fn pg_str<'a>(ext: &'a databee_model::Extensions, key: &str) -> Option<&'a str> {
    pg(ext)?.get(key)?.as_str()
}

pub(crate) fn pg_bool(ext: &databee_model::Extensions, key: &str) -> bool {
    pg(ext)
        .and_then(|d| d.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub(crate) fn shape_of(field: &Field) -> Shape {
    shape(&field.ty, pg(&field.extensions))
}

fn shape(ty: &LogicalType, ext: Option<&Value>) -> Shape {
    let ext_type = ext
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let precision = ext
        .and_then(|e| e.get("precision"))
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok());
    match ty {
        LogicalType::Bool => Shape::Bool,
        LogicalType::Int { bits } => Shape::Int(u8::from(*bits)),
        LogicalType::Decimal { precision, scale } => Shape::Decimal(Some((*precision, *scale))),
        LogicalType::Float { bits } => Shape::Float(*bits),
        LogicalType::Text { max_len } => Shape::Text {
            len: *max_len,
            fixed: ext_type
                .as_deref()
                .is_some_and(|t| t.starts_with("character(")),
        },
        LogicalType::Bytes => Shape::Bytes,
        LogicalType::Uuid => Shape::Uuid,
        LogicalType::Date => Shape::Date,
        LogicalType::Time { tz } => Shape::Time { tz: *tz, precision },
        LogicalType::Timestamp { tz } => Shape::Timestamp { tz: *tz, precision },
        LogicalType::Interval => Shape::Interval,
        LogicalType::Json => Shape::Json {
            binary: ext_type.as_deref() != Some("json"),
        },
        LogicalType::Object => Shape::Object,
        LogicalType::Enum { type_id } => Shape::Enum(*type_id),
        LogicalType::Array { item } => match shape(item, ext.and_then(|e| e.get("item"))) {
            Shape::Array(_) => Shape::Fallback {
                pg: "multi-dimensional array".into(),
                real: false,
            },
            Shape::Fallback { pg, real } => Shape::Fallback {
                pg: format!("{pg}[]"),
                real,
            },
            inner => Shape::Array(Box::new(inner)),
        },
        LogicalType::Union { .. } => Shape::Fallback {
            pg: "union".into(),
            real: false,
        },
        LogicalType::Native => match ext_type.as_deref() {
            Some("numeric") => Shape::Decimal(None),
            Some("citext" | "name") => Shape::Text {
                len: None,
                fixed: false,
            },
            Some(other) => Shape::Fallback {
                pg: other.to_owned(),
                real: true,
            },
            None => Shape::Fallback {
                pg: "native".into(),
                real: false,
            },
        },
    }
}
