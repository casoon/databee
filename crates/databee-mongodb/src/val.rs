//! A BSON value reduced to what discovery needs: its type, its nesting and the bytes of
//! an `ObjectId`. The live feature converts driver values into this form, so the inference
//! below is pure and testable without a server or the driver.

/// A value of a sampled document.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Bool,
    Int32,
    Int64,
    Double,
    Decimal,
    String,
    ObjectId([u8; 12]),
    Date,
    Timestamp,
    /// Binary data with its subtype (`4` is a UUID).
    Binary(u8),
    Array(Vec<Val>),
    /// A document; the order of the keys is kept.
    Doc(Vec<(String, Val)>),
    /// Any other BSON type, by its `$type` alias (`regex`, `javascript`, `minKey`, ...).
    Other(&'static str),
}

impl Val {
    /// The `$type` alias of the value.
    pub fn type_name(&self) -> &'static str {
        match self {
            Val::Null => "null",
            Val::Bool => "bool",
            Val::Int32 => "int",
            Val::Int64 => "long",
            Val::Double => "double",
            Val::Decimal => "decimal",
            Val::String => "string",
            Val::ObjectId(_) => "objectId",
            Val::Date => "date",
            Val::Timestamp => "timestamp",
            Val::Binary(_) => "binData",
            Val::Array(_) => "array",
            Val::Doc(_) => "object",
            Val::Other(name) => name,
        }
    }
}
