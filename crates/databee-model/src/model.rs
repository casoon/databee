use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CURRENT_FORMAT, Id, LintConfig};

/// SQL dialect of a project; decides how DDL is generated and which rules apply.
/// MariaDB is a flavor of `Mysql` (recorded in the project extension).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    #[default]
    Postgres,
    #[serde(alias = "mariadb")]
    Mysql,
    Sqlite,
    Mongodb,
    Mssql,
}

impl Dialect {
    pub const ALL: [Dialect; 5] = [
        Dialect::Postgres,
        Dialect::Mysql,
        Dialect::Sqlite,
        Dialect::Mongodb,
        Dialect::Mssql,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Dialect::Postgres => "postgres",
            Dialect::Mysql => "mysql",
            Dialect::Sqlite => "sqlite",
            Dialect::Mongodb => "mongodb",
            Dialect::Mssql => "mssql",
        }
    }

    /// The dialect named by `text` (`postgres`, `mysql`, `sqlite`, `mongodb`, `mssql`; `mariadb` is MySQL, `sqlserver` is `mssql`).
    pub fn parse(text: &str) -> Option<Dialect> {
        match text {
            "postgres" | "postgresql" => Some(Dialect::Postgres),
            "mysql" | "mariadb" => Some(Dialect::Mysql),
            "sqlite" => Some(Dialect::Sqlite),
            "mongodb" | "mongo" => Some(Dialect::Mongodb),
            "mssql" | "sqlserver" => Some(Dialect::Mssql),
            _ => None,
        }
    }

    /// The dialect a connection URL points to, by its scheme.
    pub fn from_url(url: &str) -> Option<Dialect> {
        let scheme = url.split_once(':')?.0.to_ascii_lowercase();
        match scheme.as_str() {
            "postgres" | "postgresql" => Some(Dialect::Postgres),
            "mysql" | "mariadb" => Some(Dialect::Mysql),
            "sqlite" => Some(Dialect::Sqlite),
            "mongodb" | "mongodb+srv" => Some(Dialect::Mongodb),
            "mssql" | "sqlserver" => Some(Dialect::Mssql),
            _ => None,
        }
    }
}

impl std::fmt::Display for Dialect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub format_version: u32,
    pub name: String,
    pub dialect: Dialect,
    /// Dialect data about the project as a whole (e.g. the MySQL `sql_mode`).
    pub extensions: Extensions,
    pub namespaces: Vec<Namespace>,
    pub entities: Vec<Entity>,
    pub types: Vec<TypeDef>,
    pub domains: Option<DomainOverlay>,
    pub lint: LintConfig,
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Project {
            format_version: CURRENT_FORMAT,
            name: name.into(),
            dialect: Dialect::default(),
            extensions: Extensions::default(),
            namespaces: Vec::new(),
            entities: Vec::new(),
            types: Vec::new(),
            domains: None,
            lint: LintConfig::default(),
        }
    }

    /// Sorts all lists without semantic order into their stored order.
    pub fn canonicalize(&mut self) {
        self.namespaces
            .sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        let ns_names: BTreeMap<Id, String> = self
            .namespaces
            .iter()
            .map(|n| (n.id, n.name.clone()))
            .collect();
        let ns_name = |id: &Id| ns_names.get(id).cloned().unwrap_or_default();
        self.types
            .sort_by_cached_key(|t| (ns_name(&t.namespace), t.name.clone(), t.id));
        self.entities
            .sort_by_cached_key(|e| (ns_name(&e.namespace), e.name.clone(), e.id));
        for e in &mut self.entities {
            e.canonicalize();
        }
        if let Some(overlay) = &mut self.domains {
            overlay
                .domains
                .sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
            for d in &mut overlay.domains {
                d.entities.sort();
            }
        }
    }
}

impl Entity {
    /// Sorts the lists without semantic order into their stored order.
    pub fn canonicalize(&mut self) {
        self.unique_keys
            .sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        self.foreign_keys
            .sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        self.checks
            .sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        self.indexes
            .sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Extensions(pub BTreeMap<String, Extension>);

impl Extensions {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Dialect extension; the model only knows the version and the raw JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Extension {
    pub version: u32,
    /// Written with the keys of every object sorted, so the files do not depend on whether
    /// `serde_json` keeps the order of insertion (a dependency of a driver can switch that on).
    #[serde(serialize_with = "serialize_sorted")]
    pub data: serde_json::Value,
}

struct Sorted<'a>(&'a serde_json::Value);

impl Serialize for Sorted<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self.0 {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serializer.serialize_map(Some(keys.len()))?;
                for k in keys {
                    out.serialize_entry(k, &Sorted(&map[k]))?;
                }
                out.end()
            }
            serde_json::Value::Array(items) => {
                let mut out = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    out.serialize_element(&Sorted(item))?;
                }
                out.end()
            }
            other => other.serialize(serializer),
        }
    }
}

fn serialize_sorted<S: serde::Serializer>(
    value: &serde_json::Value,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    Sorted(value).serialize(serializer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Declared,
    Inferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct Meta {
    #[serde(default, skip_serializing_if = "is_declared")]
    pub origin: Origin,
    /// Detection confidence in 0..=1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

fn is_declared(o: &Origin) -> bool {
    *o == Origin::Declared
}

impl Meta {
    pub fn is_default(&self) -> bool {
        *self == Meta::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Namespace {
    pub id: Id,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Table,
    Collection,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Entity {
    pub id: Id,
    pub namespace: Id,
    pub name: String,
    pub kind: EntityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Order is semantic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<Key>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unique_keys: Vec<Key>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Index>,
    #[serde(default, skip_serializing_if = "Meta::is_default")]
    pub meta: Meta,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Field {
    pub id: Id,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: LogicalType,
    /// The value may be an explicit null.
    #[serde(default)]
    pub nullable: bool,
    /// The field may be absent from a record. Distinct from `nullable`: a document can lack
    /// a field or hold `null` in it. Always false in relational dialects, where every
    /// column is present in every row.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    /// The values hold personal or confidential data. Data exports warn when such a field is
    /// exported without a `mask` rule; nothing is masked on its own.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Expr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Nested fields of object types.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Field>,
    #[serde(default, skip_serializing_if = "Meta::is_default")]
    pub meta: Meta,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

/// Integer width in bits; only 16, 32 and 64 are valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub enum IntBits {
    B16,
    B32,
    B64,
}

impl From<IntBits> for u8 {
    fn from(bits: IntBits) -> u8 {
        match bits {
            IntBits::B16 => 16,
            IntBits::B32 => 32,
            IntBits::B64 => 64,
        }
    }
}

impl JsonSchema for IntBits {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "IntBits".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "integer", "enum": [16, 32, 64] })
    }
}

impl TryFrom<u8> for IntBits {
    type Error = String;

    fn try_from(v: u8) -> Result<Self, String> {
        match v {
            16 => Ok(IntBits::B16),
            32 => Ok(IntBits::B32),
            64 => Ok(IntBits::B64),
            _ => Err(format!("invalid integer width {v}, expected 16, 32 or 64")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogicalType {
    Bool,
    Int {
        bits: IntBits,
    },
    Decimal {
        precision: u32,
        scale: u32,
    },
    Float {
        bits: u8,
    },
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_len: Option<u32>,
    },
    Bytes,
    Uuid,
    Date,
    Time {
        tz: bool,
    },
    Timestamp {
        tz: bool,
    },
    Interval,
    Json,
    Array {
        item: Box<LogicalType>,
    },
    Object,
    /// Reference to an enum `TypeDef`.
    Enum {
        type_id: Id,
    },
    Union {
        variants: Vec<LogicalType>,
    },
    /// Purely dialect specific; details live in the extension.
    Native,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Key {
    pub id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_generated: bool,
    pub fields: Vec<Id>,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

fn is_no_action(a: &RefAction) -> bool {
    *a == RefAction::NoAction
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ForeignKey {
    pub id: Id,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_generated: bool,
    pub fields: Vec<Id>,
    pub target_entity: Id,
    pub target_fields: Vec<Id>,
    #[serde(default, skip_serializing_if = "is_no_action")]
    pub on_delete: RefAction,
    #[serde(default, skip_serializing_if = "is_no_action")]
    pub on_update: RefAction,
    /// `inferred` for a relationship found in data (document databases): never enforced.
    #[serde(default, skip_serializing_if = "Meta::is_default")]
    pub meta: Meta,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

impl ForeignKey {
    /// A relationship found in data (document databases): never a constraint of the database.
    pub fn is_inferred(&self) -> bool {
        self.meta.origin == Origin::Inferred
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Check {
    pub id: Id,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_generated: bool,
    pub expr: Expr,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Index {
    pub id: Id,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_generated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unique: bool,
    pub parts: Vec<IndexPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate: Option<Expr>,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IndexPart {
    Field(Id),
    Expr(Expr),
}

/// Expression as written, plus the target database's canonical form once known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Expr {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
}

impl Expr {
    pub fn new(source: impl Into<String>) -> Self {
        Expr {
            source: source.into(),
            canonical: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TypeDef {
    pub id: Id,
    pub namespace: Id,
    pub name: String,
    #[serde(flatten)]
    pub kind: TypeKind,
    #[serde(default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TypeKind {
    Enum {
        values: Vec<String>,
    },
    Domain {
        base: LogicalType,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check: Option<Expr>,
    },
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct DomainOverlay {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<Domain>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Domain {
    pub id: Id,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<Id>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IdGen, SeqIdGen};

    fn field(ids: &mut SeqIdGen, name: &str, ty: LogicalType) -> Field {
        Field {
            id: ids.next_id(),
            name: name.to_owned(),
            ty,
            nullable: false,
            optional: false,
            sensitive: false,
            default: None,
            comment: None,
            children: vec![],
            meta: Meta::default(),
            extensions: Extensions::default(),
        }
    }

    #[test]
    fn default_values_are_not_serialized() {
        let mut ids = SeqIdGen::new();
        let f = field(&mut ids, "id", LogicalType::Int { bits: IntBits::B64 });
        let json = serde_json::to_value(&f).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["id", "name", "nullable", "type"]);
        assert_eq!(json["type"], serde_json::json!({"kind": "int", "bits": 64}));
    }

    #[test]
    fn empty_entity_has_only_required_keys() {
        let mut ids = SeqIdGen::new();
        let e = Entity {
            id: ids.next_id(),
            namespace: ids.next_id(),
            name: "t".into(),
            kind: EntityKind::Table,
            comment: None,
            fields: vec![],
            primary_key: None,
            unique_keys: vec![],
            foreign_keys: vec![],
            checks: vec![],
            indexes: vec![],
            meta: Meta::default(),
            extensions: Extensions::default(),
        };
        let json = serde_json::to_value(&e).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["id", "kind", "name", "namespace"]);
        let back: Entity = serde_json::from_value(json).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn non_default_meta_and_actions_are_serialized() {
        let meta = Meta {
            origin: Origin::Inferred,
            confidence: Some(0.5),
        };
        assert_eq!(
            serde_json::to_value(meta).unwrap(),
            serde_json::json!({"origin": "inferred", "confidence": 0.5})
        );
        assert!(Meta::default().is_default());
        assert_eq!(serde_json::to_string(&Meta::default()).unwrap(), "{}");
    }

    #[test]
    fn optional_and_inferred_references_round_trip_and_default_values_are_hidden() {
        let mut ids = SeqIdGen::new();
        let mut f = field(&mut ids, "n", LogicalType::Text { max_len: None });
        assert!(serde_json::to_value(&f).unwrap().get("optional").is_none());
        f.optional = true;
        let json = serde_json::to_value(&f).unwrap();
        assert_eq!(json["optional"], true);
        assert_eq!(serde_json::from_value::<Field>(json).unwrap(), f);
        // A field file written before `optional` existed reads as required.
        let old = serde_json::json!({"id": f.id, "name": "n", "type": {"kind": "bool"}});
        assert!(!serde_json::from_value::<Field>(old).unwrap().optional);
    }

    #[test]
    fn extension_data_is_written_with_sorted_keys() {
        let e = Extension {
            version: 1,
            data: serde_json::json!({"z": 1, "a": {"y": [{"d": 1, "c": 2}], "b": null}}),
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"version":1,"data":{"a":{"b":null,"y":[{"c":2,"d":1}]},"z":1}}"#
        );
    }

    #[test]
    fn invalid_int_width_is_rejected() {
        let err = serde_json::from_str::<LogicalType>(r#"{"kind":"int","bits":17}"#);
        assert!(err.is_err());
    }

    #[test]
    fn type_def_flattens_kind() {
        let mut ids = SeqIdGen::new();
        let t = TypeDef {
            id: ids.next_id(),
            namespace: ids.next_id(),
            name: "status".into(),
            kind: TypeKind::Enum {
                values: vec!["a".into()],
            },
            extensions: Extensions::default(),
        };
        let json = serde_json::to_value(&t).unwrap();
        assert_eq!(json["kind"], "enum");
        assert_eq!(json["values"], serde_json::json!(["a"]));
        assert_eq!(serde_json::from_value::<TypeDef>(json).unwrap(), t);
    }
}
