//! Mapping decisions (`mappings/<source>-to-<target>.toml`): how a transformation resolves
//! the conversions that need a human or agent decision. Every decision can be set globally
//! under `[defaults]` and per column under `[columns."<namespace>.<table>.<column>"]`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Directory of the mapping files, relative to the project.
pub const MAPPINGS_DIR: &str = "mappings";

/// The mapping of one transformation.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    /// Decisions for every column that has no entry of its own.
    #[serde(default, skip_serializing_if = "Decisions::is_empty")]
    pub defaults: Decisions,
    /// Decisions per column, keyed `namespace.table.column` (`table.column` if unambiguous).
    /// A decision about an index applies through the columns of the index.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub columns: BTreeMap<String, Decisions>,
    /// Hand-written translations of expressions the transformation cannot translate, keyed by
    /// the object path of the conversion (`namespace.table.column#default`,
    /// `namespace.table.check_name`, `namespace.table.column#generated`,
    /// `namespace.table.index_name#part1`, ...), as listed in the conversion report.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub expressions: BTreeMap<String, ExpressionDecision>,
}

/// What to do with an expression that cannot be translated.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpressionDecision {
    /// The expression in the target dialect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate: Option<String>,
    /// Leave the default, check or generated expression out of the target.
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// All decisions; a missing one is open (a `Manual` conversion) or has the default noted.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Decisions {
    /// `TINYINT(1)`: `bool` (the column is boolean, values 0 and 1) or `smallint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tinyint1: Option<Tinyint1>,
    /// `ENUM`: `pg_enum` (a PostgreSQL enum type), `text_check` (text plus a check) or `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_strategy: Option<EnumStrategy>,
    /// `SET`: `text_array` (`text[]`, the check allows only the listed members) or `text`
    /// (the comma separated value is kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_strategy: Option<SetStrategy>,
    /// `BIGINT UNSIGNED`: `numeric20` (`numeric(20,0)`) or `bigint` (the maximum value is
    /// confirmed to be at most 9223372036854775807; larger values fail the transfer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bigint_unsigned: Option<BigintUnsigned>,
    /// Zero dates (`0000-00-00`): `null` (the column becomes nullable), `error` (the transfer
    /// fails on one) or `replace` (with `zero_date_replacement`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zero_date: Option<ZeroDate>,
    /// The value that replaces a zero date, e.g. `1970-01-01`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zero_date_replacement: Option<String>,
    /// `DATETIME`: `timestamp` (default, the naive value is kept) or `timestamptz` (the values
    /// are read in `source_time_zone`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datetime: Option<DatetimeStrategy>,
    /// Time zone of `DATETIME` values for `datetime = "timestamptz"`: an IANA name
    /// (`Europe/Berlin`) or a fixed offset (`+02:00`). Default: the time zone of the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_time_zone: Option<String>,
    /// Unique key or unique index over a case-insensitive collation: `citext`, `lower_index`
    /// (unique index on `lower(column)`), `icu_collation` (a non-deterministic ICU collation)
    /// or `ignore` (the target is case-sensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_insensitive_unique: Option<CaseInsensitiveUnique>,
    /// Index with a prefix length: `full` (index the whole column) or `expression` (index
    /// `left(column, n)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_index: Option<PrefixIndex>,
    /// `FULLTEXT` index: `tsvector` (a GIN index over `to_tsvector`) or `drop`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fulltext: Option<Fulltext>,
    /// Text search configuration of `fulltext = "tsvector"` (default `simple`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fulltext_config: Option<String>,
    /// `AUTO_INCREMENT`: `by_default` (default) or `always` identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<IdentityKind>,
    /// Type of the target (`text`, `numeric`, `jsonb`, `varchar(50)`, ...) for a column whose
    /// source type has no known counterpart (SQLite types such as `ANY`, an undeclared type,
    /// unknown MySQL types). Without it such a column is an open decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_type: Option<String>,
    /// Geometry columns and `SPATIAL` indexes: `postgis` (needs the PostGIS extension) or
    /// `text` (the column holds the WKT text, the index is left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial: Option<Spatial>,
    /// MongoDB to PostgreSQL, an embedded object or array (key: its path, `orders.items`):
    /// `jsonb` (one column), `flatten` (an object's fields become columns `<field>_<name>`),
    /// `normalize` (a child table with a foreign key to its parent; an array adds an
    /// `ordinal` column) or `array` (an array of simple values becomes a PostgreSQL array;
    /// the default for such arrays).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded: Option<Embedded>,
    /// MongoDB to PostgreSQL, an `ObjectId` (the `_id` and references): `char24`
    /// (`character(24)`, the hex text), `text` or `bytea` (12 bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_id: Option<ObjectIdType>,
    /// MongoDB to PostgreSQL, a field that holds values of several types: `jsonb` (each value
    /// keeps its JSON type), `text` (every value as text) or `target_type` (the PostgreSQL
    /// type in `target_type`; values that do not convert fail the transfer).
    #[serde(default, rename = "union", skip_serializing_if = "Option::is_none")]
    pub union_strategy: Option<UnionStrategy>,
    /// MongoDB to PostgreSQL, an inferred reference (key: the referencing field):
    /// `true` creates a foreign key, `false` keeps a plain column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_fk: Option<bool>,
    /// PostgreSQL to MongoDB, a relationship (key: the first column of the foreign key in the
    /// child table, `shop.orders.customer_id`): `embed` (the child rows become an array or
    /// object in the parent document; a pure junction table becomes an array of keys) or
    /// `reference` (the child stays a collection that holds the key of the parent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationship: Option<Relationship>,
    /// SQL Server `tinyint` (0..255): `check` (default, `smallint` with a check that keeps the
    /// range) or `plain` (`smallint` without a check).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tinyint_range: Option<TinyintRange>,
    /// SQL Server `money` and `smallmoney`: `numeric` (default, `numeric(19,4)` and
    /// `numeric(10,4)`) or `money` (the PostgreSQL type, whose text form depends on `lc_monetary`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<MoneyType>,
    /// SQL Server `rowversion`: `bytea` (the 8 bytes are copied once; PostgreSQL does not
    /// maintain them), `bigint` (the same as a number) or `drop` (the column is left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rowversion: Option<RowversionType>,
    /// SQL Server computed column that is not `PERSISTED`: `stored` (a stored generated column)
    /// or `drop` (an ordinary column that holds the values the source computed at the transfer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computed_column: Option<ComputedColumn>,
}

impl Decisions {
    pub fn is_empty(&self) -> bool {
        *self == Decisions::default()
    }
}

macro_rules! choice {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant),+
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
        }
    };
}

choice!(Tinyint1 { Bool = "bool", Smallint = "smallint" });
choice!(EnumStrategy { PgEnum = "pg_enum", TextCheck = "text_check", Text = "text" });
choice!(SetStrategy { TextArray = "text_array", Text = "text" });
choice!(BigintUnsigned { Numeric20 = "numeric20", Bigint = "bigint" });
choice!(ZeroDate { Null = "null", Error = "error", Replace = "replace" });
choice!(DatetimeStrategy { Timestamp = "timestamp", Timestamptz = "timestamptz" });
choice!(CaseInsensitiveUnique {
    Citext = "citext",
    LowerIndex = "lower_index",
    IcuCollation = "icu_collation",
    Ignore = "ignore",
});
choice!(PrefixIndex { Full = "full", Expression = "expression" });
choice!(Fulltext { Tsvector = "tsvector", Drop = "drop" });
choice!(IdentityKind { ByDefault = "by_default", Always = "always" });
choice!(Spatial { Postgis = "postgis", Text = "text" });
choice!(Embedded {
    Jsonb = "jsonb",
    Flatten = "flatten",
    Normalize = "normalize",
    Array = "array",
});
choice!(ObjectIdType { Char24 = "char24", Text = "text", Bytea = "bytea" });
choice!(UnionStrategy { Jsonb = "jsonb", Text = "text", TargetType = "target_type" });
choice!(Relationship { Embed = "embed", Reference = "reference" });
choice!(TinyintRange { Check = "check", Plain = "plain" });
choice!(MoneyType { Numeric = "numeric", Money = "money" });
choice!(RowversionType { Bytea = "bytea", Bigint = "bigint", Drop = "drop" });
choice!(ComputedColumn { Stored = "stored", Drop = "drop" });

impl Mapping {
    /// Parses a mapping file; unknown keys are an error.
    pub fn from_toml(text: &str) -> Result<Mapping, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// The file text, with the `#:schema` directive.
    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).expect("mappings serialize to TOML");
        format!("#:schema ../.databee/schemas/mapping.schema.json\n{body}")
    }
}
