//! MySQL and MariaDB adapter: capability matrix, type mapping and DDL emitter (pure);
//! the introspector and the data reader need the `live` feature.

mod capabilities;
mod ddl;
mod defaults;
#[cfg(feature = "live")]
mod introspect;
#[cfg(feature = "live")]
mod read;
mod select;
mod types;

use databee_model::{Extension, Extensions, Project};
use serde_json::Value;

pub use capabilities::{MATRIX, MatrixEntry, MysqlAdapter};
pub use ddl::{ZERO_DATE_RULE, emit_ddl};
pub use defaults::{default_sql, is_zero_date};
#[cfg(feature = "live")]
pub use introspect::{GAP_RULE, MysqlIntrospector};
#[cfg(feature = "live")]
pub use read::MysqlDataReader;
pub use select::select_sql;
pub use types::{
    MappedType, default_type_sql, is_character_type, map_type, normalize_column_type, parse_values,
};

/// Version of the `mysql` extension data written into the model.
pub const EXTENSION_VERSION: u32 = 1;

/// The server family; MariaDB is a flavor of the `mysql` dialect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Flavor {
    #[default]
    Mysql,
    Mariadb,
}

impl Flavor {
    pub fn as_str(self) -> &'static str {
        match self {
            Flavor::Mysql => "mysql",
            Flavor::Mariadb => "mariadb",
        }
    }

    /// The flavor recorded in the project extension; MySQL if there is none.
    pub fn of(project: &Project) -> Flavor {
        match mysql(&project.extensions)
            .and_then(|d| d.get("flavor"))
            .and_then(Value::as_str)
        {
            Some("mariadb") => Flavor::Mariadb,
            _ => Flavor::Mysql,
        }
    }
}

/// The data of the `mysql` extension, if the object has one.
pub fn mysql(ext: &Extensions) -> Option<&Value> {
    ext.0.get("mysql").map(|e| &e.data)
}

/// An `Extensions` holding `data` as the `mysql` extension; empty if `data` is empty.
pub fn extensions(data: serde_json::Map<String, Value>) -> Extensions {
    let mut map = std::collections::BTreeMap::new();
    if !data.is_empty() {
        map.insert(
            "mysql".to_owned(),
            Extension {
                version: EXTENSION_VERSION,
                data: Value::Object(data),
            },
        );
    }
    Extensions(map)
}
