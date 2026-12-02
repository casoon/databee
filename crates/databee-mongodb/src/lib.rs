//! MongoDB adapter: capability matrix, sampled structure inference, validator and index
//! mapping and model assembly (pure); the introspector and the data reader need the `live`
//! feature (the official `mongodb` driver).

mod build;
mod capabilities;
mod ddl;
mod fields;
mod indexes;
#[cfg(feature = "live")]
mod introspect;
#[cfg(feature = "live")]
mod read;
mod stats;
mod val;
mod validator;

use databee_model::{Extension, Extensions, Project};
use serde_json::Value;

pub use build::{
    CollectionInput, CollectionKind, DatabaseInput, MIN_REFERENCE_HIT_RATIO, ReferenceHits,
    References, Sample, ServerInfo, build,
};
pub use capabilities::{MATRIX, MatrixEntry, MongodbAdapter};
pub use ddl::{
    CollectionPlan, Command, INDEX_RULE, INFERRED_RULE, IndexPlan, J, NamespacePlan, TYPE_RULE,
    VALIDATOR_RULE, emit_script, script_commands, script_plan,
};
pub use fields::{MAX_DEPTH, REQUIRED_MIN_SAMPLE, TypeSet};
pub use indexes::IndexSpec;
#[cfg(feature = "live")]
pub use introspect::MongodbIntrospector;
#[cfg(feature = "live")]
pub use read::MongodbDataReader;
pub use stats::{
    ArrayStats, FieldStats, MAX_KEYS, MAX_REFERENCE_VALUES, ObjStats, ReferenceCandidate,
    ValueStats, reference_candidates,
};
pub use val::Val;
pub use validator::{DeclField, Declared};

/// Version of the `mongodb` extension data written into the model.
pub const EXTENSION_VERSION: u32 = 1;

/// Part of the database is not captured (views, sharding, parts of a validator).
pub const GAP_RULE: &str = "DB-INT-001";
/// The structure of a collection was inferred from a sample, not the whole collection.
pub const SAMPLE_RULE: &str = "DB-INT-005";

/// Documents read per collection unless told otherwise.
pub const DEFAULT_SAMPLE_SIZE: usize = 1000;

/// Which documents form the sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SampleMode {
    /// A random sample (`$sample`); the documents are ordered by `_id` afterwards.
    #[default]
    Random,
    /// The first documents by `_id`: the same documents while the data does not change.
    First,
}

impl SampleMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SampleMode::Random => "random",
            SampleMode::First => "first",
        }
    }

    pub fn parse(text: &str) -> Option<SampleMode> {
        match text {
            "random" => Some(SampleMode::Random),
            "first" => Some(SampleMode::First),
            _ => None,
        }
    }
}

/// How many documents of each collection to read, and which.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sampling {
    pub size: usize,
    pub mode: SampleMode,
}

impl Default for Sampling {
    fn default() -> Self {
        Sampling {
            size: DEFAULT_SAMPLE_SIZE,
            mode: SampleMode::default(),
        }
    }
}

/// The data of the `mongodb` extension, if the object has one.
pub fn mongodb(ext: &Extensions) -> Option<&Value> {
    ext.0.get("mongodb").map(|e| &e.data)
}

/// The `mongodb` extension of a project.
pub fn project_data(project: &Project) -> Option<&Value> {
    mongodb(&project.extensions)
}

/// An `Extensions` holding `data` as the `mongodb` extension; empty if `data` is empty.
pub fn extensions(data: serde_json::Map<String, Value>) -> Extensions {
    let mut map = std::collections::BTreeMap::new();
    if !data.is_empty() {
        map.insert(
            "mongodb".to_owned(),
            Extension {
                version: EXTENSION_VERSION,
                data: Value::Object(data),
            },
        );
    }
    Extensions(map)
}
