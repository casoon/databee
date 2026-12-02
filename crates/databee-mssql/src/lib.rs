//! SQL Server adapter: capability matrix, type mapping, URL and DDL emitter (pure); the
//! introspector and the data reader need the `live` feature (driver: Microsoft `mssql-rs`).

mod capabilities;
mod ddl;
mod expr;
#[cfg(feature = "live")]
mod introspect;
#[cfg(feature = "live")]
mod read;
mod select;
mod types;
mod url;

use databee_model::{Extension, Extensions};
use serde_json::Value;

pub use capabilities::{Level, MATRIX, MatrixEntry, MssqlAdapter};
pub use ddl::{RESTRICT_RULE, emit_ddl};
pub use expr::{default_sql, strip_outer_parens};
#[cfg(feature = "live")]
pub use introspect::{GAP_RULE, MssqlIntrospector};
#[cfg(feature = "live")]
pub use read::MssqlDataReader;
pub use select::select_sql;
pub use types::{MappedType, default_type_sql, is_character_type, map_type};
pub use url::{Encrypt, Target, parse_url};

/// Version of the `mssql` extension data written into the model.
pub const EXTENSION_VERSION: u32 = 1;

/// The data of the `mssql` extension, if the object has one.
pub fn mssql(ext: &Extensions) -> Option<&Value> {
    ext.0.get("mssql").map(|e| &e.data)
}

/// An `Extensions` holding `data` as the `mssql` extension; empty if `data` is empty.
pub fn extensions(data: serde_json::Map<String, Value>) -> Extensions {
    let mut map = std::collections::BTreeMap::new();
    if !data.is_empty() {
        map.insert(
            "mssql".to_owned(),
            Extension {
                version: EXTENSION_VERSION,
                data: Value::Object(data),
            },
        );
    }
    Extensions(map)
}
