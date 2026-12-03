//! In-memory file set representation of a project.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{
    CURRENT_FORMAT, Diagnostic, Dialect, DomainOverlay, Entity, ExportProfile, Extensions, Id,
    LintConfig, Namespace, Project, TypeDef,
};

pub const MANIFEST_PATH: &str = "project.toml";
pub const NAMESPACES_PATH: &str = "schema/namespaces.json";
pub const TYPES_PATH: &str = "schema/types.json";
pub const DOMAINS_PATH: &str = "schema/domains.json";
pub const SCHEMAS_DIR: &str = ".databee/schemas";

/// `schema/namespaces.json`. The bare array form is still accepted on load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NamespacesFile {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub namespaces: Vec<Namespace>,
}

/// `schema/types.json`. The bare array form is still accepted on load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TypesFile {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub types: Vec<TypeDef>,
}

/// Prepends `$schema` to the serialized fields of `T`.
#[derive(Serialize)]
struct Stamped<'a, T: Serialize> {
    #[serde(rename = "$schema")]
    schema: &'a str,
    #[serde(flatten)]
    inner: &'a T,
}

fn schema_path(kind: &str) -> String {
    format!("{SCHEMAS_DIR}/{kind}.schema.json")
}

/// Where the JSON Schemas of every databee version are published.
pub const SCHEMA_BASE_URL: &str = "https://casoon.github.io/databee/schemas";

/// `major.minor` of this databee version: while it is 0.x, a minor version may change the format.
pub fn schema_version() -> String {
    env!("CARGO_PKG_VERSION")
        .split('.')
        .take(2)
        .collect::<Vec<_>>()
        .join(".")
}

/// Published URL of the JSON Schema for project files of `kind`, the same from every file.
pub fn schema_url(kind: &str) -> String {
    format!("{SCHEMA_BASE_URL}/{}/{kind}.schema.json", schema_version())
}

/// The JSON Schemas of all project file kinds, at their project paths.
pub fn schema_files() -> Files {
    fn render<T: JsonSchema>(kind: &str, files: &mut Files) {
        let schema = schemars::generate::SchemaSettings::draft2020_12()
            .into_generator()
            .into_root_schema_for::<T>();
        let schema = crate::sort_keys(serde_json::to_value(&schema).expect("schemas serialize"));
        files.insert(RelativePath::new(schema_path(kind)), to_json(&schema));
    }
    let mut files = Files::new();
    render::<Entity>("entity", &mut files);
    render::<NamespacesFile>("namespaces", &mut files);
    render::<TypesFile>("types", &mut files);
    render::<DomainOverlay>("domains", &mut files);
    render::<ExportProfile>("export", &mut files);
    render::<crate::Mapping>("mapping", &mut files);
    files
}

/// Slash-separated path relative to the project root.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelativePath(String);

impl RelativePath {
    pub fn new(path: impl Into<String>) -> Self {
        RelativePath(path.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub type Files = BTreeMap<RelativePath, String>;

/// A loaded project plus non-fatal problems found while loading.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub project: Project,
    pub diagnostics: Vec<Diagnostic>,
}

/// Project file of every entity, as `to_files` would place it.
#[derive(Clone, Debug, Default)]
pub struct EntityPaths(std::collections::HashMap<Id, String>);

impl EntityPaths {
    pub fn new(project: &Project) -> Self {
        let dirs: std::collections::HashMap<Id, String> = project
            .namespaces
            .iter()
            .map(|n| (n.id, file_stem(&n.name)))
            .collect();
        EntityPaths(
            project
                .entities
                .iter()
                .filter_map(|e| {
                    let dir = dirs.get(&e.namespace)?;
                    Some((e.id, format!("schema/{dir}/{}.json", file_stem(&e.name))))
                })
                .collect(),
        )
    }

    pub fn get(&self, entity: Id) -> Option<&str> {
        self.0.get(&entity).map(String::as_str)
    }
}

/// True for `schema/<namespace>/<entity>.json`.
pub fn is_entity_file(path: &RelativePath) -> bool {
    let mut parts = path.as_str().split('/');
    parts.next() == Some("schema")
        && parts.next().is_some()
        && parts.next().is_some_and(|f| f.ends_with(".json"))
        && parts.next().is_none()
}

/// Lowercases and replaces everything outside `[a-z0-9_-]` with `_`.
pub fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '_' | '-') => c,
            _ => '_',
        })
        .collect();
    if stem.is_empty() {
        "_".to_owned()
    } else {
        stem
    }
}

fn to_json<T: Serialize + ?Sized>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("model types serialize to JSON");
    text.push('\n');
    text
}

pub(crate) fn render_namespaces(mut file: NamespacesFile) -> String {
    file.schema = Some(schema_url("namespaces"));
    to_json(&file)
}

pub(crate) fn render_types(mut file: TypesFile) -> String {
    file.schema = Some(schema_url("types"));
    to_json(&file)
}

pub(crate) fn render_domains(domains: &DomainOverlay) -> String {
    to_json(&Stamped {
        schema: &schema_url("domains"),
        inner: domains,
    })
}

/// Canonical text of an entity file, including `$schema`.
pub fn render_entity(entity: &Entity) -> String {
    to_json(&Stamped {
        schema: &schema_url("entity"),
        inner: entity,
    })
}

fn render_manifest(
    format_version: u32,
    name: &str,
    dialect: Dialect,
    lint: &LintConfig,
    extensions: &Extensions,
) -> String {
    let mut escaped = String::new();
    for c in name.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c => escaped.push(c),
        }
    }
    let mut text = format!("format_version = {format_version}\nname = \"{escaped}\"\n");
    if dialect != Dialect::default() {
        text.push_str(&format!("dialect = \"{dialect}\"\n"));
    }
    if !lint.is_default() {
        #[derive(Serialize)]
        struct Lint<'a> {
            lint: &'a LintConfig,
        }
        text.push('\n');
        text.push_str(&toml::to_string(&Lint { lint }).expect("lint config serializes to TOML"));
    }
    if !extensions.is_empty() {
        #[derive(Serialize)]
        struct Ext<'a> {
            extensions: &'a Extensions,
        }
        text.push('\n');
        text.push_str(&toml::to_string(&Ext { extensions }).expect("extensions serialize to TOML"));
    }
    text
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
struct Manifest {
    format_version: u32,
    name: String,
    #[serde(default)]
    dialect: Dialect,
    #[serde(default)]
    lint: LintConfig,
    #[serde(default)]
    extensions: Extensions,
}

/// Brings an existing `project.toml` in line with `rendered` while keeping
/// comments, formatting and keys unknown to this version. Returns the existing
/// text unchanged if nothing relevant differs; `None` if it cannot be edited.
pub fn merge_manifest(existing: &str, rendered: &str) -> Option<String> {
    let old = parse_manifest(existing).ok()?;
    let new = parse_manifest(rendered).ok()?;
    if old == new {
        return Some(existing.to_owned());
    }
    let mut doc: toml_edit::DocumentMut = existing.parse().ok()?;
    let fresh: toml_edit::DocumentMut = rendered.parse().ok()?;
    if old.format_version != new.format_version {
        doc["format_version"] = fresh["format_version"].clone();
    }
    if old.name != new.name {
        doc["name"] = fresh["name"].clone();
    }
    if old.dialect != new.dialect {
        match fresh.get("dialect") {
            Some(item) => doc["dialect"] = item.clone(),
            None => {
                doc.remove("dialect");
            }
        }
    }
    if old.lint != new.lint {
        match fresh.get("lint") {
            Some(item) => doc["lint"] = item.clone(),
            None => {
                doc.remove("lint");
            }
        }
    }
    if old.extensions != new.extensions {
        match fresh.get("extensions") {
            Some(item) => doc["extensions"] = item.clone(),
            None => {
                doc.remove("extensions");
            }
        }
    }
    Some(doc.to_string())
}

fn parse_manifest(text: &str) -> Result<Manifest, String> {
    toml::from_str(text).map_err(|e| e.message().to_owned())
}

fn read_manifest(files: &Files) -> Result<Manifest, Vec<Diagnostic>> {
    let fail =
        |message: String| vec![Diagnostic::error("DB-FMT-004", message).with_file(MANIFEST_PATH)];
    let text = files
        .get(&RelativePath::new(MANIFEST_PATH))
        .ok_or_else(|| fail("project.toml is missing".to_owned()))?;
    let manifest = parse_manifest(text).map_err(|e| fail(format!("invalid project.toml: {e}")))?;
    if manifest.format_version == 0 {
        return Err(fail("format_version must be at least 1".to_owned()));
    }
    Ok(manifest)
}

type UpgradeStep = fn(&mut Files);

/// `UPGRADE_STEPS[n - 1]` upgrades format version `n` to `n + 1`.
const UPGRADE_STEPS: &[UpgradeStep] = &[];

/// Brings a file set of an older format up to `CURRENT_FORMAT`.
pub fn upgrade(files: &Files) -> Result<Files, Vec<Diagnostic>> {
    let manifest = read_manifest(files)?;
    if manifest.format_version > CURRENT_FORMAT {
        return Err(vec![
            Diagnostic::error(
                "DB-FMT-001",
                format!(
                    "format version {} is newer than the supported version {CURRENT_FORMAT}",
                    manifest.format_version
                ),
            )
            .with_file(MANIFEST_PATH)
            .with_json_path("format_version"),
        ]);
    }
    let mut files = files.clone();
    for version in manifest.format_version..CURRENT_FORMAT {
        UPGRADE_STEPS[version as usize - 1](&mut files);
        files.insert(
            RelativePath::new(MANIFEST_PATH),
            render_manifest(
                version + 1,
                &manifest.name,
                manifest.dialect,
                &manifest.lint,
                &manifest.extensions,
            ),
        );
    }
    Ok(files)
}

/// Serializes a project into its canonical file set.
pub fn to_files(project: &Project) -> Result<Files, Vec<Diagnostic>> {
    let mut project = project.clone();
    project.canonicalize();
    let mut files = Files::new();
    let mut diags = Vec::new();

    files.insert(
        RelativePath::new(MANIFEST_PATH),
        render_manifest(
            project.format_version,
            &project.name,
            project.dialect,
            &project.lint,
            &project.extensions,
        ),
    );
    files.extend(schema_files());
    files.insert(
        RelativePath::new(NAMESPACES_PATH),
        render_namespaces(NamespacesFile {
            schema: None,
            namespaces: project.namespaces.clone(),
        }),
    );
    files.insert(
        RelativePath::new(TYPES_PATH),
        render_types(TypesFile {
            schema: None,
            types: project.types.clone(),
        }),
    );
    if let Some(domains) = &project.domains {
        files.insert(RelativePath::new(DOMAINS_PATH), render_domains(domains));
    }

    let mut dirs: BTreeMap<Id, String> = BTreeMap::new();
    let mut dir_owner: BTreeMap<String, &Namespace> = BTreeMap::new();
    for ns in &project.namespaces {
        let dir = file_stem(&ns.name);
        if let Some(first) = dir_owner.get(&dir) {
            diags.push(
                Diagnostic::error(
                    "DB-FMT-002",
                    format!(
                        "namespaces `{}` and `{}` map to the same directory `{dir}`",
                        first.name, ns.name
                    ),
                )
                .with_target(ns.id),
            );
        } else {
            dir_owner.insert(dir.clone(), ns);
        }
        dirs.insert(ns.id, dir);
    }

    let mut owners: BTreeMap<RelativePath, &Entity> = BTreeMap::new();
    for entity in &project.entities {
        let Some(dir) = dirs.get(&entity.namespace) else {
            diags.push(
                Diagnostic::error(
                    "DB-FMT-005",
                    format!(
                        "entity `{}` references unknown namespace {}",
                        entity.name, entity.namespace
                    ),
                )
                .with_target(entity.id),
            );
            continue;
        };
        let path = RelativePath::new(format!("schema/{dir}/{}.json", file_stem(&entity.name)));
        if let Some(first) = owners.get(&path) {
            diags.push(
                Diagnostic::error(
                    "DB-FMT-002",
                    format!(
                        "entities `{}` and `{}` map to the same file",
                        first.name, entity.name
                    ),
                )
                .with_target(entity.id)
                .with_file(path.as_str()),
            );
            continue;
        }
        files.insert(path.clone(), render_entity(entity));
        owners.insert(path, entity);
    }

    if diags.is_empty() {
        Ok(files)
    } else {
        Err(diags)
    }
}

fn json_path(path: &serde_path_to_error::Path) -> String {
    let p = path.to_string();
    match p.as_str() {
        "." => "$".to_owned(),
        s if s.starts_with('[') => format!("${s}"),
        s => format!("$.{s}"),
    }
}

fn parse_json<T: DeserializeOwned>(file: &str, text: &str) -> Result<T, Box<Diagnostic>> {
    let de = &mut serde_json::Deserializer::from_str(text);
    serde_path_to_error::deserialize(de).map_err(|e| {
        Box::new(
            Diagnostic::error("DB-FMT-003", format!("invalid file: {}", e.inner()))
                .with_file(file)
                .with_json_path(json_path(e.path())),
        )
    })
}

/// Parses one entity file.
pub fn parse_entity(file: &str, text: &str) -> Result<Entity, Box<Diagnostic>> {
    parse_json(file, text)
}

/// Loads a list file: either a bare array or an object with the list under `key`.
fn load_list<T: DeserializeOwned>(
    files: &Files,
    path: &str,
    key: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<T> {
    let Some(text) = files.get(&RelativePath::new(path)) else {
        return Vec::new();
    };
    let result = if text.trim_start().starts_with('[') {
        parse_json::<Vec<T>>(path, text)
    } else {
        parse_wrapped::<T>(path, text, key)
    };
    result.unwrap_or_else(|d| {
        diagnostics.push(*d);
        Vec::new()
    })
}

fn parse_wrapped<T: DeserializeOwned>(
    file: &str,
    text: &str,
    key: &str,
) -> Result<Vec<T>, Box<Diagnostic>> {
    let value: serde_json::Value = parse_json(file, text)?;
    let Some(items) = value.get(key) else {
        return Err(Box::new(
            Diagnostic::error("DB-FMT-003", format!("invalid file: missing field `{key}`"))
                .with_file(file)
                .with_json_path("$"),
        ));
    };
    let sub = serde_json::to_string(items).expect("json value serializes");
    parse_json::<Vec<T>>(file, &sub).map_err(|mut d| {
        d.json_path = d
            .json_path
            .map(|p| format!("$.{key}{}", p.trim_start_matches('$')));
        d
    })
}

/// Loads a project from a file set. Broken files are skipped and reported;
/// only a missing or unsupported manifest is fatal.
pub fn from_files(files: &Files) -> Result<Loaded, Vec<Diagnostic>> {
    let files = upgrade(files)?;
    let manifest = read_manifest(&files)?;
    let mut project = Project::new(manifest.name);
    project.format_version = CURRENT_FORMAT;
    project.lint = manifest.lint;
    project.dialect = manifest.dialect;
    project.extensions = manifest.extensions;
    let mut diagnostics = Vec::new();

    project.namespaces =
        load_list::<Namespace>(&files, NAMESPACES_PATH, "namespaces", &mut diagnostics);
    project.types = load_list::<TypeDef>(&files, TYPES_PATH, "types", &mut diagnostics);

    if let Some(text) = files.get(&RelativePath::new(DOMAINS_PATH)) {
        match parse_json::<DomainOverlay>(DOMAINS_PATH, text) {
            Ok(d) => project.domains = Some(d),
            Err(d) => diagnostics.push(*d),
        }
    }

    for (path, text) in &files {
        if !is_entity_file(path) {
            continue;
        }
        match parse_entity(path.as_str(), text) {
            Ok(entity) => project.entities.push(entity),
            Err(d) => diagnostics.push(*d),
        }
    }

    project.canonicalize();
    Ok(Loaded {
        project,
        diagnostics,
    })
}
