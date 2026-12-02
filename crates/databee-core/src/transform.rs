//! `transform` and `analyze`: derive a model for another dialect, report the conversions
//! and score the model against the capability matrices.

use std::fs;
use std::path::{Path, PathBuf};

use databee_model::{Dialect, MANIFEST_PATH, MAPPINGS_DIR, Mapping};
use databee_transform::docdata::DocumentPlan;
use databee_transform::fit::FitReport;
use databee_transform::{
    Class, ColumnRules, Conversion, Counts, DataPlan, IdMapEntry, SequenceSync, Status,
    Transformed, mapping_file_name,
};
use serde::Serialize;

use crate::CoreError;
use crate::ops::open_existing;
use crate::project::{self, write_atomic};

/// Marker of a project directory made by `transform`: the conversion report.
pub const REPORT_FILE: &str = "transform/report.json";
/// The value rules, sequences and ID mapping for the data transfer.
pub const DATA_FILE: &str = "transform/data-rules.json";

#[derive(Clone, Debug, Serialize)]
pub struct CompatibilityReport {
    pub source_dialect: Dialect,
    pub target_dialect: Dialect,
    /// `complete`, or `incomplete` while `Manual` conversions are open.
    pub status: Status,
    pub counts: Counts,
    /// The mapping file that was used, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapping: Option<PathBuf>,
    pub conversions: Vec<Conversion>,
    pub diagnostics: Vec<databee_model::Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TransformReport {
    pub source_dialect: Dialect,
    pub target_dialect: Dialect,
    pub status: Status,
    pub counts: Counts,
    /// The target project directory.
    pub into: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapping: Option<PathBuf>,
    /// Files written, relative to `into`.
    pub written: Vec<String>,
    pub conversions: Vec<Conversion>,
    pub diagnostics: Vec<databee_model::Diagnostic>,
}

/// The contents of `transform/report.json`.
#[derive(Serialize)]
struct StoredReport<'a> {
    source_project: &'a str,
    source_revision: &'a str,
    source_dialect: Dialect,
    target_dialect: Dialect,
    status: Status,
    counts: &'a Counts,
    conversions: &'a [Conversion],
}

/// The contents of `transform/data-rules.json`.
#[derive(Serialize)]
struct StoredData<'a> {
    columns: &'a [ColumnRules],
    sequences: &'a [SequenceSync],
    /// How documents become rows and rows become documents (MongoDB transformations).
    #[serde(skip_serializing_if = "DocumentPlan::is_empty")]
    documents: &'a DocumentPlan,
    id_map: &'a [IdMapEntry],
}

fn parse_to(to: &str) -> Result<Dialect, CoreError> {
    Dialect::parse(to).ok_or_else(|| {
        CoreError::Usage(format!(
            "unknown dialect `{to}`; use postgres, mysql, sqlite, mongodb or mssql"
        ))
    })
}

/// The mapping of a transformation: `file`, else `mappings/<source>-to-<target>.toml` of the
/// project if it exists, else the empty mapping.
fn load_mapping(
    project_dir: &Path,
    source: Dialect,
    target: Dialect,
    file: Option<&Path>,
) -> Result<(Mapping, Option<PathBuf>), CoreError> {
    let path = match file {
        Some(f) => f.to_owned(),
        None => {
            let default = project_dir
                .join(MAPPINGS_DIR)
                .join(mapping_file_name(source, target));
            if !default.exists() {
                return Ok((Mapping::default(), None));
            }
            default
        }
    };
    let text = fs::read_to_string(&path).map_err(|e| {
        CoreError::Usage(format!("cannot read the mapping {}: {e}", path.display()))
    })?;
    let mapping = Mapping::from_toml(&text)
        .map_err(|e| CoreError::Usage(format!("mapping {}: {e}", path.display())))?;
    Ok((mapping, Some(path)))
}

fn run(
    project_dir: &Path,
    to: &str,
    mapping_file: Option<&Path>,
) -> Result<
    (
        databee_model::Project,
        Transformed,
        Mapping,
        Option<PathBuf>,
    ),
    CoreError,
> {
    let target = parse_to(to)?;
    let loaded = open_existing(project_dir)?;
    if loaded
        .diagnostics
        .iter()
        .any(databee_model::Diagnostic::is_error)
    {
        return Err(CoreError::Usage(
            "the source project has errors; run `databee validate` first".into(),
        ));
    }
    if target == Dialect::Mssql {
        return Err(mssql_target_usage());
    }
    if loaded.project.dialect == target {
        return Err(CoreError::Usage(format!(
            "the project already is a {target} project; choose another dialect with --to"
        )));
    }
    if loaded.project.dialect == Dialect::Mssql && target != Dialect::Postgres {
        return Err(mssql_source_usage());
    }
    let documents = loaded.project.dialect == Dialect::Mongodb || target == Dialect::Mongodb;
    if documents
        && !matches!(
            (loaded.project.dialect, target),
            (Dialect::Mongodb, Dialect::Postgres) | (Dialect::Postgres, Dialect::Mongodb)
        )
    {
        return Err(document_model_usage());
    }
    let (mapping, used) = load_mapping(project_dir, loaded.project.dialect, target, mapping_file)?;
    let result = databee_transform::transform(&loaded.project, target, &mapping);
    Ok((loaded.project, result, mapping, used))
}

/// The conversion report without writing anything.
pub fn analyze_compatibility(
    project_dir: &Path,
    to: &str,
    mapping_file: Option<&Path>,
) -> Result<CompatibilityReport, CoreError> {
    let (_, result, _, used) = run(project_dir, to, mapping_file)?;
    let r = result.report;
    Ok(CompatibilityReport {
        source_dialect: r.source_dialect,
        target_dialect: r.target_dialect,
        status: r.status,
        diagnostics: r.diagnostics(),
        counts: r.counts,
        mapping: used,
        conversions: r.conversions,
    })
}

fn mssql_target_usage() -> CoreError {
    CoreError::Usage(
        "SQL Server is not a target of a transformation; use --to postgres to transform a SQL Server model (generate ddl --dialect mssql writes T-SQL for a model of any dialect)".to_owned(),
    )
}

fn mssql_source_usage() -> CoreError {
    CoreError::Usage(
        "a SQL Server model is transformed into PostgreSQL only; use --to postgres".to_owned(),
    )
}

fn document_model_usage() -> CoreError {
    CoreError::Usage(
        "a MongoDB model is transformed from and to PostgreSQL only; transform a MySQL or SQLite model into PostgreSQL first".to_owned(),
    )
}

/// Scores the model for PostgreSQL, MySQL/MariaDB, SQLite, MongoDB and SQL Server.
pub fn analyze_fit(project_dir: &Path) -> Result<FitReport, CoreError> {
    let loaded = open_existing(project_dir)?;
    Ok(databee_transform::fit::fit(&loaded.project))
}

/// `into` may be written if it is missing, empty or an earlier result of `transform`, and it
/// is not the source project.
fn check_target_dir(project_dir: &Path, into: &Path) -> Result<(), CoreError> {
    if let (Ok(a), Ok(b)) = (into.canonicalize(), project_dir.canonicalize())
        && (a == b || b.starts_with(&a))
    {
        return Err(CoreError::Usage(format!(
            "{} is the source project or contains it; choose another directory with --into",
            into.display()
        )));
    }
    match fs::read_dir(into) {
        Ok(mut entries) => {
            if entries.next().is_some() && !into.join(REPORT_FILE).is_file() {
                return Err(CoreError::Usage(format!(
                    "{} is not empty and was not created by `databee transform`; refusing to write there",
                    into.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::Usage(format!(
            "cannot read {}: {e}",
            into.display()
        ))),
    }
}

/// Derives the target project and writes it to `into`: the model, the effective mapping under
/// `mappings/`, `transform/report.json` and `transform/data-rules.json`. With open `Manual`
/// conversions the model is written with placeholders and the status is `incomplete`.
pub fn transform_project(
    project_dir: &Path,
    to: &str,
    into: &Path,
    mapping_file: Option<&Path>,
) -> Result<TransformReport, CoreError> {
    check_target_dir(project_dir, into)?;
    let (source, result, mapping, used) = run(project_dir, to, mapping_file)?;
    let Transformed {
        project,
        report,
        data,
    } = result;
    project::save(into, &project)?;
    crate::changeset::ignore_databee_dir(into)?;
    crate::changeset::ignore_dir(into, "out")?;
    let revision = crate::revision(project_dir)?.revision;
    let mut written = vec![MANIFEST_PATH.to_owned()];

    let mapping_path = format!(
        "{MAPPINGS_DIR}/{}",
        mapping_file_name(source.dialect, report.target_dialect)
    );
    write_atomic(&into.join(&mapping_path), &mapping.to_toml())?;
    written.push(mapping_path);
    write_json(
        into,
        REPORT_FILE,
        &StoredReport {
            source_project: &source.name,
            source_revision: &revision,
            source_dialect: report.source_dialect,
            target_dialect: report.target_dialect,
            status: report.status,
            counts: &report.counts,
            conversions: &report.conversions,
        },
        &mut written,
    )?;
    write_json(into, DATA_FILE, &stored_data(&data), &mut written)?;

    Ok(TransformReport {
        source_dialect: report.source_dialect,
        target_dialect: report.target_dialect,
        status: report.status,
        diagnostics: report.diagnostics(),
        counts: report.counts.clone(),
        into: into.to_owned(),
        mapping: used,
        written,
        conversions: report.conversions,
    })
}

fn stored_data(data: &DataPlan) -> StoredData<'_> {
    StoredData {
        columns: &data.columns,
        sequences: &data.sequences,
        documents: &data.documents,
        id_map: &data.id_map,
    }
}

fn write_json<T: Serialize>(
    root: &Path,
    rel: &str,
    value: &T,
    written: &mut Vec<String>,
) -> Result<(), CoreError> {
    let mut text = serde_json::to_string_pretty(value).expect("reports serialize");
    text.push('\n');
    write_atomic(&root.join(rel), &text)?;
    written.push(rel.to_owned());
    Ok(())
}

/// The directory `<project>/out/transform/<name>`, created if needed, for tools that may
/// write nowhere else.
pub fn transform_dir_confined(project_dir: &Path, name: &str) -> Result<PathBuf, CoreError> {
    if name.is_empty()
        || name.starts_with('.')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(CoreError::Usage(format!(
            "`{name}` is not a valid name: use letters, digits, `.`, `_` and `-`"
        )));
    }
    let marker = crate::render::confined_target(
        project_dir,
        crate::export::OUT_DIR,
        &Path::new("transform").join(name).join(MANIFEST_PATH),
    )?;
    Ok(marker.parent().expect("has a parent").to_owned())
}

/// `transform_project` into `<project>/out/transform/<name>`; the mapping is a file in
/// `<project>/mappings/`.
pub fn transform_confined(
    project_dir: &Path,
    to: &str,
    name: &str,
    mapping_name: Option<&str>,
) -> Result<TransformReport, CoreError> {
    let into = transform_dir_confined(project_dir, name)?;
    let mapping = match mapping_name {
        None => None,
        Some(m) => {
            if m.contains(['/', '\\']) || m.starts_with('.') || m.is_empty() {
                return Err(CoreError::Usage(format!(
                    "`{m}` is not a file name; mappings are read from {MAPPINGS_DIR}/ of the project"
                )));
            }
            let path = project_dir.join(MAPPINGS_DIR).join(m);
            if !path.is_file() {
                return Err(CoreError::Usage(format!(
                    "there is no mapping {MAPPINGS_DIR}/{m} in the project"
                )));
            }
            Some(path)
        }
    };
    transform_project(project_dir, to, &into, mapping.as_deref())
}

impl TransformReport {
    pub fn unresolved(&self) -> impl Iterator<Item = &Conversion> {
        self.conversions.iter().filter(|c| c.class == Class::Manual)
    }
}
