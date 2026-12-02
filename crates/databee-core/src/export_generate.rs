//! Generated test data (package 13 B): rows made from the model alone, written like an export.
//!
//! A profile whose `[[data]]` entries have `generate` needs no connection. The values come
//! from `databee_export::generate` (pure); this module plans the tables, writes the files and
//! reports what was made.

use std::collections::BTreeMap;
use std::path::Path;

use databee_export::generate::{DEFAULT_NULL_SHARE, Generator, RowPlan, TablePlan};
use databee_export::{
    CONFLICT, CYCLE, Column, NO_PRIMARY_KEY, SequenceValue, TableWriter, parse_per_parent,
};
use databee_model::{
    DataExport, DataFormat, Diagnostic, Dialect, ExportProfile, Generate, Project,
};
use serde::Serialize;

use crate::CoreError;
use crate::export::{
    Artifact, ExportReport, ExportRequest, MANIFEST_FILE, OutFile, SequenceInfo, TableJob, Target,
    column_kind, file_stem_of, has_identity, identity_always, io_failure, run_profile, sql_dialect,
    usage, write_file, write_manifest,
};

/// What a generated run made, per entity (in the report and the manifest).
#[derive(Clone, Debug, Serialize)]
pub struct GeneratedInfo {
    pub entities: BTreeMap<String, GeneratedEntity>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GeneratedEntity {
    /// The number of rows (planned in a check for a fixed count, made in a run).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// Rows per parent row, if the count follows the parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_parent: Option<String>,
    pub seed: u64,
    /// Percent of NULL in nullable columns.
    pub null_share: f64,
    /// The rules of `[data.columns]`: column to strategy, never the values.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub columns: BTreeMap<String, String>,
}

pub(crate) struct GeneratePlan<'a> {
    pub(crate) generator: Generator<'a>,
    pub(crate) info: GeneratedInfo,
}

/// The reading side has two findings a generated run does not care about: cycles are judged
/// by the generator (they are errors there), and rows are not read, so no sort order matters.
pub(crate) fn drop_read_noise(diagnostics: &mut Vec<Diagnostic>) {
    diagnostics.retain(|d| d.rule_id != CYCLE && d.rule_id != NO_PRIMARY_KEY);
}

fn merge<T: PartialEq + Clone>(
    slot: &mut Option<(T, String)>,
    value: Option<&T>,
    what: &str,
    path: String,
    entity: &str,
    file: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(value) = value else { return };
    match slot {
        Some((prev, at)) if prev != value => diagnostics.push(
            Diagnostic::error(
                CONFLICT,
                format!("`{entity}` has a different {what} in {at} and {path}"),
            )
            .with_file(file)
            .with_json_path(path),
        ),
        Some(_) => {}
        None => *slot = Some((value.clone(), path)),
    }
}

/// Plans the generated tables of a profile (jobs are in load order) and reports what cannot
/// be made as asked.
pub(crate) fn plan_generate<'a>(
    project: &'a Project,
    profile: &ExportProfile,
    file: &str,
    jobs: &[TableJob<'a>],
    diagnostics: &mut Vec<Diagnostic>,
) -> GeneratePlan<'a> {
    let mut plans = Vec::new();
    let mut entities = BTreeMap::new();
    // A rule needs a column in at least one entity of its entry (an entry can name several).
    for (i, d) in profile.data.iter().enumerate() {
        for column in d.columns.keys() {
            let known = jobs.iter().any(|j| {
                j.entries.contains(&i) && j.entity.fields.iter().any(|f| &f.name == column)
            });
            if !known && jobs.iter().any(|j| j.entries.contains(&i)) {
                diagnostics.push(
                    Diagnostic::error(
                        databee_export::GEN_OVERRIDE,
                        format!("no entity of this entry has a column `{column}`"),
                    )
                    .with_file(file)
                    .with_json_path(format!("$.data[{i}].columns.{column}")),
                );
            }
        }
    }
    for job in jobs {
        let mut rows = None;
        let mut per_parent = None;
        let mut seed = None;
        let mut null_share = None;
        let mut columns: BTreeMap<String, (databee_model::ColumnGen, String)> = BTreeMap::new();
        for &i in &job.entries {
            let d: &DataExport = &profile.data[i];
            let g: &Generate = d.generate.as_ref().expect("a generated profile");
            let at = |key: &str| format!("$.data[{i}].generate.{key}");
            let q = &job.qualified;
            merge(
                &mut rows,
                g.rows.as_ref(),
                "`rows`",
                at("rows"),
                q,
                file,
                diagnostics,
            );
            merge(
                &mut per_parent,
                g.per_parent.as_ref(),
                "`per_parent`",
                at("per_parent"),
                q,
                file,
                diagnostics,
            );
            merge(
                &mut seed,
                g.seed.as_ref(),
                "`seed`",
                at("seed"),
                q,
                file,
                diagnostics,
            );
            merge(
                &mut null_share,
                g.null_share.as_ref(),
                "`null_share`",
                at("null_share"),
                q,
                file,
                diagnostics,
            );
            for (column, rule) in &d.columns {
                let path = format!("$.data[{i}].columns.{column}");
                match columns.get(column) {
                    Some((prev, at)) if prev != rule => diagnostics.push(
                        Diagnostic::error(
                            CONFLICT,
                            format!("`{q}` has a different rule for `{column}` in {at} and {path}"),
                        )
                        .with_file(file)
                        .with_json_path(path),
                    ),
                    Some(_) => {}
                    None => {
                        columns.insert(column.clone(), (rule.clone(), path));
                    }
                }
            }
        }
        let plan = match (&rows, &per_parent) {
            (Some((n, _)), _) => RowPlan::Fixed(*n),
            (None, Some((text, _))) => {
                let (min, max) = parse_per_parent(text).unwrap_or((0, 0));
                RowPlan::PerParent { min, max }
            }
            (None, None) => RowPlan::Fixed(0),
        };
        let seed = seed.map_or(0, |(s, _)| s);
        let null_share = null_share.map_or(DEFAULT_NULL_SHARE, |(s, _)| s);
        entities.insert(
            job.qualified.clone(),
            GeneratedEntity {
                rows: rows.as_ref().map(|(n, _)| *n),
                per_parent: per_parent.as_ref().map(|(p, _)| p.clone()),
                seed,
                null_share,
                columns: columns
                    .iter()
                    .map(|(c, (r, _))| (c.clone(), r.strategy()))
                    .collect(),
            },
        );
        plans.push(TablePlan {
            entity: job.entity,
            namespace: job.namespace,
            qualified: job.qualified.clone(),
            rows: plan,
            seed,
            null_share,
            columns: columns.into_iter().map(|(c, (r, _))| (c, r)).collect(),
            path: format!("$.data[{}]", job.entries[0]),
        });
    }
    let (generator, found) = Generator::new(project, file, plans);
    diagnostics.extend(found);
    GeneratePlan {
        generator,
        info: GeneratedInfo { entities },
    }
}

/// Removes what a failed run already wrote.
fn abort(report: &mut ExportReport, target: &Target) {
    for f in &report.files {
        if let Ok(path) = target.file(&f.path) {
            let _ = std::fs::remove_file(path);
        }
    }
    report.files.clear();
}

/// Writes the schema artifacts and the generated rows of every table in load order, then the
/// manifest. Nothing stays behind if the generator fails halfway.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_generated(
    req: &ExportRequest<'_>,
    project: &Project,
    _profile: &ExportProfile,
    jobs: &[TableJob<'_>],
    plan: GeneratePlan<'_>,
    artifacts: &[Artifact],
    target: &Target,
    mut report: ExportReport,
) -> Result<ExportReport, CoreError> {
    let GeneratePlan {
        mut generator,
        mut info,
    } = plan;
    let dialect = project.dialect;
    let manifest_path = target.file(MANIFEST_FILE)?;
    if manifest_path.exists() {
        std::fs::remove_file(&manifest_path).map_err(|e| io_failure(&manifest_path, e))?;
    }
    for a in artifacts {
        let mut f = write_file(target, &a.path, &a.content)?;
        f.format = a.format.to_owned();
        report.files.push(f);
    }
    for (j, job) in jobs.iter().enumerate() {
        let e = job.entity;
        let fields = generator.written_fields(j);
        struct Out {
            format: DataFormat,
            writer: TableWriter,
            file: OutFile,
            path: String,
            buf: Vec<u8>,
        }
        let mut outputs = Vec::new();
        for &format in &job.formats {
            let columns: Vec<Column> = fields
                .iter()
                .map(|&i| Column {
                    name: e.fields[i].name.clone(),
                    kind: column_kind(&e.fields[i], dialect),
                })
                .collect();
            let overriding = format == DataFormat::SqlInsert
                && match dialect {
                    Dialect::Postgres => fields.iter().any(|&i| identity_always(&e.fields[i])),
                    Dialect::Mssql => fields.iter().any(|&i| has_identity(&e.fields[i])),
                    _ => false,
                };
            let mut writer = TableWriter::new(format, job.namespace, &e.name, columns, overriding)
                .with_dialect(sql_dialect(dialect));
            let path = format!("data/{}.{}", file_stem_of(job), format.extension());
            let mut file = OutFile::create(target.file(&path)?)?;
            let mut buf = Vec::new();
            writer.begin(&mut buf);
            file.write(&buf)
                .map_err(|err| usage(format!("cannot write {path}: {err}")))?;
            buf.clear();
            outputs.push(Out {
                format,
                writer,
                file,
                path,
                buf,
            });
        }
        let made = generator.generate_table(j, &mut |row| {
            let refs: Vec<Option<&str>> = row.iter().map(|v| v.as_deref()).collect();
            for o in &mut outputs {
                o.writer.row(&refs, &mut o.buf);
                o.file
                    .write(&o.buf)
                    .map_err(|err| format!("cannot write {}: {err}", o.path))?;
                o.buf.clear();
            }
            Ok(())
        });
        let rows = match made {
            Ok(n) => n,
            Err(d) => {
                report.diagnostics.push(*d);
                drop(outputs);
                abort(&mut report, target);
                return Ok(report);
            }
        };
        let sequences = generator.sequences(j);
        for (column, last) in &sequences {
            report.sequences.push(SequenceInfo {
                sequence: format!("{}.{}.{column}", job.namespace, e.name),
                table: job.qualified.clone(),
                last_value: *last,
                is_called: true,
            });
        }
        for mut o in outputs {
            if matches!(o.format, DataFormat::SqlInsert | DataFormat::SqlCopy) {
                o.writer.set_sequences(
                    sequences
                        .iter()
                        .map(|(column, last)| SequenceValue {
                            schema: job.namespace.to_owned(),
                            name: format!("{}.{column}", e.name),
                            last_value: *last,
                            is_called: true,
                            owned_by_column: Some(column.clone()),
                        })
                        .collect(),
                );
            }
            o.writer.finish(&mut o.buf);
            o.file
                .write(&o.buf)
                .map_err(|err| usage(format!("cannot write {}: {err}", o.path)))?;
            let (bytes, sha256) = o.file.finish()?;
            report.files.push(crate::export::ExportedFile {
                path: o.path,
                kind: "data",
                format: o.format.name().to_owned(),
                entity: Some(job.qualified.clone()),
                rows: Some(rows),
                bytes,
                sha256,
            });
        }
        if let Some(entity) = info.entities.get_mut(&job.qualified) {
            entity.rows = Some(rows);
        }
    }
    report.generated = Some(info);
    write_manifest(&mut report, req.profile, manifest_path)?;
    Ok(report)
}

/// Generated data without a profile file: `rows` rows for every entity, in `formats`.
pub struct GenerateRequest<'a> {
    pub project_dir: &'a Path,
    /// Directory holding `connections.toml` (not used; kept to run like an export).
    pub config_dir: &'a Path,
    pub rows: u64,
    pub seed: u64,
    /// Default: `sql-insert`.
    pub formats: &'a [DataFormat],
    /// Output directory (default `out/generated` in the project).
    pub output: Option<&'a Path>,
    /// Write only below `<project>/out/` (the MCP side).
    pub confined: bool,
}

/// The profile `generate data` runs: every entity, `rows` rows each.
pub async fn generate_data(req: GenerateRequest<'_>) -> Result<ExportReport, CoreError> {
    let formats: Vec<DataFormat> = if req.formats.is_empty() {
        vec![DataFormat::SqlInsert]
    } else {
        req.formats.to_vec()
    };
    let profile = ExportProfile {
        output: Some("out/generated".to_owned()),
        data: formats
            .iter()
            .map(|&format| DataExport {
                entities: vec!["*".to_owned()],
                format,
                mask: BTreeMap::new(),
                r#where: None,
                sample: None,
                include_children: None,
                generate: Some(Generate {
                    rows: Some(req.rows),
                    seed: Some(req.seed),
                    ..Generate::default()
                }),
                columns: BTreeMap::new(),
            })
            .collect(),
        ..ExportProfile::default()
    };
    let export = ExportRequest {
        project_dir: req.project_dir,
        config_dir: req.config_dir,
        profile: "generate",
        connection: None,
        url: None,
        output: req.output,
        confined: req.confined,
        strict: false,
        mask_key: None,
    };
    run_profile(export, "(generate data)".to_owned(), Ok(profile)).await
}
