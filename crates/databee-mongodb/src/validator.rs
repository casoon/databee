//! Reads the `$jsonSchema` of a collection validator into declared fields: names, types,
//! required lists and nested properties. Everything else in the validator (ranges, patterns,
//! `anyOf`, ...) stays in the verbatim copy in the collection extension.

use serde_json::Value;

/// A property the validator describes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeclField {
    pub name: String,
    /// BSON type aliases (`string`, `objectId`, `null`, ...); empty if the schema names none.
    pub types: Vec<String>,
    /// Listed in `required` of its parent.
    pub required: bool,
    pub description: Option<String>,
    pub properties: Vec<DeclField>,
    /// The schema of the array elements (`items`).
    pub items: Option<Box<DeclField>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Declared {
    pub fields: Vec<DeclField>,
    /// Keywords that were not interpreted (`anyOf`, `patternProperties`, ...).
    pub uninterpreted: Vec<String>,
}

const UNINTERPRETED: &[&str] = &[
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "patternProperties",
    "dependencies",
    "if",
    "then",
    "else",
];

fn type_names(schema: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in ["bsonType", "type"] {
        let names: Vec<&str> = match schema.get(key) {
            Some(Value::String(s)) => vec![s.as_str()],
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
            _ => continue,
        };
        for n in names {
            let expanded: &[&str] = match n {
                "number" => &["int", "long", "double", "decimal"],
                "boolean" => &["bool"],
                "integer" => &["int", "long"],
                "int" => &["int"],
                "long" => &["long"],
                "double" => &["double"],
                "decimal" => &["decimal"],
                "string" => &["string"],
                "bool" => &["bool"],
                "date" => &["date"],
                "objectId" => &["objectId"],
                "object" => &["object"],
                "array" => &["array"],
                "null" => &["null"],
                "binData" => &["binData"],
                "timestamp" => &["timestamp"],
                "regex" => &["regex"],
                "javascript" => &["javascript"],
                "minKey" => &["minKey"],
                "maxKey" => &["maxKey"],
                _ => &[],
            };
            for e in expanded {
                if !out.iter().any(|o| o == e) {
                    out.push((*e).to_owned());
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn collect_uninterpreted(schema: &Value, out: &mut Vec<String>) {
    let Some(map) = schema.as_object() else {
        return;
    };
    for key in UNINTERPRETED {
        if map.contains_key(*key) && !out.iter().any(|o| o == key) {
            out.push((*key).to_owned());
        }
    }
}

fn object_fields(schema: &Value, uninterpreted: &mut Vec<String>) -> Vec<DeclField> {
    collect_uninterpreted(schema, uninterpreted);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    props
        .iter()
        .map(|(name, s)| field(name, s, required.contains(&name.as_str()), uninterpreted))
        .collect()
}

fn field(name: &str, schema: &Value, required: bool, uninterpreted: &mut Vec<String>) -> DeclField {
    collect_uninterpreted(schema, uninterpreted);
    DeclField {
        name: name.to_owned(),
        types: type_names(schema),
        required,
        description: schema
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned),
        properties: object_fields(schema, uninterpreted),
        items: schema
            .get("items")
            .filter(|i| i.is_object())
            .map(|i| Box::new(field("", i, false, uninterpreted))),
    }
}

/// The declared fields of a validator document (`{"$jsonSchema": {...}}`), or `None` if it
/// is not a `$jsonSchema` validator.
pub fn parse(validator: &Value) -> Option<Declared> {
    let schema = validator.get("$jsonSchema")?;
    let mut uninterpreted = Vec::new();
    let fields = object_fields(schema, &mut uninterpreted);
    Some(Declared {
        fields,
        uninterpreted,
    })
}

impl DeclField {
    /// The property list of the object this field describes, directly or as array elements.
    pub fn object_properties(&self) -> &[DeclField] {
        if !self.properties.is_empty() {
            return &self.properties;
        }
        match &self.items {
            Some(i) => i.object_properties(),
            None => &[],
        }
    }

    /// The element types if this is an array with declared item types.
    pub fn element_types(&self) -> Option<&DeclField> {
        self.items.as_deref().filter(|i| !i.types.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_types_required_and_nesting() {
        let v = json!({"$jsonSchema": {
            "bsonType": "object",
            "required": ["sku", "price"],
            "properties": {
                "sku": {"bsonType": "string", "description": "stock keeping unit"},
                "price": {"bsonType": ["decimal", "double"]},
                "tags": {"bsonType": "array", "items": {"bsonType": "string"}},
                "dims": {"bsonType": "object", "required": ["w"], "properties": {"w": {"bsonType": "int"}}},
                "n": {"type": "number"},
                "any": {"anyOf": [{"bsonType": "string"}]}
            }
        }});
        let d = parse(&v).unwrap();
        assert_eq!(d.fields.len(), 6);
        let by = |n: &str| d.fields.iter().find(|f| f.name == n).unwrap();
        assert!(by("sku").required && by("price").required && !by("tags").required);
        assert_eq!(by("sku").description.as_deref(), Some("stock keeping unit"));
        assert_eq!(by("price").types, ["decimal", "double"]);
        assert_eq!(by("tags").element_types().unwrap().types, ["string"]);
        assert!(by("dims").properties[0].required);
        assert_eq!(by("n").types, ["int", "long", "double", "decimal"]);
        assert_eq!(d.uninterpreted, ["anyOf"]);
    }

    #[test]
    fn query_validators_are_not_json_schema() {
        assert!(parse(&json!({"age": {"$gt": 0}})).is_none());
    }
}
