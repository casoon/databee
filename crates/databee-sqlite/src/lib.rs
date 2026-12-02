//! SQLite adapter: capability matrix, type mapping, SQL parsing and DDL emitter (pure);
//! the introspector and the data reader need the `live` feature.

mod capabilities;
mod ddl;
#[cfg(feature = "live")]
mod introspect;
#[cfg(feature = "live")]
mod read;
mod select;
mod sql;
mod types;

use databee_model::{Extension, Extensions};
use serde_json::Value;

pub use capabilities::{MATRIX, MatrixEntry, SqliteAdapter};
pub use ddl::emit_ddl;
#[cfg(feature = "live")]
pub use introspect::{GAP_RULE, SqliteIntrospector};
#[cfg(feature = "live")]
pub use read::SqliteDataReader;
pub use select::select_sql;
pub use sql::{CheckSql, ColumnSql, IndexSql, TableConstraint, TableSql, parse_index, parse_table};
pub use types::{MappedType, affinity, default_type_sql, map_type, normalize_type};

/// Version of the `sqlite` extension data written into the model.
pub const EXTENSION_VERSION: u32 = 1;

/// The only namespace of a SQLite database.
pub const NAMESPACE: &str = "main";

/// The data of the `sqlite` extension, if the object has one.
pub fn sqlite(ext: &Extensions) -> Option<&Value> {
    ext.0.get("sqlite").map(|e| &e.data)
}

/// An `Extensions` holding `data` as the `sqlite` extension; empty if `data` is empty.
pub fn extensions(data: serde_json::Map<String, Value>) -> Extensions {
    let mut map = std::collections::BTreeMap::new();
    if !data.is_empty() {
        map.insert(
            "sqlite".to_owned(),
            Extension {
                version: EXTENSION_VERSION,
                data: Value::Object(data),
            },
        );
    }
    Extensions(map)
}
