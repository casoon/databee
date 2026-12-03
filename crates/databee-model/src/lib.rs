//! DBIR types, file set serialization and diagnostics.

mod diagnostic;
mod export;
mod files;
mod id;
mod lint_config;
mod mapping;
mod model;
mod patch;

pub use diagnostic::{Diagnostic, Fix, PatchOp, Severity, json_path_to_pointer};
pub use export::{
    ColumnGen, ConstantValue, Dangling, DataExport, DataFormat, DiagramDetail, DiagramFormat,
    DiagramTheme, DiagramView, EXPORTS_DIR, ExportProfile, FakeKind, Generate, MaskRule, Sample,
    SchemaExport, SchemaKind, SubsetMode,
};
pub use files::{
    DOMAINS_PATH, EntityPaths, Files, Loaded, MANIFEST_PATH, NAMESPACES_PATH, NamespacesFile,
    RelativePath, SCHEMAS_DIR, TYPES_PATH, TypesFile, file_stem, from_files, is_entity_file,
    merge_manifest, parse_entity, render_entity, schema_files, schema_url, schema_version,
    to_files, upgrade,
};
#[cfg(feature = "std-idgen")]
pub use id::SystemIdGen;
pub use id::{Id, IdGen, SeqIdGen};
pub use lint_config::{LintConfig, RuleSeverity, Suppression};
pub use mapping::*;
pub use model::*;
pub use patch::{FixOutcome, apply_fixes};

/// The JSON value with the keys of every object sorted.
///
/// `serde_json` keeps the order of insertion when any crate of the build asks for
/// `preserve_order` (the MongoDB driver's `bson` does), and sorts otherwise. Files and tests that
/// must not depend on that sort explicitly.
pub fn sort_keys(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(mut map) => {
            let mut keys: Vec<String> = map.keys().cloned().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                if let Some(v) = map.remove(&k) {
                    out.insert(k, sort_keys(v));
                }
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(sort_keys).collect())
        }
        other => other,
    }
}

/// Current project format version.
pub const CURRENT_FORMAT: u32 = 1;

/// `"1 entity"`, `"3 entities"`: a count with the matching noun form.
pub fn counted(n: usize, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

#[cfg(test)]
mod counted_tests {
    use super::counted;

    #[test]
    fn picks_the_noun_form() {
        assert_eq!(counted(0, "file", "files"), "0 files");
        assert_eq!(counted(1, "entity", "entities"), "1 entity");
        assert_eq!(counted(2, "entity", "entities"), "2 entities");
    }
}
