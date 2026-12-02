use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

/// Stable model identifier; survives renames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(Ulid);

impl Id {
    pub fn from_ulid(ulid: Ulid) -> Self {
        Id(ulid)
    }

    /// Creates a new random ID from system time and entropy.
    #[cfg(feature = "std-idgen")]
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Id(Ulid::new())
    }
}

impl schemars::JsonSchema for Id {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Id".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Stable model id (ULID)",
            "pattern": "^[0-7][0-9A-HJKMNP-TV-Z]{25}$"
        })
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for Id {
    type Err = ulid::DecodeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ulid::from_string(s).map(Id)
    }
}

/// Source of new IDs, so the model crate needs no system randomness.
pub trait IdGen {
    fn next_id(&mut self) -> Id;
}

/// Deterministic generator for tests: 1, 2, 3, ...
#[derive(Clone, Debug, Default)]
pub struct SeqIdGen(u128);

impl SeqIdGen {
    pub fn new() -> Self {
        Self::default()
    }
}

impl IdGen for SeqIdGen {
    fn next_id(&mut self) -> Id {
        self.0 += 1;
        Id(Ulid::from_parts(0, self.0))
    }
}

/// System time and randomness based generator.
#[cfg(feature = "std-idgen")]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemIdGen;

#[cfg(feature = "std-idgen")]
impl IdGen for SystemIdGen {
    fn next_id(&mut self) -> Id {
        Id::new()
    }
}
