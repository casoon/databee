//! The changeset wire format (JSON).

use databee_model::RefAction;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

/// An object reference in a string: `@label` for an object created earlier in the same
/// changeset (`ref`), a model ID (ULID), or a name. Names are qualified (`public.order`,
/// `public.order.customer_id`); an unqualified entity name works if it is unique.
pub type Ref = String;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Changeset {
    /// Revision the changeset is based on (`schema_get` or `databee revision`).
    pub base_revision: String,
    pub ops: Vec<Op>,
    /// Check and report, but write nothing.
    #[serde(default)]
    pub dry_run: bool,
    /// Changesets applied directly after each other with the same group are undone as one
    /// step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl Changeset {
    /// Parses a changeset from JSON. An invalid operation is reported with its index and
    /// name: `ops[0] (rename_entity): unknown field ...`.
    pub fn parse(text: &str) -> Result<Changeset, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        serde_path_to_error::deserialize(&value).map_err(|e| {
            let path = e.path().to_string();
            let named = path.strip_prefix("ops[").and_then(|rest| {
                let (index, tail) = rest.split_once(']')?;
                let op = value
                    .get("ops")?
                    .get(index.parse::<usize>().ok()?)?
                    .get("op")?;
                Some(format!("ops[{index}] ({}){tail}", op.as_str()?))
            });
            match named {
                Some(location) => format!("{location}: {}", e.inner()),
                None if path == "." => e.inner().to_string(),
                None => format!("{path}: {}", e.inner()),
            }
        })
    }
}

/// A logical type as JSON, e.g. `{"kind":"int","bits":64}`, `{"kind":"text","max_len":120}`,
/// `{"kind":"decimal","precision":12,"scale":2}`, `{"kind":"timestamp","tz":true}`,
/// `{"kind":"uuid"}`, `{"kind":"bool"}`, `{"kind":"enum","type_id":"public.order_status"}`.
/// Kinds: bool, int, decimal, float, text, bytes, uuid, date, time, timestamp, interval, json,
/// array (`item`), object, enum, union (`variants`). An enum's `type_id` may also be a
/// reference (`@label` or a qualified name).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TypeSpec(pub serde_json::Value);

impl JsonSchema for TypeSpec {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "TypeSpec".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "object",
            "description": "Logical type, e.g. {\"kind\":\"int\",\"bits\":64}, {\"kind\":\"text\",\"max_len\":120}, {\"kind\":\"decimal\",\"precision\":12,\"scale\":2}, {\"kind\":\"timestamp\",\"tz\":true}, {\"kind\":\"enum\",\"type_id\":\"public.order_status\"}. An enum's type_id is an ID, a qualified name or an @label.",
            "required": ["kind"],
            "properties": {
                "kind": { "enum": [
                    "bool", "int", "decimal", "float", "text", "bytes", "uuid", "date", "time",
                    "timestamp", "interval", "json", "array", "object", "enum", "union"
                ] }
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FieldSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: TypeSpec,
    /// Default `false`.
    #[serde(default)]
    pub nullable: bool,
    /// Default expression as written, e.g. `now()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// The values are personal or confidential (default `false`); data exports warn when the
    /// field is exported without a `mask` rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sensitive: bool,
    /// Label that later operations can use as `@label`.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum IndexPartSpec {
    /// A field of the entity (name, ID or `@label`).
    Field(String),
    /// An expression as written.
    Expr { expr: String },
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// One operation. Every operation that creates an object may carry `ref`, a label that later
/// operations use as `@label`; the reply maps labels to the new IDs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    AddNamespace {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// New table with fields and an optional primary key (field names, in order).
    AddEntity {
        /// Namespace (name, ID or `@label`).
        namespace: Ref,
        name: String,
        fields: Vec<FieldSpec>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        primary_key: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Keeps the ID.
    RenameEntity {
        entity: Ref,
        new_name: String,
    },
    DropEntity {
        entity: Ref,
    },
    /// Appends a field.
    AddField {
        entity: Ref,
        field: FieldSpec,
    },
    /// Changes what is given. `default` and `comment` set to `null` remove them.
    AlterField {
        /// `namespace.entity.field`, ID or `@label`.
        field: Ref,
        #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
        ty: Option<TypeSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nullable: Option<bool>,
        #[serde(
            default,
            deserialize_with = "double_option",
            skip_serializing_if = "Option::is_none"
        )]
        #[schemars(with = "Option<String>")]
        default: Option<Option<String>>,
        #[serde(
            default,
            deserialize_with = "double_option",
            skip_serializing_if = "Option::is_none"
        )]
        #[schemars(with = "Option<String>")]
        comment: Option<Option<String>>,
        /// Marks or unmarks the field as holding personal or confidential data.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sensitive: Option<bool>,
    },
    /// Keeps the ID.
    RenameField {
        field: Ref,
        new_name: String,
    },
    DropField {
        field: Ref,
    },
    /// Replaces the primary key; an empty list removes it.
    SetPrimaryKey {
        entity: Ref,
        fields: Vec<String>,
    },
    AddUnique {
        entity: Ref,
        fields: Vec<String>,
        /// Default `<entity>_<fields>_key`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// By constraint name, ID or `@label`.
    DropUnique {
        entity: Ref,
        unique: Ref,
    },
    AddForeignKey {
        entity: Ref,
        fields: Vec<String>,
        target_entity: Ref,
        /// Default: the primary key of the target.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_fields: Option<Vec<String>>,
        /// Default `<entity>_<fields>_fkey`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_delete: Option<RefAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_update: Option<RefAction>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    DropForeignKey {
        entity: Ref,
        foreign_key: Ref,
    },
    AddIndex {
        entity: Ref,
        parts: Vec<IndexPartSpec>,
        /// Default `<entity>_<fields>_idx`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        unique: bool,
        /// Partial index predicate as written.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        predicate: Option<String>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    DropIndex {
        entity: Ref,
        index: Ref,
    },
    AddCheck {
        entity: Ref,
        name: String,
        expr: String,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    DropCheck {
        entity: Ref,
        check: Ref,
    },
    /// Sets or (with `null`) removes the comment of a namespace, entity or field.
    SetComment {
        /// Name, ID or `@label` of a namespace, entity or field.
        target: Ref,
        comment: Option<String>,
    },
    AddEnum {
        namespace: Ref,
        name: String,
        values: Vec<String>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Replaces the list of values; removing or reordering values is flagged in ALTER plans.
    AlterEnumValues {
        #[serde(rename = "enum")]
        enum_type: Ref,
        values: Vec<String>,
    },
}
