//! Exports: row data of entities in csv, ndjson or SQL, and artifacts derived from the model,
//! written to one directory by a profile `exports/<name>.toml`.
//!
//! CLI and MCP call the same operation. The only difference is where it may write: the MCP
//! tool is `confined` to `<project>/out/`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use databee_adapter::{
    AdapterError, Bound, DataReader, Dialect, Filter, Page, RowOrder, RowSink, SequenceState,
    TableRead,
};
use databee_export::subset::BATCH;
use databee_export::{
    COLLECTION_FORMAT, COPY_NOT_POSTGRES, CYCLE, Column, DUPLICATE, MaskKey, NO_MATCH,
    NO_PRIMARY_KEY, NOT_A_TABLE, RANDOM_KEY, SENSITIVE_UNMASKED, SequenceValue, SqlDialect,
    TableWriter, UNSUPPORTED, check_profile, check_profile_name, kind_of, parse_profile,
};
use databee_model::{
    DataFormat, Diagnostic, EXPORTS_DIR, Entity, EntityKind, ExportProfile, Id, Project,
    SchemaKind, Severity, file_stem, schema_files,
};
use databee_mongodb::MongodbDataReader;
use databee_mssql::MssqlDataReader;
use databee_mysql::MysqlDataReader;
use databee_postgres::PgDataReader;
use databee_sqlite::SqliteDataReader;
use databee_viz::{to_dbml, to_dictionary, to_json_schemas};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::CoreError;
use crate::changeset::revision_of;
use crate::check::lint_loaded;
use crate::connections;
use crate::export_generate::{GeneratedInfo, drop_read_noise, plan_generate, run_generated};
use crate::export_subset::{
    Extras, JobExtras, MaskedColumns, RowTransform, SelectError, Selection, SubsetInfo, bounds,
    plan_extras, select_subset,
};
use crate::ops::{adapter_err, open_existing};
use crate::project::write_atomic;
use crate::render::{RenderRequest, confined_target, render, write_confined};

/// Directory below the project that MCP exports write to.
pub const OUT_DIR: &str = "out";
/// Name of the manifest inside the output directory.
pub const MANIFEST_FILE: &str = "manifest.json";

const SCHEMA_DIRECTIVE: &str = "#:schema ../.databee/schemas/export.schema.json\n";
const SCHEMA_FILE: &str = ".databee/schemas/export.schema.json";

fn profile_file(name: &str) -> String {
    format!("{EXPORTS_DIR}/{name}.toml")
}

fn default_output(name: &str) -> String {
    format!("{OUT_DIR}/exports/{name}")
}

pub(crate) fn usage(message: impl Into<String>) -> CoreError {
    CoreError::Usage(message.into())
}

// ---------------------------------------------------------------------------------------------
// Profiles

#[derive(Clone, Debug, Serialize)]
pub struct ProfileInfo {
    pub name: String,
    pub file: String,
    /// The connection profile the data part names, if any.
    pub connection: Option<String>,
    pub output: String,
    pub data_entries: usize,
    pub schema_entries: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportListReport {
    pub profiles: Vec<ProfileInfo>,
    /// Profiles that do not parse.
    pub diagnostics: Vec<Diagnostic>,
}

/// The profiles in `exports/`, by name.
pub fn export_list(project_dir: &Path) -> Result<ExportListReport, CoreError> {
    open_existing(project_dir)?;
    let mut report = ExportListReport {
        profiles: Vec::new(),
        diagnostics: Vec::new(),
    };
    let dir = project_dir.join(EXPORTS_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(e) => return Err(usage(format!("cannot read {}: {e}", dir.display()))),
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".toml").map(str::to_owned)
        })
        .collect();
    names.sort();
    for name in names {
        let file = profile_file(&name);
        let text = std::fs::read_to_string(project_dir.join(&file))
            .map_err(|e| usage(format!("cannot read {file}: {e}")))?;
        match parse_profile(&file, &text) {
            Ok(p) => report.profiles.push(ProfileInfo {
                output: p.output.clone().unwrap_or_else(|| default_output(&name)),
                connection: p.connection,
                data_entries: p.data.len(),
                schema_entries: p.schema.len(),
                file,
                name,
            }),
            Err(d) => report.diagnostics.push(*d),
        }
    }
    Ok(report)
}

fn load_profile(
    project_dir: &Path,
    name: &str,
) -> Result<(String, Result<ExportProfile, Box<Diagnostic>>), CoreError> {
    if !check_profile_name(name) {
        return Err(usage(format!(
            "invalid export profile name `{name}`; use letters, digits, `.`, `_` and `-`"
        )));
    }
    let file = profile_file(name);
    let text = std::fs::read_to_string(project_dir.join(&file)).map_err(|e| {
        usage(format!(
            "cannot read {file}: {e}; `databee export list` shows the profiles"
        ))
    })?;
    let parsed = parse_profile(&file, &text);
    Ok((file, parsed))
}

/// One entity to read and the formats it is written in.
pub(crate) struct TableJob<'a> {
    pub(crate) entity: &'a Entity,
    pub(crate) namespace: &'a str,
    pub(crate) qualified: String,
    pub(crate) formats: Vec<DataFormat>,
    /// The `[[data]]` entries (indices) that name the entity.
    pub(crate) entries: Vec<usize>,
}

fn matches(pattern: &str, namespace: &str, name: &str) -> bool {
    match pattern {
        "*" => true,
        p => match p.strip_suffix(".*") {
            Some(ns) => ns == namespace,
            None => p.strip_prefix(namespace).and_then(|r| r.strip_prefix('.')) == Some(name),
        },
    }
}

pub(crate) fn warn(
    rule: &str,
    severity: Severity,
    message: String,
    file: &str,
    path: &str,
) -> Diagnostic {
    Diagnostic::new(rule, severity, message)
        .with_file(file)
        .with_json_path(path)
}

/// Resolves the entity patterns of the data entries against the model.
fn plan_data<'a>(
    project: &'a Project,
    profile: &ExportProfile,
    file: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<TableJob<'a>> {
    let ns_name = |e: &Entity| {
        project
            .namespaces
            .iter()
            .find(|n| n.id == e.namespace)
            .map_or("", |n| n.name.as_str())
    };
    let mut jobs: Vec<TableJob> = Vec::new();
    let mut skipped: Vec<Id> = Vec::new();
    for (i, entry) in profile.data.iter().enumerate() {
        for (j, pattern) in entry.entities.iter().enumerate() {
            let path = format!("$.data[{i}].entities[{j}]");
            let found: Vec<&Entity> = project
                .entities
                .iter()
                .filter(|e| matches(pattern, ns_name(e), &e.name))
                .collect();
            if found.is_empty() {
                diagnostics.push(warn(
                    NO_MATCH,
                    Severity::Error,
                    format!("`{pattern}` matches no entity (use `namespace.entity`, `namespace.*` or `*`)"),
                    file,
                    &path,
                ));
            }
            for e in found {
                let namespace = ns_name(e);
                let qualified = format!("{namespace}.{}", e.name);
                if e.fields.is_empty() {
                    if !skipped.contains(&e.id) {
                        skipped.push(e.id);
                        diagnostics.push(
                            warn(
                                NOT_A_TABLE,
                                Severity::Warning,
                                format!("`{qualified}` has no columns or fields and is skipped"),
                                file,
                                &path,
                            )
                            .with_target(e.id),
                        );
                    }
                    continue;
                }
                if e.kind == EntityKind::Collection && entry.generate.is_some() {
                    diagnostics.push(
                        warn(
                            UNSUPPORTED,
                            Severity::Error,
                            format!(
                                "`{qualified}` is a collection: generated data covers tables only (documents are nested, `_id` is an ObjectId and references between collections are inferred, not enforced)"
                            ),
                            file,
                            &path,
                        )
                        .with_target(e.id),
                    );
                    continue;
                }
                if e.kind == EntityKind::Collection && entry.format != DataFormat::Ndjson {
                    diagnostics.push(
                        warn(
                            COLLECTION_FORMAT,
                            Severity::Error,
                            format!(
                                "`{qualified}` is a collection and cannot be exported as {}; use ndjson (one relaxed Extended JSON document per line)",
                                entry.format.name()
                            ),
                            file,
                            &path,
                        )
                        .with_target(e.id),
                    );
                    continue;
                }
                match jobs.iter_mut().find(|job| job.entity.id == e.id) {
                    Some(job) if job.formats.contains(&entry.format) => {
                        if !job.entries.contains(&i) {
                            job.entries.push(i);
                        }
                        diagnostics.push(warn(
                            DUPLICATE,
                            Severity::Warning,
                            format!(
                                "`{qualified}` as {} is already exported by an earlier entry",
                                entry.format.name()
                            ),
                            file,
                            &path,
                        ));
                    }
                    Some(job) => {
                        job.formats.push(entry.format);
                        if !job.entries.contains(&i) {
                            job.entries.push(i);
                        }
                    }
                    None => jobs.push(TableJob {
                        entity: e,
                        namespace,
                        qualified,
                        formats: vec![entry.format],
                        entries: vec![i],
                    }),
                }
            }
        }
    }
    // Two entities must not end up in one file.
    let mut stems: BTreeMap<String, &str> = BTreeMap::new();
    for job in &jobs {
        let stem = file_stem_of(job);
        if let Some(first) = stems.insert(stem.clone(), &job.qualified) {
            diagnostics.push(
                warn(
                    DUPLICATE,
                    Severity::Error,
                    format!(
                        "`{first}` and `{}` map to the same file name `{stem}`",
                        job.qualified
                    ),
                    file,
                    "$.data",
                )
                .with_target(job.entity.id),
            );
        }
    }
    for job in &jobs {
        if job.entity.primary_key.is_none() {
            diagnostics.push(
                Diagnostic::new(
                    NO_PRIMARY_KEY,
                    Severity::Warning,
                    format!(
                        "`{}` has no primary key; its rows are sorted by all columns",
                        job.qualified
                    ),
                )
                .with_target(job.entity.id)
                .with_file(format!(
                    "schema/{}/{}.json",
                    file_stem(job.namespace),
                    file_stem(&job.entity.name)
                )),
            );
        }
    }
    order_for_loading(jobs, file, diagnostics)
}

/// Parents before children, so that SQL files load into a database that has the foreign
/// keys. Ties go by qualified name. Cycles are broken at a nullable or deferrable key; a
/// cycle of hard keys is reported (`DB-EXP-008`) and the tables stay in name order.
fn order_for_loading<'a>(
    jobs: Vec<TableJob<'a>>,
    file: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<TableJob<'a>> {
    struct Dep {
        child: usize,
        parent: usize,
        soft: bool,
        active: bool,
    }
    let mut deps = Vec::new();
    for (i, job) in jobs.iter().enumerate() {
        for fk in &job.entity.foreign_keys {
            let Some(parent) = jobs.iter().position(|j| j.entity.id == fk.target_entity) else {
                continue;
            };
            if parent == i {
                continue;
            }
            let nullable = fk
                .fields
                .iter()
                .all(|id| job.entity.fields.iter().any(|f| f.id == *id && f.nullable));
            let deferrable = fk
                .extensions
                .0
                .get("postgres")
                .and_then(|e| e.data.get("deferrable"))
                .and_then(|v| v.as_bool())
                == Some(true);
            deps.push(Dep {
                child: i,
                parent,
                // An inferred reference is never enforced, so a cycle of them is harmless.
                soft: nullable || deferrable || fk.meta.origin == databee_model::Origin::Inferred,
                active: true,
            });
        }
    }
    let mut placed = vec![false; jobs.len()];
    let mut order = Vec::with_capacity(jobs.len());
    let mut cycle_reported = false;
    while order.len() < jobs.len() {
        let ready = |placed: &[bool], deps: &[Dep]| {
            (0..jobs.len())
                .filter(|&i| !placed[i])
                .filter(|&i| {
                    deps.iter()
                        .all(|d| d.child != i || !d.active || placed[d.parent])
                })
                .min_by(|&a, &b| jobs[a].qualified.cmp(&jobs[b].qualified))
        };
        let mut next = ready(&placed, &deps);
        if next.is_none() {
            for d in deps.iter_mut().filter(|d| d.soft && !placed[d.child]) {
                d.active = false;
            }
            next = ready(&placed, &deps);
        }
        let next = match next {
            Some(i) => i,
            None => {
                let mut stuck: Vec<&str> = (0..jobs.len())
                    .filter(|&i| !placed[i])
                    .map(|i| jobs[i].qualified.as_str())
                    .collect();
                stuck.sort_unstable();
                if !cycle_reported {
                    cycle_reported = true;
                    diagnostics.push(warn(
                        CYCLE,
                        Severity::Warning,
                        format!(
                            "tables {} reference each other through foreign keys that are neither nullable nor deferrable; no load order satisfies them: load with constraints deferred or disabled (for example `SET session_replication_role = replica`)",
                            stuck.join(", ")
                        ),
                        file,
                        "$.data",
                    ));
                }
                let first = (0..jobs.len())
                    .filter(|&i| !placed[i])
                    .min_by(|&a, &b| jobs[a].qualified.cmp(&jobs[b].qualified))
                    .expect("unplaced table");
                for d in deps.iter_mut().filter(|d| d.child == first) {
                    d.active = false;
                }
                first
            }
        };
        placed[next] = true;
        order.push(next);
    }
    let mut slots: Vec<Option<TableJob>> = jobs.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|i| slots[i].take().expect("each table once"))
        .collect()
}

pub(crate) fn file_stem_of(job: &TableJob) -> String {
    format!(
        "{}.{}",
        file_stem(job.namespace),
        file_stem(&job.entity.name)
    )
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportCheckReport {
    pub profile: String,
    pub file: String,
    pub output: String,
    /// The data part needs a database connection (the schema part never does).
    pub needs_connection: bool,
    pub connection: Option<String>,
    /// The entities the data part reads, by qualified name, with their formats.
    pub tables: Vec<CheckedTable>,
    /// The subset the data part would take, without counts (they need the data).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subset: Option<SubsetInfo>,
    /// The masked columns with their strategy, never values.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub masked: MaskedColumns,
    /// What generated data would be made (row counts only for a fixed number of rows).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedInfo>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckedTable {
    pub entity: String,
    pub formats: Vec<&'static str>,
}

/// Validates a profile against the model without running it.
pub fn export_check(project_dir: &Path, name: &str) -> Result<ExportCheckReport, CoreError> {
    let loaded = open_existing(project_dir)?;
    let (file, parsed) = load_profile(project_dir, name)?;
    let mut report = ExportCheckReport {
        profile: name.to_owned(),
        file: file.clone(),
        output: default_output(name),
        needs_connection: false,
        connection: None,
        tables: Vec::new(),
        subset: None,
        masked: BTreeMap::new(),
        generated: None,
        diagnostics: Vec::new(),
    };
    let profile = match parsed {
        Ok(p) => p,
        Err(d) => {
            report.diagnostics.push(*d);
            return Ok(report);
        }
    };
    report.output = profile.output.clone().unwrap_or(report.output);
    report.needs_connection = profile.data.iter().any(|d| d.generate.is_none());
    report.connection = profile.connection.clone();
    report.diagnostics = check_profile(&file, &profile);
    if !report.diagnostics.iter().any(Diagnostic::is_error) {
        let generating = profile.data.iter().any(|d| d.generate.is_some());
        let jobs = plan_data(&loaded.project, &profile, &file, &mut report.diagnostics);
        let mut scratch = Vec::new();
        let extras = plan_extras(
            &loaded.project,
            &profile,
            &file,
            &jobs,
            if generating {
                &mut scratch
            } else {
                &mut report.diagnostics
            },
        );
        if generating {
            drop_read_noise(&mut report.diagnostics);
            report.generated = Some(
                plan_generate(
                    &loaded.project,
                    &profile,
                    &file,
                    &jobs,
                    &mut report.diagnostics,
                )
                .info,
            );
        }
        report.subset = extras.subset.as_ref().map(|s| s.info(&jobs, &extras.jobs));
        report.masked = extras.masked;
        report.tables = jobs
            .iter()
            .map(|j| CheckedTable {
                entity: j.qualified.clone(),
                formats: j.formats.iter().map(|f| f.name()).collect(),
            })
            .collect();
    }
    Ok(report)
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileSaveReport {
    pub saved: bool,
    pub file: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// Validates `content` as the profile `name` and writes `exports/<name>.toml`, nowhere else.
/// An invalid profile is not written. The file gets the `#:schema` line that points editors
/// at the JSON Schema of profiles.
pub fn save_export_profile(
    project_dir: &Path,
    name: &str,
    content: &str,
) -> Result<ProfileSaveReport, CoreError> {
    let loaded = open_existing(project_dir)?;
    if !check_profile_name(name) {
        return Err(usage(format!(
            "invalid export profile name `{name}`; use letters, digits, `.`, `_` and `-`"
        )));
    }
    let file = profile_file(name);
    let mut report = ProfileSaveReport {
        saved: false,
        file: file.clone(),
        diagnostics: Vec::new(),
    };
    let profile = match parse_profile(&file, content) {
        Ok(p) => p,
        Err(d) => {
            report.diagnostics.push(*d);
            return Ok(report);
        }
    };
    report.diagnostics = check_profile(&file, &profile);
    let generating = profile.data.iter().any(|d| d.generate.is_some());
    let jobs = plan_data(&loaded.project, &profile, &file, &mut report.diagnostics);
    let mut scratch = Vec::new();
    plan_extras(
        &loaded.project,
        &profile,
        &file,
        &jobs,
        if generating {
            &mut scratch
        } else {
            &mut report.diagnostics
        },
    );
    if generating {
        drop_read_noise(&mut report.diagnostics);
        plan_generate(
            &loaded.project,
            &profile,
            &file,
            &jobs,
            &mut report.diagnostics,
        );
    }
    if report.diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(report);
    }
    let text = if content.starts_with("#:schema") {
        content.to_owned()
    } else {
        format!("{SCHEMA_DIRECTIVE}{content}")
    };
    write_confined(
        project_dir,
        EXPORTS_DIR,
        Path::new(&format!("{name}.toml")),
        &text,
    )?;
    // Projects from before exports have no schema file for profiles yet.
    let schema = project_dir.join(SCHEMA_FILE);
    if !schema.exists()
        && let Some(text) = schema_files()
            .into_iter()
            .find(|(p, _)| p.as_str() == SCHEMA_FILE)
            .map(|(_, t)| t)
    {
        write_atomic(&schema, &text)?;
    }
    report.saved = true;
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Running a profile

pub struct ExportRequest<'a> {
    pub project_dir: &'a Path,
    /// Directory holding `connections.toml`.
    pub config_dir: &'a Path,
    pub profile: &'a str,
    /// Connection profile for the data part; overrides the one in the profile.
    pub connection: Option<&'a str>,
    /// Connection URL for the data part (never together with `connection`).
    pub url: Option<&'a str>,
    /// Output directory instead of the profile's (any directory; not with `confined`).
    pub output: Option<&'a Path>,
    /// Write only below `<project>/out/` (the MCP tool).
    pub confined: bool,
    /// A warning about sensitive columns without a `mask` rule stops the run.
    pub strict: bool,
    /// The secret of the masks; `None` reads `DATABEE_MASK_KEY`, and without it the run uses a
    /// random key. Never written to a file or a report.
    pub mask_key: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportedFile {
    /// Relative to the output directory.
    pub path: String,
    /// `data` or `schema`.
    pub kind: &'static str,
    /// The data format, or the kind of schema export.
    pub format: String,
    /// The entity of a data file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportReport {
    pub profile: String,
    /// The output directory (relative to the project for a confined run).
    pub output: String,
    pub revision: String,
    /// The exported tables, parents before children: the order to load SQL files in.
    pub load_order: Vec<String>,
    /// Owned sequences of the exported tables, as read in the transaction.
    pub sequences: Vec<SequenceInfo>,
    /// The subset that was taken, with the rows per entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subset: Option<SubsetInfo>,
    /// The masked columns with their strategy, never values.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub masked: MaskedColumns,
    /// The plan of generated data: seed, rows and rules per entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedInfo>,
    /// Nothing was written if there are error diagnostics.
    pub written: bool,
    /// Sorted by path; the manifest lists the same files.
    pub files: Vec<ExportedFile>,
    pub manifest: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SequenceInfo {
    pub sequence: String,
    pub table: String,
    pub last_value: i64,
    pub is_called: bool,
}

/// The content of `manifest.json`: no timestamps, so two runs write the same bytes.
#[derive(Serialize)]
struct Manifest<'a> {
    format_version: u32,
    profile: &'a str,
    model_revision: &'a str,
    load_order: &'a [String],
    sequences: &'a [SequenceInfo],
    #[serde(skip_serializing_if = "Option::is_none")]
    subset: Option<&'a SubsetInfo>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    masked: &'a MaskedColumns,
    #[serde(skip_serializing_if = "Option::is_none")]
    generated: Option<&'a GeneratedInfo>,
    files: &'a [ExportedFile],
}

/// Where the files of a run go.
pub(crate) struct Target {
    /// Directory of a free run.
    pub(crate) dir: PathBuf,
    /// For a confined run: the output directory below `<project>/out/`.
    confined: Option<(PathBuf, PathBuf)>,
}

impl Target {
    pub(crate) fn file(&self, rel: &str) -> Result<PathBuf, CoreError> {
        match &self.confined {
            Some((project, below_out)) => confined_target(project, OUT_DIR, &below_out.join(rel)),
            None => {
                let path = self.dir.join(rel);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| usage(format!("cannot create {}: {e}", parent.display())))?;
                }
                Ok(path)
            }
        }
    }
}

fn resolve_target(
    req: &ExportRequest,
    profile: &ExportProfile,
    name: &str,
) -> Result<Target, CoreError> {
    if req.confined {
        if req.output.is_some() {
            return Err(usage(
                "a confined export cannot choose another output directory",
            ));
        }
        let output = profile
            .output
            .clone()
            .unwrap_or_else(|| default_output(name));
        let below_out = Path::new(&output).strip_prefix(OUT_DIR).map_err(|_| {
            usage(format!(
                "the profile writes to `{output}`; this export only writes below {OUT_DIR}/ of the project"
            ))
        })?;
        if below_out.as_os_str().is_empty() {
            return Err(usage(format!(
                "the profile writes to `{output}`; use a directory below it"
            )));
        }
        return Ok(Target {
            dir: Path::new(&output).to_owned(),
            confined: Some((req.project_dir.to_owned(), below_out.to_owned())),
        });
    }
    let dir = match req.output {
        Some(dir) => dir.to_owned(),
        None => req.project_dir.join(
            profile
                .output
                .clone()
                .unwrap_or_else(|| default_output(name)),
        ),
    };
    Ok(Target {
        dir,
        confined: None,
    })
}

/// A file written through a temporary name, hashed on the way.
pub(crate) struct OutFile {
    tmp: PathBuf,
    target: PathBuf,
    writer: BufWriter<File>,
    hasher: Sha256,
    bytes: u64,
    done: bool,
}

impl OutFile {
    pub(crate) fn create(target: PathBuf) -> Result<Self, CoreError> {
        let mut tmp_name = std::ffi::OsString::from(".");
        tmp_name.push(target.file_name().expect("file name"));
        tmp_name.push(".tmp");
        let tmp = target.with_file_name(tmp_name);
        let file = File::create(&tmp)
            .map_err(|e| usage(format!("cannot write {}: {e}", target.display())))?;
        Ok(OutFile {
            tmp,
            target,
            writer: BufWriter::with_capacity(64 * 1024, file),
            hasher: Sha256::new(),
            bytes: 0,
            done: false,
        })
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.hasher.update(data);
        self.bytes += data.len() as u64;
        self.writer.write_all(data)
    }

    pub(crate) fn finish(mut self) -> Result<(u64, String), CoreError> {
        let fail = |target: &Path, e: std::io::Error| {
            usage(format!("cannot write {}: {e}", target.display()))
        };
        self.writer.flush().map_err(|e| fail(&self.target, e))?;
        std::fs::rename(&self.tmp, &self.target).map_err(|e| fail(&self.target, e))?;
        self.done = true;
        Ok((self.bytes, format!("{:x}", self.hasher.clone().finalize())))
    }
}

impl Drop for OutFile {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// A schema artifact held in memory until it is written.
pub(crate) struct Artifact {
    pub(crate) path: String,
    pub(crate) format: &'static str,
    pub(crate) content: String,
}

fn push(out: &mut Vec<Artifact>, format: &'static str, path: String, content: String) {
    out.push(Artifact {
        path,
        format,
        content,
    });
}

fn schema_artifacts(
    req: &ExportRequest,
    project: &Project,
    loaded_diagnostics: &[Diagnostic],
    profile: &ExportProfile,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<Artifact>, CoreError> {
    let mut out: Vec<Artifact> = Vec::new();
    let mut seen: Vec<(SchemaKind, String)> = Vec::new();
    let file = profile_file(req.profile);
    for (i, s) in profile.schema.iter().enumerate() {
        let key = match s.kind {
            SchemaKind::Diagram => String::new(),
            _ => s.kind.name().to_owned(),
        };
        if s.kind != SchemaKind::Diagram && seen.contains(&(s.kind, key.clone())) {
            diagnostics.push(warn(
                DUPLICATE,
                Severity::Warning,
                format!(
                    "`{}` is already exported by an earlier entry",
                    s.kind.name()
                ),
                &file,
                &format!("$.schema[{i}]"),
            ));
            continue;
        }
        seen.push((s.kind, key));
        match s.kind {
            SchemaKind::Ddl => match crate::ddl::emit(project, None) {
                Ok(artifact) => {
                    diagnostics.extend(artifact.diagnostics.iter().cloned());
                    push(
                        &mut out,
                        s.kind.name(),
                        "schema/schema.sql".into(),
                        artifact.to_sql(),
                    );
                }
                Err(errors) => diagnostics.extend(errors),
            },
            SchemaKind::Dbml => {
                let (text, losses) = to_dbml(project);
                diagnostics.extend(losses);
                push(&mut out, s.kind.name(), "schema/schema.dbml".into(), text);
            }
            SchemaKind::JsonSchema => {
                let (files, losses) = to_json_schemas(project);
                diagnostics.extend(losses);
                for f in files {
                    push(
                        &mut out,
                        s.kind.name(),
                        format!("schema/json-schema/{}", f.name),
                        f.content,
                    );
                }
            }
            SchemaKind::Dictionary => {
                let findings = s.findings.unwrap_or(false).then(|| {
                    let mut all = loaded_diagnostics.to_vec();
                    all.extend(lint_loaded(project));
                    all
                });
                let d = to_dictionary(project, findings.as_deref());
                push(
                    &mut out,
                    s.kind.name(),
                    "schema/dictionary.md".into(),
                    d.markdown,
                );
                push(
                    &mut out,
                    s.kind.name(),
                    "schema/dictionary.html".into(),
                    d.html,
                );
            }
            SchemaKind::Diagram => {
                let view = s.view.map_or("erd", |v| v.name());
                let format = s.format.map_or("svg", |f| f.name());
                let report = render(&RenderRequest {
                    project_dir: req.project_dir,
                    view,
                    schemas: &s.schemas,
                    entity: s.entity.as_deref(),
                    depth: s.depth.unwrap_or(1),
                    from: s.from.as_deref(),
                    detail: s.detail.map_or("columns", |d| d.name()),
                    theme: s.theme.map_or("light", |t| t.name()),
                    format,
                })?;
                diagnostics.extend(report.warnings);
                if report.manifest.is_some() {
                    let mut stem = format!("schema/diagram-{view}");
                    if let Some(e) = &s.entity {
                        stem = format!("{stem}-{}", file_stem(e));
                    }
                    let mut path = format!("{stem}.{format}");
                    let mut n = 2;
                    while out.iter().any(|a| a.path == path) {
                        path = format!("{stem}-{n}.{format}");
                        n += 1;
                    }
                    push(&mut out, s.kind.name(), path, report.content);
                }
            }
        }
    }
    Ok(out)
}

/// One table being written in all its formats.
struct Output {
    format: DataFormat,
    writer: TableWriter,
    file: OutFile,
    /// Indices of the columns this format writes (generated columns are left out of SQL).
    columns: Vec<usize>,
    path: String,
    buf: Vec<u8>,
}

/// Reads the tables of any dialect; the dialect of the connection decides.
pub(crate) enum AnyReader {
    Postgres(PgDataReader),
    Mysql(MysqlDataReader),
    Mssql(MssqlDataReader),
    Sqlite(SqliteDataReader),
    Mongodb(MongodbDataReader),
}

impl AnyReader {
    pub(crate) async fn connect(r: &connections::Resolved) -> Result<Self, AdapterError> {
        Ok(match r.dialect {
            Dialect::Postgres => {
                AnyReader::Postgres(PgDataReader::connect(&r.url, r.password.as_deref()).await?)
            }
            Dialect::Mysql => {
                AnyReader::Mysql(MysqlDataReader::connect(&r.url, r.password.as_deref()).await?)
            }
            Dialect::Sqlite => AnyReader::Sqlite(SqliteDataReader::connect(&r.url).await?),
            Dialect::Mssql => {
                AnyReader::Mssql(MssqlDataReader::connect(&r.url, r.password.as_deref()).await?)
            }
            Dialect::Mongodb => {
                AnyReader::Mongodb(MongodbDataReader::connect(&r.url, r.password.as_deref()).await?)
            }
        })
    }

    pub(crate) async fn read_table(
        &mut self,
        table: &TableRead,
        sink: RowSink<'_>,
    ) -> Result<u64, AdapterError> {
        match self {
            AnyReader::Postgres(r) => r.read_table(table, sink).await,
            AnyReader::Mysql(r) => r.read_table(table, sink).await,
            AnyReader::Mssql(r) => r.read_table(table, sink).await,
            AnyReader::Sqlite(r) => r.read_table(table, sink).await,
            AnyReader::Mongodb(r) => r.read_table(table, sink).await,
        }
    }

    async fn read_sequences(
        &mut self,
        tables: &[(String, String)],
    ) -> Result<Vec<SequenceState>, AdapterError> {
        match self {
            AnyReader::Postgres(r) => r.read_sequences(tables).await,
            AnyReader::Mysql(r) => r.read_sequences(tables).await,
            AnyReader::Mssql(r) => r.read_sequences(tables).await,
            AnyReader::Sqlite(r) => r.read_sequences(tables).await,
            AnyReader::Mongodb(r) => r.read_sequences(tables).await,
        }
    }

    pub(crate) async fn count_rows(
        &mut self,
        schema: &str,
        table: &str,
    ) -> Result<u64, AdapterError> {
        match self {
            AnyReader::Postgres(r) => r.count_rows(schema, table).await,
            AnyReader::Mysql(r) => r.count_rows(schema, table).await,
            AnyReader::Mssql(r) => r.count_rows(schema, table).await,
            AnyReader::Sqlite(r) => r.count_rows(schema, table).await,
            AnyReader::Mongodb(r) => r.count_rows(schema, table).await,
        }
    }

    pub(crate) async fn finish(self) -> Result<(), AdapterError> {
        match self {
            AnyReader::Postgres(r) => r.finish().await,
            AnyReader::Mysql(r) => r.finish().await,
            AnyReader::Mssql(r) => r.finish().await,
            AnyReader::Sqlite(r) => r.finish().await,
            AnyReader::Mongodb(r) => r.finish().await,
        }
    }
}

pub(crate) fn sql_dialect(d: Dialect) -> SqlDialect {
    match d {
        Dialect::Postgres => SqlDialect::Postgres,
        Dialect::Mysql => SqlDialect::Mysql,
        Dialect::Sqlite => SqlDialect::Sqlite,
        Dialect::Mssql => SqlDialect::Mssql,
        // Documents are written by `export_collection`, not by a `TableWriter`.
        Dialect::Mongodb => SqlDialect::Postgres,
    }
}

/// How the values of a column are written. A MySQL `bit` is read as its number, which a SQL
/// literal must not quote (a quoted `'5'` would be the byte of the character).
pub(crate) fn column_kind(f: &databee_model::Field, dialect: Dialect) -> databee_export::Kind {
    let bit = dialect == Dialect::Mysql
        && f.extensions
            .0
            .get("mysql")
            .and_then(|e| e.data.get("type"))
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.starts_with("bit"));
    if bit {
        databee_export::Kind::Int
    } else {
        kind_of(&f.ty)
    }
}

/// A computed column: not written by the SQL formats. A SQL Server `rowversion` is set by the
/// server and cannot be inserted either.
pub(crate) fn is_generated(f: &databee_model::Field, dialect: Dialect) -> bool {
    let data = f.extensions.0.get(dialect.as_str()).map(|e| &e.data);
    data.and_then(|d| d.get("generated")).is_some()
        || (dialect == Dialect::Mssql
            && data.and_then(|d| d.get("type")).and_then(|t| t.as_str()) == Some("rowversion"))
}

/// A SQL Server identity column: the `sql-insert` statements write its values explicitly.
pub(crate) fn has_identity(f: &databee_model::Field) -> bool {
    f.extensions
        .0
        .get("mssql")
        .and_then(|e| e.data.get("identity"))
        .is_some()
}

pub(crate) fn identity_always(f: &databee_model::Field) -> bool {
    f.extensions
        .0
        .get("postgres")
        .and_then(|e| e.data.get("identity"))
        .and_then(|v| v.as_str())
        == Some("always")
}

pub(crate) fn io_failure(path: &Path, e: std::io::Error) -> CoreError {
    usage(format!("cannot write {}: {e}", path.display()))
}

/// What `export_table` needs besides the entity: where to write, how the connection is
/// called in messages, and the subset and mask key of the run.
struct RunCtx<'a> {
    target: &'a Target,
    resolved: &'a connections::Resolved,
    states: &'a [SequenceState],
    key: Option<&'a MaskKey>,
    selection: Option<&'a Selection>,
    /// A subset exists and the entity is not related to a root.
    unrelated_is_empty: bool,
}

async fn export_table(
    reader: &mut AnyReader,
    dialect: Dialect,
    job: &TableJob<'_>,
    extras: &JobExtras,
    keys: Option<&[databee_export::subset::Tuple]>,
    ctx: &RunCtx<'_>,
) -> Result<Vec<ExportedFile>, CoreError> {
    let (target, resolved, states) = (ctx.target, ctx.resolved, ctx.states);
    let e = job.entity;
    if e.kind == EntityKind::Collection {
        if ctx.unrelated_is_empty {
            return export_empty_collection(job, target).await;
        }
        return export_collection(reader, job, target, resolved).await;
    }
    let sql = |f: DataFormat| matches!(f, DataFormat::SqlInsert | DataFormat::SqlCopy);
    let mut outputs = Vec::new();
    for &format in &job.formats {
        let columns: Vec<usize> = e
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| !(sql(format) && is_generated(f, dialect)))
            .map(|(i, _)| i)
            .collect();
        let writer = TableWriter::new(
            format,
            job.namespace,
            &e.name,
            columns
                .iter()
                .map(|&i| Column {
                    name: e.fields[i].name.clone(),
                    kind: column_kind(&e.fields[i], dialect),
                })
                .collect(),
            format == DataFormat::SqlInsert
                && match dialect {
                    Dialect::Postgres => columns.iter().any(|&i| identity_always(&e.fields[i])),
                    Dialect::Mssql => columns.iter().any(|&i| has_identity(&e.fields[i])),
                    _ => false,
                },
        )
        .with_dialect(sql_dialect(dialect));
        let mut writer = writer;
        if sql(format) {
            writer.set_sequences(
                states
                    .iter()
                    .filter(|q| q.table_schema == job.namespace && q.table == e.name)
                    .map(|q| SequenceValue {
                        schema: q.schema.clone(),
                        name: q.name.clone(),
                        last_value: q.last_value,
                        is_called: q.is_called,
                        owned_by_column: None,
                    })
                    .collect(),
            );
        }
        let path = format!("data/{}.{}", file_stem_of(job), format.extension());
        let file = OutFile::create(target.file(&path)?)?;
        outputs.push(Output {
            format,
            writer,
            file,
            columns,
            path,
            buf: Vec::new(),
        });
    }
    let field_name = |id: &Id| {
        e.fields
            .iter()
            .find(|f| f.id == *id)
            .map(|f| f.name.clone())
            .expect("validated: key fields exist")
    };
    let key_columns: Vec<String> = match &e.primary_key {
        Some(k) => k.fields.iter().map(field_name).collect(),
        None => Vec::new(),
    };
    let mut request = TableRead {
        schema: job.namespace.to_owned(),
        table: e.name.clone(),
        columns: e.fields.iter().map(|f| f.name.clone()).collect(),
        order: match &e.primary_key {
            Some(_) => RowOrder::Columns(key_columns.clone()),
            None => RowOrder::AllColumns,
        },
        page: Page::default(),
    };
    for o in &mut outputs {
        o.writer.begin(&mut o.buf);
        o.file
            .write(&o.buf)
            .map_err(|e| usage(format!("cannot write {}: {e}", o.path)))?;
        o.buf.clear();
    }
    let mut transform = RowTransform::new(job, extras, ctx.key, ctx.selection.map(|s| &s.closure));
    let mut write_error: Option<std::io::Error> = None;
    let mut failure: Option<String> = None;
    let mut sink = |input: &[Option<&str>]| -> Result<(), AdapterError> {
        let masked;
        let refs: Vec<Option<&str>>;
        let values: &[Option<&str>] = match transform.as_mut() {
            None => input,
            Some(t) => match t.apply(input) {
                Ok(row) => {
                    masked = row;
                    refs = masked.iter().map(|v| v.as_deref()).collect();
                    &refs
                }
                Err(message) => {
                    failure = Some(message);
                    return Err(AdapterError::Query("masking the export failed".to_owned()));
                }
            },
        };
        for o in &mut outputs {
            if o.columns.len() == values.len() {
                o.writer.row(values, &mut o.buf);
            } else {
                let picked: Vec<Option<&str>> = o.columns.iter().map(|&i| values[i]).collect();
                o.writer.row(&picked, &mut o.buf);
            }
            if let Err(e) = o.file.write(&o.buf) {
                write_error = Some(e);
                return Err(AdapterError::Query("writing the export failed".to_owned()));
            }
            o.buf.clear();
        }
        Ok(())
    };
    let read: Result<u64, AdapterError> = match (keys, ctx.unrelated_is_empty) {
        (Some(keys), _) => {
            let mut total = 0u64;
            let mut result = Ok(());
            for chunk in keys.chunks(BATCH) {
                request.page.filters = vec![Filter::In {
                    columns: key_columns.clone(),
                    rows: chunk.iter().map(bounds).collect::<Vec<Vec<Bound>>>(),
                }];
                match reader.read_table(&request, &mut sink).await {
                    Ok(n) => total += n,
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            result.map(|()| total)
        }
        (None, true) => Ok(0),
        (None, false) => reader.read_table(&request, &mut sink).await,
    };
    let rows = match read {
        Ok(n) => n,
        Err(e) => {
            return Err(match (write_error, failure) {
                (Some(io), _) => io_failure(Path::new(&outputs[0].path), io),
                (None, Some(message)) => usage(message),
                (None, None) => adapter_err(resolved, e),
            });
        }
    };
    let mut files = Vec::new();
    for mut o in outputs {
        o.writer.finish(&mut o.buf);
        o.file
            .write(&o.buf)
            .map_err(|e| usage(format!("cannot write {}: {e}", o.path)))?;
        let (bytes, sha256) = o.file.finish()?;
        files.push(ExportedFile {
            path: o.path,
            kind: "data",
            format: o.format.name().to_owned(),
            entity: Some(job.qualified.clone()),
            rows: Some(rows),
            bytes,
            sha256,
        });
    }
    Ok(files)
}

/// A collection a subset leaves out: an empty ndjson file.
async fn export_empty_collection(
    job: &TableJob<'_>,
    target: &Target,
) -> Result<Vec<ExportedFile>, CoreError> {
    let path = format!(
        "data/{}.{}",
        file_stem_of(job),
        DataFormat::Ndjson.extension()
    );
    let file = OutFile::create(target.file(&path)?)?;
    let (bytes, sha256) = file.finish()?;
    Ok(vec![ExportedFile {
        path,
        kind: "data",
        format: DataFormat::Ndjson.name().to_owned(),
        entity: Some(job.qualified.clone()),
        rows: Some(0),
        bytes,
        sha256,
    }])
}

/// One collection as ndjson: each document as a line of relaxed Extended JSON, by `_id`.
async fn export_collection(
    reader: &mut AnyReader,
    job: &TableJob<'_>,
    target: &Target,
    resolved: &connections::Resolved,
) -> Result<Vec<ExportedFile>, CoreError> {
    let e = job.entity;
    let path = format!(
        "data/{}.{}",
        file_stem_of(job),
        DataFormat::Ndjson.extension()
    );
    let mut file = OutFile::create(target.file(&path)?)?;
    let request = TableRead {
        schema: job.namespace.to_owned(),
        table: e.name.clone(),
        columns: Vec::new(),
        order: RowOrder::Columns(vec!["_id".to_owned()]),
        page: databee_adapter::Page::default(),
    };
    let mut write_error: Option<std::io::Error> = None;
    let read = reader
        .read_table(&request, &mut |values| {
            let line = values[0].unwrap_or_default();
            let result = file.write(line.as_bytes()).and_then(|()| file.write(b"\n"));
            if let Err(e) = result {
                write_error = Some(e);
                return Err(AdapterError::Query("writing the export failed".to_owned()));
            }
            Ok(())
        })
        .await;
    let rows = match read {
        Ok(n) => n,
        Err(err) => {
            return Err(match write_error {
                Some(io) => io_failure(Path::new(&path), io),
                None => adapter_err(resolved, err),
            });
        }
    };
    let (bytes, sha256) = file.finish()?;
    Ok(vec![ExportedFile {
        path,
        kind: "data",
        format: DataFormat::Ndjson.name().to_owned(),
        entity: Some(job.qualified.clone()),
        rows: Some(rows),
        bytes,
        sha256,
    }])
}

pub(crate) fn write_file(
    target: &Target,
    rel: &str,
    content: &str,
) -> Result<ExportedFile, CoreError> {
    let mut file = OutFile::create(target.file(rel)?)?;
    file.write(content.as_bytes())
        .map_err(|e| usage(format!("cannot write {rel}: {e}")))?;
    let (bytes, sha256) = file.finish()?;
    Ok(ExportedFile {
        path: rel.to_owned(),
        kind: "schema",
        format: String::new(),
        entity: None,
        rows: None,
        bytes,
        sha256,
    })
}

/// Runs the profile `req.profile`: schema artifacts first, then the data, then the manifest.
/// If the profile or the model has errors, or the data part cannot connect, nothing is written.
pub async fn run_export(req: ExportRequest<'_>) -> Result<ExportReport, CoreError> {
    let (file, parsed) = load_profile(req.project_dir, req.profile)?;
    run_profile(req, file, parsed).await
}

/// Runs a profile that is already parsed (`file` names it in diagnostics).
pub(crate) async fn run_profile(
    req: ExportRequest<'_>,
    file: String,
    parsed: Result<ExportProfile, Box<Diagnostic>>,
) -> Result<ExportReport, CoreError> {
    let loaded = open_existing(req.project_dir)?;
    let mut report = ExportReport {
        profile: req.profile.to_owned(),
        output: String::new(),
        revision: String::new(),
        load_order: Vec::new(),
        sequences: Vec::new(),
        subset: None,
        masked: BTreeMap::new(),
        generated: None,
        written: false,
        files: Vec::new(),
        manifest: None,
        diagnostics: loaded.diagnostics.clone(),
    };
    let profile = match parsed {
        Ok(p) => p,
        Err(d) => {
            report.diagnostics.push(*d);
            return Ok(report);
        }
    };
    report.diagnostics.extend(check_profile(&file, &profile));
    if loaded.project.dialect != Dialect::Postgres {
        for (i, d) in profile.data.iter().enumerate() {
            if d.format == DataFormat::SqlCopy {
                report.diagnostics.push(
                    Diagnostic::error(
                        COPY_NOT_POSTGRES,
                        format!(
                            "the format sql-copy is PostgreSQL only; the project dialect is {}",
                            loaded.project.dialect
                        ),
                    )
                    .with_file(&file)
                    .with_json_path(format!("$.data[{i}].format")),
                );
            }
        }
    }
    if report.diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(report);
    }
    let project = &loaded.project;
    let generating = profile.data.iter().any(|d| d.generate.is_some());
    let jobs = plan_data(project, &profile, &file, &mut report.diagnostics);
    let mut scratch = Vec::new();
    let extras: Extras = plan_extras(
        project,
        &profile,
        &file,
        &jobs,
        if generating {
            &mut scratch
        } else {
            &mut report.diagnostics
        },
    );
    let mut plan = None;
    if generating {
        drop_read_noise(&mut report.diagnostics);
        plan = Some(plan_generate(
            project,
            &profile,
            &file,
            &jobs,
            &mut report.diagnostics,
        ));
    }
    if req.strict && !generating {
        for d in &mut report.diagnostics {
            if d.rule_id == SENSITIVE_UNMASKED {
                d.severity = Severity::Error;
                d.message.push_str(" (`--strict`)");
            }
        }
    }
    let artifacts = schema_artifacts(
        &req,
        project,
        &loaded.diagnostics,
        &profile,
        &mut report.diagnostics,
    )?;
    if report.diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(report);
    }
    report.revision = revision_of(project)?;
    report.load_order = jobs.iter().map(|j| j.qualified.clone()).collect();
    let target = resolve_target(&req, &profile, req.profile)?;
    report.output = target.dir.display().to_string();

    if let Some(plan) = plan {
        return run_generated(
            &req, project, &profile, &jobs, plan, &artifacts, &target, report,
        );
    }

    // Connect before anything is written.
    let mut reader = None;
    let mut resolved = None;
    if !jobs.is_empty() {
        // `--url` replaces the connection the profile names.
        let connection = match req.url {
            Some(_) => req.connection,
            None => req.connection.or(profile.connection.as_deref()),
        };
        let r = connections::resolve(req.config_dir, connection, req.url)?;
        report.diagnostics.extend(r.diagnostics.iter().cloned());
        if r.dialect != project.dialect {
            return Err(usage(format!(
                "the connection `{}` is {} but the project is {}; the model describes the tables it reads",
                r.name, r.dialect, project.dialect
            )));
        }
        reader = Some(
            AnyReader::connect(&r)
                .await
                .map_err(|e| adapter_err(&r, e))?,
        );
        resolved = Some(r);
    }
    let masked_any = extras
        .jobs
        .iter()
        .any(|e| e.masks.iter().any(Option::is_some));
    let mask_key = masked_any.then(|| {
        let secret = req
            .mask_key
            .map(str::to_owned)
            .or_else(|| std::env::var("DATABEE_MASK_KEY").ok())
            .filter(|k| !k.is_empty());
        match secret {
            Some(k) => MaskKey::new(k.as_bytes()),
            None => {
                report.diagnostics.push(Diagnostic::new(
                    RANDOM_KEY,
                    Severity::Info,
                    "DATABEE_MASK_KEY is not set: this run masks with a random key that is not kept, so the masked output cannot be reproduced",
                ));
                let mut ids = databee_model::SystemIdGen;
                let random = format!(
                    "{}{}",
                    databee_model::IdGen::next_id(&mut ids),
                    databee_model::IdGen::next_id(&mut ids)
                );
                MaskKey::new(random.as_bytes())
            }
        }
    });
    let mut states: Vec<SequenceState> = Vec::new();
    if let (Some(reader), Some(resolved)) = (reader.as_mut(), resolved.as_ref()) {
        let tables: Vec<(String, String)> = jobs
            .iter()
            .map(|j| (j.namespace.to_owned(), j.entity.name.clone()))
            .collect();
        states = reader
            .read_sequences(&tables)
            .await
            .map_err(|e| adapter_err(resolved, e))?;
        report.sequences = states
            .iter()
            .map(|q| SequenceInfo {
                sequence: format!("{}.{}", q.schema, q.name),
                table: format!("{}.{}", q.table_schema, q.table),
                last_value: q.last_value,
                is_called: q.is_called,
            })
            .collect();
    }

    // The rows of a subset are chosen before anything is written.
    let mut subset_info: Option<SubsetInfo> =
        extras.subset.as_ref().map(|s| s.info(&jobs, &extras.jobs));
    let mut selection: Option<Selection> = None;
    if let (Some(plan), Some(r), Some(resolved)) =
        (extras.subset.as_ref(), reader.as_mut(), resolved.as_ref())
    {
        match select_subset(r, resolved, plan, &jobs, &extras.jobs, &file).await {
            Ok(sel) => {
                if let Some(info) = subset_info.as_mut() {
                    for (node, &j) in plan.node_job.iter().enumerate() {
                        let (selected, pulled) = sel.closure.stats(node);
                        if let Some(h) = info.entities.get_mut(&jobs[j].qualified) {
                            h.selected = Some(selected);
                            h.pulled = Some(pulled);
                        }
                    }
                }
                if sel.keys.iter().flatten().all(Vec::is_empty) {
                    report.diagnostics.push(
                        Diagnostic::new(
                            databee_export::SUBSET_PARTIAL,
                            Severity::Warning,
                            "the subset roots select no rows: every restricted table is exported empty",
                        )
                        .with_file(&file)
                        .with_json_path("$.data"),
                    );
                }
                selection = Some(sel);
            }
            Err(failure) => {
                if let Some(r) = reader.take() {
                    let _ = r.finish().await;
                }
                match failure {
                    SelectError::Finding(d) => {
                        report.diagnostics.push(*d);
                        return Ok(report);
                    }
                    SelectError::Core(e) => return Err(e),
                }
            }
        }
    }
    report.subset = subset_info;
    report.masked = extras.masked.clone();

    // A manifest from an earlier run must not outlive a run that fails halfway.
    let manifest_path = target.file(MANIFEST_FILE)?;
    if manifest_path.exists() {
        std::fs::remove_file(&manifest_path).map_err(|e| io_failure(&manifest_path, e))?;
    }
    for a in &artifacts {
        let mut f = write_file(&target, &a.path, &a.content)?;
        f.format = a.format.to_owned();
        report.files.push(f);
    }
    if let (Some(reader), Some(resolved)) = (reader.as_mut(), resolved.as_ref()) {
        for (j, job) in jobs.iter().enumerate() {
            let ctx = RunCtx {
                target: &target,
                resolved,
                states: &states,
                key: mask_key.as_ref(),
                selection: selection.as_ref(),
                unrelated_is_empty: extras.subset.as_ref().is_some_and(|s| {
                    !s.constrained[j] && s.mode == databee_model::SubsetMode::RelatedOnly
                }),
            };
            let keys = selection.as_ref().and_then(|s| s.keys[j].as_deref());
            report.files.extend(
                export_table(reader, resolved.dialect, job, &extras.jobs[j], keys, &ctx).await?,
            );
        }
    }
    if let (Some(reader), Some(resolved)) = (reader, resolved.as_ref()) {
        reader
            .finish()
            .await
            .map_err(|e| adapter_err(resolved, e))?;
    }

    write_manifest(&mut report, req.profile, manifest_path)?;
    Ok(report)
}

/// Sorts the files and writes `manifest.json` (last, so that its presence means a complete run).
pub(crate) fn write_manifest(
    report: &mut ExportReport,
    profile: &str,
    manifest_path: PathBuf,
) -> Result<(), CoreError> {
    report.files.sort_by(|a, b| a.path.cmp(&b.path));
    let manifest = Manifest {
        format_version: 1,
        profile,
        model_revision: &report.revision,
        load_order: &report.load_order,
        sequences: &report.sequences,
        subset: report.subset.as_ref(),
        masked: &report.masked,
        generated: report.generated.as_ref(),
        files: &report.files,
    };
    let mut text = serde_json::to_string_pretty(&manifest).expect("manifest serializes");
    text.push('\n');
    let mut file = OutFile::create(manifest_path)?;
    file.write(text.as_bytes())
        .map_err(|e| usage(format!("cannot write {MANIFEST_FILE}: {e}")))?;
    file.finish()?;
    report.manifest = Some(MANIFEST_FILE.to_owned());
    report.written = true;
    Ok(())
}

/// Rules reported by exports, for catalogs that list them.
pub fn export_rules() -> &'static [(&'static str, &'static str)] {
    databee_export::RULES
}
