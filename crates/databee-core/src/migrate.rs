//! `migrate`: a migration with data from a MySQL/MariaDB, SQLite or SQL Server database into PostgreSQL.
//!
//! The plan (`migrations/<name>.json`) is made from the transformed target project, which
//! carries `transform/report.json` and `transform/data-rules.json`. A human approves its
//! hash like an ALTER plan. `execute` creates the schema without foreign keys and secondary
//! indexes, copies the tables in batches, then adds the foreign keys, indexes and sequence
//! values; `resume` continues after an interruption; `verify` compares both databases.
//!
//! Resuming rests on the progress table in the target database: a batch is written with
//! `COPY` and its checkpoint row in one transaction, so the row says exactly what the table
//! holds, whatever happened to the process or to the checkpoint file in the project.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use databee_adapter::{
    AdapterError, Bound, DataReader, Dialect, IntrospectOptions, Introspection, Page, RowOrder,
    SchemaIntrospector, TableRead, TableWrite,
};
use databee_migrate::{
    BuildInput, CHECKPOINT_FILE, Checkpoint, CheckpointStatus, DataStep, MIGRATIONS_DIR,
    MigrationPlan, PostKind, StepKind, StoredRules, TableCheckpoint, TableDigest, TableMode,
    normalize,
};
use databee_model::{Diagnostic, Mapping, Project, Severity};
use databee_mssql::MssqlIntrospector;
use databee_mysql::MysqlIntrospector;
use databee_postgres::{PgDataReader, PgMigrationWriter, ProgressRow};
use databee_sqlite::SqliteIntrospector;
use databee_transform::apply_all;
use serde::Serialize;
use serde_json::Value;

use crate::CoreError;
use crate::connections::{self, Resolved};
use crate::export::AnyReader;
use crate::ops::{adapter_err, open_existing};
use crate::plans::{Approval, approval_path, is_approved};
use crate::project::{self, ProjectError};
use crate::snapshot::{check_name, utc_iso, utc_stamp};
use crate::transform::{DATA_FILE, REPORT_FILE};

/// Directory of the plan files in the target project.
pub const PLAN_DIR: &str = "migrations";
const DEFAULT_BATCH: u64 = 10_000;

fn usage(message: impl Into<String>) -> CoreError {
    CoreError::Usage(message.into())
}

fn plan_path(project_dir: &Path, name: &str) -> PathBuf {
    project_dir.join(PLAN_DIR).join(format!("{name}.json"))
}

fn checkpoint_path(project_dir: &Path, name: &str) -> PathBuf {
    project_dir
        .join(MIGRATIONS_DIR)
        .join(name)
        .join(CHECKPOINT_FILE)
}

fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc_iso(secs)
}

/// A connection profile name, or a URL (anything with a scheme).
fn endpoint(config_dir: &Path, spec: &str) -> Result<Resolved, CoreError> {
    if spec.contains(':') {
        connections::resolve(config_dir, None, Some(spec))
    } else {
        connections::resolve(config_dir, Some(spec), None)
    }
}

/// What `transform/report.json` and `transform/data-rules.json` say.
struct TransformInfo {
    source_project: String,
    source_revision: String,
    source_dialect: Dialect,
    /// Open `manual` conversions.
    open: Vec<String>,
    rules: StoredRules,
}

fn read_json(path: &Path) -> Result<Value, CoreError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| usage(format!("cannot read {}: {e}", path.display())))?;
    serde_json::from_str(&text)
        .map_err(|e| usage(format!("{} is not readable: {e}", path.display())))
}

fn load_transform(project_dir: &Path) -> Result<TransformInfo, CoreError> {
    let report_path = project_dir.join(REPORT_FILE);
    if !report_path.is_file() {
        return Err(usage(format!(
            "{} is not the result of `databee transform`: {REPORT_FILE} is missing; a migration plans from a transformed project",
            project_dir.display()
        )));
    }
    let report = read_json(&report_path)?;
    let text = |key: &str| {
        report
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| usage(format!("{REPORT_FILE} has no `{key}`")))
    };
    let source_dialect = Dialect::parse(&text("source_dialect")?)
        .ok_or_else(|| usage(format!("{REPORT_FILE} names an unknown source dialect")))?;
    let open: Vec<String> = report
        .get("conversions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|c| c.get("class").and_then(Value::as_str) == Some("manual"))
        .map(|c| {
            format!(
                "{} {}: {}",
                c.get("code").and_then(Value::as_str).unwrap_or("?"),
                c.get("object").and_then(Value::as_str).unwrap_or("?"),
                c.get("message").and_then(Value::as_str).unwrap_or("")
            )
        })
        .collect();
    let status = text("status")?;
    if status != "complete" && open.is_empty() {
        return Err(usage(format!("{REPORT_FILE} has the status `{status}`")));
    }
    let rules_path = project_dir.join(DATA_FILE);
    let rules: StoredRules = serde_json::from_value(read_json(&rules_path)?)
        .map_err(|e| usage(format!("{} is not readable: {e}", rules_path.display())))?;
    Ok(TransformInfo {
        source_project: text("source_project")?,
        source_revision: text("source_revision")?,
        source_dialect,
        open: if status == "complete" {
            Vec::new()
        } else {
            open
        },
        rules,
    })
}

fn load_project(project_dir: &Path) -> Result<Project, CoreError> {
    let loaded = open_existing(project_dir)?;
    let errors: Vec<Diagnostic> = loaded
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(ProjectError::Invalid(errors).into());
    }
    if loaded.project.dialect != Dialect::Postgres {
        return Err(usage(format!(
            "a migration with data goes into PostgreSQL; the project dialect is {}",
            loaded.project.dialect
        )));
    }
    Ok(loaded.project)
}

async fn introspect_source(
    source: &Resolved,
    namespaces: &[String],
) -> Result<Introspection, CoreError> {
    let opts = IntrospectOptions {
        namespaces: (!namespaces.is_empty()).then(|| namespaces.to_vec()),
    };
    let fail = |e: AdapterError| adapter_err(source, e);
    match source.dialect {
        Dialect::Mysql => MysqlIntrospector::connect(&source.url, source.password.as_deref())
            .await
            .map_err(fail)?
            .introspect(&opts)
            .await
            .map_err(fail),
        Dialect::Sqlite => SqliteIntrospector::connect(&source.url)
            .await
            .map_err(fail)?
            .introspect(&opts)
            .await
            .map_err(fail),
        Dialect::Postgres => Err(usage(
            "a PostgreSQL database is not a source of a migration into PostgreSQL",
        )),
        Dialect::Mssql => MssqlIntrospector::connect(&source.url, source.password.as_deref())
            .await
            .map_err(fail)?
            .introspect(&opts)
            .await
            .map_err(fail),
        Dialect::Mongodb => Err(usage(
            "a MongoDB database is not a source of a migration with data; documents need an explicit transformation into tables first",
        )),
    }
}

/// Reads the source database again and derives the target model from it with the mapping of
/// the project. Anything that differs from the target project means that the source changed
/// since the transformation (or the project since the plan), and the plan would copy into a
/// schema that does not fit.
async fn check_source(
    project_dir: &Path,
    target: &Project,
    source_dialect: Dialect,
    source: &Resolved,
) -> Result<Vec<Diagnostic>, CoreError> {
    if source.dialect != source_dialect {
        return Err(usage(format!(
            "the plan reads a {source_dialect} database; the source connection is {}",
            source.dialect
        )));
    }
    let namespaces: Vec<String> = target.namespaces.iter().map(|n| n.name.clone()).collect();
    let introspection = introspect_source(source, &namespaces).await?;
    let mapping_file =
        project_dir
            .join(databee_model::MAPPINGS_DIR)
            .join(databee_transform::mapping_file_name(
                source_dialect,
                Dialect::Postgres,
            ));
    let mapping = match std::fs::read_to_string(&mapping_file) {
        Ok(text) => Mapping::from_toml(&text)
            .map_err(|e| usage(format!("mapping {}: {e}", mapping_file.display())))?,
        Err(_) => Mapping::default(),
    };
    let derived = databee_transform::transform(&introspection.project, Dialect::Postgres, &mapping);
    let differences = databee_diff::compare(target, &derived.project);
    let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "(missing)".to_owned());
    let mut out: Vec<Diagnostic> = differences
        .iter()
        .take(20)
        .map(|d| {
            Diagnostic::error(
                "DB-MIG-001",
                format!(
                    "{}: the project has `{}`, the source database gives `{}`",
                    d.path,
                    show(&d.left),
                    show(&d.right)
                ),
            )
        })
        .collect();
    if differences.len() > 20 {
        out.push(Diagnostic::error(
            "DB-MIG-001",
            format!("… and {} more differences", differences.len() - 20),
        ));
    }
    if !out.is_empty() {
        out.insert(
            0,
            Diagnostic::error(
                "DB-MIG-001",
                "the source database differs from the model the transformation started from; pull the source, transform again and plan again",
            ),
        );
    }
    Ok(out)
}

pub struct MigratePlanRequest<'a> {
    /// The transformed target project.
    pub project_dir: &'a Path,
    pub config_dir: &'a Path,
    /// Source: connection profile name or URL.
    pub from: &'a str,
    /// Target (PostgreSQL): connection profile name or URL.
    pub to: &'a str,
    /// Plan name (default `migrate-<UTC time>`).
    pub name: Option<&'a str>,
    /// Rows per batch (default 10 000).
    pub batch_size: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigratePlanReport {
    pub name: String,
    pub plan_file: PathBuf,
    pub plan_hash: String,
    pub source_dialect: Dialect,
    pub tables: usize,
    pub steps: usize,
    pub batch_size: u64,
    /// False if the diagnostics contain an error.
    pub applicable: bool,
    pub diagnostics: Vec<Diagnostic>,
}

/// Plans the migration and writes `migrations/<name>.json`. Refuses while the transformation
/// is incomplete and when the source database differs from the model it started from.
pub async fn migrate_plan(req: MigratePlanRequest<'_>) -> Result<MigratePlanReport, CoreError> {
    let name = match req.name {
        Some(n) => n.to_owned(),
        None => {
            let secs = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            format!("migrate-{}", utc_stamp(secs))
        }
    };
    check_name(&name)?;
    let batch_size = req.batch_size.unwrap_or(DEFAULT_BATCH);
    if batch_size == 0 {
        return Err(usage("the batch size must be at least 1"));
    }
    if checkpoint_path(req.project_dir, &name).exists() {
        return Err(usage(format!(
            "migration `{name}` has been started and cannot be replaced; choose another --name"
        )));
    }
    let target = load_project(req.project_dir)?;
    let info = load_transform(req.project_dir)?;
    if !info.open.is_empty() {
        return Err(usage(format!(
            "the transformation is incomplete ({} open decisions, e.g. {}); decide them in the mapping, transform again and plan again",
            info.open.len(),
            info.open[0]
        )));
    }
    let source = endpoint(req.config_dir, req.from)?;
    let to = endpoint(req.config_dir, req.to)?;
    if to.dialect != Dialect::Postgres {
        return Err(usage(format!(
            "the target connection is {}; a migration with data goes into PostgreSQL",
            to.dialect
        )));
    }
    let mut diagnostics = source.diagnostics.clone();
    diagnostics.extend(to.diagnostics.clone());
    let drift = check_source(req.project_dir, &target, info.source_dialect, &source).await?;
    let target_revision = crate::changeset::revision_of(&target)?;
    let mut plan = databee_migrate::build(BuildInput {
        name: &name,
        target: &target,
        rules: &info.rules,
        source_dialect: info.source_dialect,
        source_project: &info.source_project,
        source_revision: &info.source_revision,
        target_revision: &target_revision,
        batch_size,
    });
    if !drift.is_empty() {
        return Err(usage(
            drift
                .iter()
                .map(|d| d.message.clone())
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    plan.diagnostics.extend(diagnostics);

    // Tables in the way show before the first run, not only when it starts.
    let tables: Vec<(String, String)> = plan
        .data_steps()
        .map(|(_, d)| (d.schema.clone(), d.name.clone()))
        .collect();
    let writer = PgMigrationWriter::connect(&to.url, to.password.as_deref())
        .await
        .map_err(|e| adapter_err(&to, e))?;
    let existing = writer
        .existing_tables(&tables)
        .await
        .map_err(|e| adapter_err(&to, e))?;
    if !existing.is_empty() {
        plan.diagnostics.push(Diagnostic::new(
            "DB-MIG-003",
            Severity::Warning,
            format!(
                "the target already has {}; `migrate execute` needs a target without them",
                existing
                    .iter()
                    .map(|(s, t)| format!("{s}.{t}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    plan.seal();

    let path = plan_path(req.project_dir, &name);
    let mut json = serde_json::to_string_pretty(&plan).expect("plans serialize");
    json.push('\n');
    project::write_atomic(&path, &json)?;
    Ok(MigratePlanReport {
        name,
        plan_file: path,
        plan_hash: plan.plan_hash.clone(),
        source_dialect: plan.source_dialect,
        tables: plan.data_steps().count(),
        steps: plan.steps.len(),
        batch_size,
        applicable: plan.is_applicable(),
        diagnostics: plan.diagnostics,
    })
}

/// A plan read from disk.
pub struct LoadedMigration {
    pub plan: MigrationPlan,
    /// Computed from the content.
    pub hash: String,
}

pub fn load_migration(project_dir: &Path, name: &str) -> Result<LoadedMigration, CoreError> {
    check_name(name)?;
    let text = std::fs::read_to_string(plan_path(project_dir, name))
        .map_err(|_| usage(format!("no migration plan named `{name}`")))?;
    let plan: MigrationPlan = serde_json::from_str(&text)
        .map_err(|e| usage(format!("migration plan `{name}` is not readable: {e}")))?;
    if plan.format != databee_migrate::PLAN_FORMAT {
        return Err(usage(format!(
            "migration plan `{name}` has format {}, expected {}",
            plan.format,
            databee_migrate::PLAN_FORMAT
        )));
    }
    let hash = plan.compute_hash();
    Ok(LoadedMigration { plan, hash })
}

#[derive(Clone, Debug, Serialize)]
pub struct PreviewStep {
    pub id: String,
    pub kind: StepKind,
    pub title: String,
    /// The statements of a schema or post step.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sql: Vec<String>,
    /// Data steps: the table, how it is read and how many rows the source has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<TableMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PreviewReport {
    pub name: String,
    pub plan_hash: String,
    /// False if the file was changed after it was generated.
    pub intact: bool,
    pub approved: bool,
    pub source_dialect: Dialect,
    pub batch_size: u64,
    pub steps: Vec<PreviewStep>,
    /// Rows in the source (with a source connection).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_rows: Option<u64>,
    /// Decisions of the transformation that are still open; none in a plan that can be run.
    pub open_decisions: Vec<String>,
    pub risks: Vec<String>,
    pub applicable: bool,
    pub diagnostics: Vec<Diagnostic>,
}

/// Steps, risks and open decisions of a plan, without a database.
pub fn migrate_show(
    project_dir: &Path,
    config_dir: &Path,
    name: &str,
) -> Result<PreviewReport, CoreError> {
    let loaded = load_migration(project_dir, name)?;
    let plan = &loaded.plan;
    let open_decisions = load_transform(project_dir)
        .map(|i| i.open)
        .unwrap_or_default();
    let mut risks = vec![
        "The source must not change while the migration runs (and between a stop and `resume`, which reads a new snapshot); `migrate verify` shows differences afterwards.".to_owned(),
    ];
    for d in &plan.diagnostics {
        if d.severity == Severity::Warning {
            risks.push(format!("{} {}", d.rule_id, d.message));
        }
    }
    let offset = plan
        .data_steps()
        .filter(|(_, d)| d.mode == TableMode::Offset)
        .count();
    if offset > 0 {
        risks.push(format!(
            "{offset} table(s) are read by position, not by key; after an interruption they are emptied and copied again"
        ));
    }
    let steps = plan
        .steps
        .iter()
        .map(|s| PreviewStep {
            id: s.id.clone(),
            kind: s.kind,
            title: s.title.clone(),
            sql: s.sql.clone(),
            table: s.data.as_ref().map(|d| d.table.clone()),
            mode: s.data.as_ref().map(|d| d.mode),
            columns: s.data.as_ref().map(|d| d.columns.len()),
            rows: None,
        })
        .collect();
    Ok(PreviewReport {
        name: plan.name.clone(),
        approved: is_approved(config_dir, &loaded.hash),
        intact: plan.intact(),
        plan_hash: loaded.hash,
        source_dialect: plan.source_dialect,
        batch_size: plan.batch_size,
        steps,
        total_rows: None,
        open_decisions,
        risks,
        applicable: plan.is_applicable(),
        diagnostics: plan.diagnostics.clone(),
    })
}

/// `migrate_show` with the row counts of the source (`from`: connection profile or URL).
pub async fn migrate_preview(
    project_dir: &Path,
    config_dir: &Path,
    name: &str,
    from: Option<&str>,
) -> Result<PreviewReport, CoreError> {
    let mut report = migrate_show(project_dir, config_dir, name)?;
    let Some(from) = from else { return Ok(report) };
    let loaded = load_migration(project_dir, name)?;
    let source = endpoint(config_dir, from)?;
    if source.dialect != loaded.plan.source_dialect {
        return Err(usage(format!(
            "the plan reads a {} database; the source connection is {}",
            loaded.plan.source_dialect, source.dialect
        )));
    }
    let mut reader = AnyReader::connect(&source)
        .await
        .map_err(|e| adapter_err(&source, e))?;
    let mut total = 0;
    for step in &mut report.steps {
        let Some(table) = loaded
            .plan
            .data_steps()
            .find(|(s, _)| s.id == step.id)
            .map(|(_, d)| d)
        else {
            continue;
        };
        let n = reader
            .count_rows(&table.schema, &table.name)
            .await
            .map_err(|e| adapter_err(&source, e))?;
        step.rows = Some(n);
        total += n;
    }
    reader.finish().await.map_err(|e| adapter_err(&source, e))?;
    report.total_rows = Some(total);
    Ok(report)
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateApprovalReport {
    pub name: String,
    pub plan_hash: String,
    pub approval_file: PathBuf,
}

/// Records an approval for the plan as it is now, if `confirm` agrees. The CLI asks a human
/// on the terminal; tests pass a closure. There is no MCP tool for this.
pub fn migrate_approve(
    project_dir: &Path,
    config_dir: &Path,
    name: &str,
    confirm: &mut dyn FnMut(&PreviewReport) -> bool,
) -> Result<MigrateApprovalReport, CoreError> {
    let loaded = load_migration(project_dir, name)?;
    if !loaded.plan.intact() {
        return Err(usage(format!(
            "migration plan `{name}` was changed after it was generated; plan again"
        )));
    }
    if !loaded.plan.is_applicable() {
        return Err(usage(format!(
            "migration plan `{name}` has errors and cannot be run; fix them and plan again"
        )));
    }
    let show = migrate_show(project_dir, config_dir, name)?;
    if !confirm(&show) {
        return Err(usage("approval declined"));
    }
    let project = std::fs::canonicalize(project_dir)
        .unwrap_or_else(|_| project_dir.to_owned())
        .display()
        .to_string();
    let approval = Approval {
        plan_hash: loaded.hash.clone(),
        plan: name.to_owned(),
        project,
        approved_at: now_iso(),
    };
    let path = approval_path(config_dir, &loaded.hash);
    project::write_atomic(
        &path,
        &toml::to_string(&approval).expect("approval serializes"),
    )?;
    Ok(MigrateApprovalReport {
        name: name.to_owned(),
        plan_hash: loaded.hash,
        approval_file: path,
    })
}

pub struct MigrateRunRequest<'a> {
    pub project_dir: &'a Path,
    pub config_dir: &'a Path,
    pub name: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    /// `resume` instead of `execute`.
    pub resume: bool,
    /// Stops cleanly after this many committed batches, as if the process had died there.
    /// For tests; the CLI and MCP never set it.
    pub stop_after_batches: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TableProgressReport {
    pub table: String,
    pub rows: u64,
    pub complete: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateRunReport {
    pub name: String,
    pub plan_hash: String,
    pub resumed: bool,
    /// `complete` or `stopped`.
    pub status: String,
    pub batches_written: usize,
    /// Rows written by this run.
    pub rows_written: u64,
    pub tables: Vec<TableProgressReport>,
    pub post_steps_done: usize,
    pub post_steps_total: usize,
    pub checkpoint_file: PathBuf,
    pub diagnostics: Vec<Diagnostic>,
}

struct Checkpoints {
    path: PathBuf,
    cp: Checkpoint,
}

impl Checkpoints {
    fn save(&mut self) -> Result<(), CoreError> {
        self.cp.updated_at = now_iso();
        let mut text = serde_json::to_string_pretty(&self.cp).expect("checkpoints serialize");
        text.push('\n');
        Ok(project::write_atomic(&self.path, &text)?)
    }

    fn table(&mut self, table: &str) -> &mut TableCheckpoint {
        if let Some(i) = self.cp.tables.iter().position(|t| t.table == table) {
            return &mut self.cp.tables[i];
        }
        self.cp.tables.push(TableCheckpoint {
            table: table.to_owned(),
            last_key: None,
            rows_done: 0,
            complete: false,
        });
        self.cp.tables.last_mut().expect("just pushed")
    }
}

fn read_checkpoint(path: &Path) -> Option<Checkpoint> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn refused_value(table: &str, column: &str, e: &databee_transform::RuleError) -> CoreError {
    let value: String = e.value.chars().take(40).collect();
    usage(format!(
        "{table}.{column}: rule {} refuses the value `{value}`: {}. Nothing of this batch was written; decide the value in the mapping, transform and plan again, or correct it in the source",
        e.rule, e.message
    ))
}

/// A bound for a key value the reader delivered.
fn bound(numeric: bool, value: &str) -> Bound {
    if numeric {
        Bound::Number(value.to_owned())
    } else {
        Bound::Text(value.to_owned())
    }
}

struct Copied {
    rows: u64,
    batches: usize,
    complete: bool,
}

/// Copies one table in batches until it is complete or `budget` batches are used up.
#[allow(clippy::too_many_arguments)]
async fn copy_table(
    reader: &mut AnyReader,
    source: &Resolved,
    writer: &PgMigrationWriter,
    target: &Resolved,
    plan: &MigrationPlan,
    hash: &str,
    d: &DataStep,
    state: Option<ProgressRow>,
    cps: &mut Checkpoints,
    budget: Option<usize>,
) -> Result<Copied, CoreError> {
    let item = format!("table:{}", d.table);
    let write = TableWrite {
        schema: d.schema.clone(),
        table: d.name.clone(),
        columns: d.columns.iter().map(|c| c.target.clone()).collect(),
    };
    let (mut after, mut done) = match (&state, d.mode) {
        (Some(s), _) if s.complete => {
            return Ok(Copied {
                rows: 0,
                batches: 0,
                complete: true,
            });
        }
        (Some(s), TableMode::Keyset) => (s.last_key.clone(), s.rows_done),
        (Some(_), TableMode::Offset) => {
            // No key to continue after: the partial copy is thrown away.
            writer
                .reset_table(&plan.name, hash, &write, &item)
                .await
                .map_err(|e| adapter_err(target, e))?;
            (None, 0)
        }
        (None, _) => (None, 0),
    };
    let order = if d.key.is_empty() {
        RowOrder::AllColumns
    } else {
        RowOrder::Columns(
            d.key
                .iter()
                .map(|k| d.columns[k.index].source.clone())
                .collect(),
        )
    };
    let columns: Vec<String> = d.columns.iter().map(|c| c.source.clone()).collect();
    let mut out = Copied {
        rows: 0,
        batches: 0,
        complete: false,
    };
    loop {
        if budget.is_some_and(|b| out.batches >= b) {
            return Ok(out);
        }
        let request = TableRead {
            schema: d.schema.clone(),
            table: d.name.clone(),
            columns: columns.clone(),
            order: order.clone(),
            page: Page {
                after: after.clone(),
                limit: Some(plan.batch_size),
                offset: if d.mode == TableMode::Offset { done } else { 0 },
                ..Page::default()
            },
        };
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut last_key: Option<Vec<Bound>> = None;
        let mut refused: Option<(String, databee_transform::RuleError)> = None;
        let read = reader
            .read_table(&request, &mut |values| {
                let mut row = Vec::with_capacity(values.len());
                for (c, v) in d.columns.iter().zip(values) {
                    if c.rules.is_empty() {
                        row.push(v.map(str::to_owned));
                    } else {
                        match apply_all(&c.rules, *v) {
                            Ok(x) => row.push(x),
                            Err(e) => {
                                refused = Some((c.target.clone(), e));
                                return Err(AdapterError::Query("value refused".to_owned()));
                            }
                        }
                    }
                }
                if d.mode == TableMode::Keyset {
                    last_key = Some(
                        d.key
                            .iter()
                            .map(|k| bound(k.numeric, values[k.index].unwrap_or("")))
                            .collect(),
                    );
                }
                rows.push(row);
                Ok(())
            })
            .await;
        let n = match read {
            Ok(n) => n,
            Err(e) => {
                return Err(match refused {
                    Some((column, rule)) => refused_value(&d.table, &column, &rule),
                    None => adapter_err(source, e),
                });
            }
        };
        let complete = n < plan.batch_size;
        let new_done = done + n;
        let key_now = if d.mode == TableMode::Keyset {
            last_key.or_else(|| after.clone())
        } else {
            None
        };
        let progress = ProgressRow {
            item: item.clone(),
            last_key: key_now.clone(),
            rows_done: new_done,
            complete,
        };
        writer
            .write_batch(
                &plan.name,
                hash,
                &write,
                &rows,
                d.time_zone.as_deref(),
                &progress,
            )
            .await
            .map_err(|e| adapter_err(target, e))?;
        // The batch is committed with its checkpoint row; the file follows.
        let t = cps.table(&d.table);
        t.last_key = key_now.clone();
        t.rows_done = new_done;
        t.complete = complete;
        cps.save()?;
        out.rows += n;
        out.batches += 1;
        done = new_done;
        after = key_now;
        if complete {
            out.complete = true;
            return Ok(out);
        }
    }
}

/// `execute` and `resume`.
pub async fn migrate_run(req: MigrateRunRequest<'_>) -> Result<MigrateRunReport, CoreError> {
    let loaded = load_migration(req.project_dir, req.name)?;
    let plan = &loaded.plan;
    let hash = loaded.hash.clone();
    if !plan.intact() {
        return Err(usage(format!(
            "migration plan `{}` was changed after it was generated; plan again",
            req.name
        )));
    }
    if !is_approved(req.config_dir, &hash) {
        return Err(usage(format!(
            "migration plan `{}` is not approved (hash {}); review it with `databee migrate preview {}` and approve it with `databee migrate approve {}`",
            req.name,
            &hash[..8],
            req.name,
            req.name
        )));
    }
    if !plan.is_applicable() {
        return Err(usage(format!(
            "migration plan `{}` has errors and cannot be run",
            req.name
        )));
    }
    let target_project = load_project(req.project_dir)?;
    if crate::changeset::revision_of(&target_project)? != plan.target_revision {
        return Err(usage(format!(
            "the target project changed after migration plan `{}` was made; plan again",
            req.name
        )));
    }
    let source = endpoint(req.config_dir, req.from)?;
    let target = endpoint(req.config_dir, req.to)?;
    if target.dialect != Dialect::Postgres {
        return Err(usage(format!(
            "the target connection is {}; a migration with data goes into PostgreSQL",
            target.dialect
        )));
    }
    let cp_path = checkpoint_path(req.project_dir, req.name);
    let file = read_checkpoint(&cp_path);
    if let Some(f) = &file {
        if f.plan_hash != hash {
            return Err(usage(format!(
                "the checkpoint of migration `{}` belongs to another plan hash",
                req.name
            )));
        }
        if f.status == CheckpointStatus::Complete {
            return Err(usage(format!(
                "migration `{}` is complete already; `databee migrate verify {}` checks the result",
                req.name, req.name
            )));
        }
    }

    let mut diagnostics = source.diagnostics.clone();
    diagnostics.extend(target.diagnostics.clone());
    let drift = check_source(
        req.project_dir,
        &target_project,
        plan.source_dialect,
        &source,
    )
    .await?;
    if !drift.is_empty() {
        diagnostics.extend(drift);
        return Err(usage(format!(
            "{}\nnothing was changed",
            diagnostics
                .iter()
                .filter(|d| d.is_error())
                .map(|d| d.message.clone())
                .collect::<Vec<_>>()
                .join("\n")
        )));
    }

    let writer = PgMigrationWriter::connect(&target.url, target.password.as_deref())
        .await
        .map_err(|e| adapter_err(&target, e))?;
    let progress = writer
        .progress(&plan.name, &hash)
        .await
        .map_err(|e| adapter_err(&target, e))?;
    match (&progress, req.resume) {
        (Some(_), false) => {
            return Err(usage(format!(
                "migration `{}` has been started; continue it with `databee migrate resume {}`",
                req.name, req.name
            )));
        }
        (None, true) => {
            return Err(usage(format!(
                "migration `{}` has not started in this target (no progress found); start it with `databee migrate execute {}`",
                req.name, req.name
            )));
        }
        _ => {}
    }
    let tables: Vec<(String, String)> = plan
        .data_steps()
        .map(|(_, d)| (d.schema.clone(), d.name.clone()))
        .collect();
    if progress.is_none() {
        let existing = writer
            .existing_tables(&tables)
            .await
            .map_err(|e| adapter_err(&target, e))?;
        if !existing.is_empty() {
            return Err(usage(format!(
                "the target is not empty: {} exist(s) already. A migration needs a target without the tables it creates; nothing was changed",
                existing
                    .iter()
                    .map(|(s, t)| format!("{s}.{t}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    let progress = progress.unwrap_or_default();
    let find = |item: &str| progress.iter().find(|p| p.item == item).cloned();
    // The progress table is the truth; a checkpoint file ahead of it means the target was
    // restored or replaced.
    if let Some(f) = &file {
        for t in &f.tables {
            let db = find(&format!("table:{}", t.table));
            if t.rows_done > db.as_ref().map_or(0, |p| p.rows_done) {
                return Err(usage(format!(
                    "the checkpoint file says {} rows of {} are done, the target says {}: the target is not the database that run wrote to",
                    t.rows_done,
                    t.table,
                    db.map_or(0, |p| p.rows_done)
                )));
            }
        }
    }
    let mut cps = Checkpoints {
        path: cp_path.clone(),
        cp: Checkpoint {
            plan_hash: hash.clone(),
            status: CheckpointStatus::Running,
            schema_done: find("schema").is_some(),
            tables: progress
                .iter()
                .filter_map(|p| {
                    p.item.strip_prefix("table:").map(|t| TableCheckpoint {
                        table: t.to_owned(),
                        last_key: p.last_key.clone(),
                        rows_done: p.rows_done,
                        complete: p.complete,
                    })
                })
                .collect(),
            post_done: progress
                .iter()
                .filter(|p| p.item.starts_with("post:") && p.complete)
                .count(),
            updated_at: now_iso(),
        },
    };
    let mut report = MigrateRunReport {
        name: plan.name.clone(),
        plan_hash: hash.clone(),
        resumed: req.resume,
        status: "stopped".to_owned(),
        batches_written: 0,
        rows_written: 0,
        tables: Vec::new(),
        post_steps_done: 0,
        post_steps_total: plan
            .steps
            .iter()
            .filter(|s| s.kind == StepKind::Post)
            .count(),
        checkpoint_file: cp_path,
        diagnostics,
    };

    // 1. The schema, with the progress table, in one transaction.
    if !cps.cp.schema_done {
        let schema = plan
            .steps
            .iter()
            .find(|s| s.kind == StepKind::Schema)
            .ok_or_else(|| usage("the plan has no schema step"))?;
        writer
            .run_schema(&plan.name, &hash, "schema", &schema.sql)
            .await
            .map_err(|e| adapter_err(&target, e))?;
        cps.cp.schema_done = true;
        cps.save()?;
    }

    // 2. The data, from one snapshot of the source.
    let mut reader = AnyReader::connect(&source)
        .await
        .map_err(|e| adapter_err(&source, e))?;
    let mut stopped = false;
    for (step, d) in plan.data_steps() {
        let state = find(&format!("table:{}", d.table));
        let budget = req
            .stop_after_batches
            .map(|n| n.saturating_sub(report.batches_written));
        if budget == Some(0) {
            stopped = true;
        }
        let copied = if stopped {
            Copied {
                rows: 0,
                batches: 0,
                complete: state.as_ref().is_some_and(|s| s.complete),
            }
        } else {
            let result = copy_table(
                &mut reader,
                &source,
                &writer,
                &target,
                plan,
                &hash,
                d,
                state,
                &mut cps,
                budget,
            )
            .await;
            match result {
                Ok(c) => c,
                Err(e) => {
                    cps.cp.status = CheckpointStatus::Stopped;
                    let _ = cps.save();
                    return Err(usage(format!(
                        "step {} failed: {e}\nThe migration stopped; fix the cause and run `databee migrate resume {}` to continue",
                        step.id, req.name
                    )));
                }
            }
        };
        report.rows_written += copied.rows;
        report.batches_written += copied.batches;
        if !copied.complete && !stopped {
            stopped = true;
        }
        let t = cps.table(&d.table).clone();
        report.tables.push(TableProgressReport {
            table: d.table.clone(),
            rows: t.rows_done,
            complete: t.complete,
        });
    }
    let _ = reader.finish().await;
    if stopped {
        cps.cp.status = CheckpointStatus::Stopped;
        cps.save()?;
        return Ok(report);
    }

    // 3. Foreign keys, indexes and sequences.
    let mut done = 0;
    for step in plan.steps.iter().filter(|s| s.kind == StepKind::Post) {
        if find(&step.id).is_none_or(|p| !p.complete) {
            writer
                .run_step(&plan.name, &hash, &step.id, &step.sql)
                .await
                .map_err(|e| {
                    cps.cp.status = CheckpointStatus::Stopped;
                    let _ = cps.save();
                    usage(format!(
                        "step {} failed ({}): {}\nThe data is in the target; fix the cause and run `databee migrate resume {}` to continue",
                        step.id,
                        step.title,
                        adapter_err(&target, e),
                        req.name
                    ))
                })?;
        }
        done += 1;
        cps.cp.post_done = done;
        cps.save()?;
    }
    report.post_steps_done = done;
    cps.cp.status = CheckpointStatus::Complete;
    cps.save()?;
    writer
        .finish(&plan.name)
        .await
        .map_err(|e| adapter_err(&target, e))?;
    report.status = "complete".to_owned();
    Ok(report)
}

pub struct MigrateVerifyRequest<'a> {
    pub project_dir: &'a Path,
    pub config_dir: &'a Path,
    pub name: &'a str,
    pub from: &'a str,
    pub to: &'a str,
}

#[derive(Clone, Debug, Serialize)]
pub struct ColumnVerify {
    pub column: String,
    pub source_nulls: u64,
    pub target_nulls: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TableVerify {
    pub table: String,
    pub source_rows: u64,
    pub target_rows: u64,
    pub source_checksum: String,
    pub target_checksum: String,
    /// Columns left out of the checksum (counts and NULLs still compare).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unchecked_columns: Vec<String>,
    pub columns: Vec<ColumnVerify>,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SequenceVerify {
    pub table: String,
    pub column: String,
    pub max: Option<i64>,
    pub last_value: Option<i64>,
    pub is_called: Option<bool>,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct VerifyReport {
    pub name: String,
    pub plan_hash: String,
    pub ok: bool,
    pub tables: Vec<TableVerify>,
    /// Foreign keys the plan adds, and how many of them the target has validated.
    pub foreign_keys_expected: usize,
    pub foreign_keys_valid: usize,
    pub sequences: Vec<SequenceVerify>,
    pub diagnostics: Vec<Diagnostic>,
}

fn err(rule: &str, message: String) -> Diagnostic {
    Diagnostic::error(rule, message)
}

/// Compares source and target: row counts, checksums over normalized values, NULL counts per
/// column, foreign keys (all present and validated) and sequences (at least the maximum).
/// Reads every row of both databases; the source must not change meanwhile.
pub async fn migrate_verify(req: MigrateVerifyRequest<'_>) -> Result<VerifyReport, CoreError> {
    let loaded = load_migration(req.project_dir, req.name)?;
    let plan = &loaded.plan;
    if !plan.intact() {
        return Err(usage(format!(
            "migration plan `{}` was changed after it was generated",
            req.name
        )));
    }
    let source = endpoint(req.config_dir, req.from)?;
    let target = endpoint(req.config_dir, req.to)?;
    if source.dialect != plan.source_dialect {
        return Err(usage(format!(
            "the plan reads a {} database; the source connection is {}",
            plan.source_dialect, source.dialect
        )));
    }
    if target.dialect != Dialect::Postgres {
        return Err(usage(format!(
            "the target connection is {}; a migration with data goes into PostgreSQL",
            target.dialect
        )));
    }
    let mut src = AnyReader::connect(&source)
        .await
        .map_err(|e| adapter_err(&source, e))?;
    let mut tgt = PgDataReader::connect(&target.url, target.password.as_deref())
        .await
        .map_err(|e| adapter_err(&target, e))?;
    let sequence_specs: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| s.post == Some(PostKind::Sequence))
        .filter_map(|s| s.sequence.clone())
        .collect();
    let mut report = VerifyReport {
        name: plan.name.clone(),
        plan_hash: loaded.hash.clone(),
        ok: true,
        tables: Vec::new(),
        foreign_keys_expected: plan
            .steps
            .iter()
            .filter(|s| s.post == Some(PostKind::ForeignKey))
            .count(),
        foreign_keys_valid: 0,
        sequences: Vec::new(),
        diagnostics: Vec::new(),
    };
    let mut maxima: Vec<(String, String, Option<i64>)> = Vec::new();
    for (_, d) in plan.data_steps() {
        let include: Vec<bool> = d.columns.iter().map(|c| c.checksum).collect();
        let order = RowOrder::Columns(Vec::new());

        let mut source_digest = TableDigest::new(include.clone());
        let mut refused: Option<(String, databee_transform::RuleError)> = None;
        let read = src
            .read_table(
                &TableRead {
                    schema: d.schema.clone(),
                    table: d.name.clone(),
                    columns: d.columns.iter().map(|c| c.source.clone()).collect(),
                    order: order.clone(),
                    page: Page::default(),
                },
                &mut |values| {
                    let mut row = Vec::with_capacity(values.len());
                    for (c, v) in d.columns.iter().zip(values) {
                        match apply_all(&c.rules, *v) {
                            Ok(x) => row.push(x.map(|x| normalize(c.norm, &x))),
                            Err(e) => {
                                refused = Some((c.target.clone(), e));
                                return Err(AdapterError::Query("value refused".to_owned()));
                            }
                        }
                    }
                    source_digest.add_row(&row);
                    Ok(())
                },
            )
            .await;
        if let Err(e) = read {
            match refused {
                Some((column, rule)) => {
                    report.diagnostics.push(err(
                        "DB-MIG-105",
                        refused_value(&d.table, &column, &rule).to_string(),
                    ));
                    report.ok = false;
                    continue;
                }
                None => return Err(adapter_err(&source, e)),
            }
        }

        let seq_columns: Vec<(usize, &str)> = sequence_specs
            .iter()
            .filter(|q| q.schema == d.schema && q.table == d.name)
            .filter_map(|q| {
                d.columns
                    .iter()
                    .position(|c| c.target == q.column)
                    .map(|i| (i, q.column.as_str()))
            })
            .collect();
        let mut max_of: Vec<Option<i64>> = vec![None; seq_columns.len()];
        let mut target_digest = TableDigest::new(include);
        tgt.read_table(
            &TableRead {
                schema: d.schema.clone(),
                table: d.name.clone(),
                columns: d.columns.iter().map(|c| c.target.clone()).collect(),
                order,
                page: Page::default(),
            },
            &mut |values| {
                let mut row = Vec::with_capacity(values.len());
                for (c, v) in d.columns.iter().zip(values) {
                    row.push(v.map(|x| normalize(c.norm, x)));
                }
                for ((i, _), max) in seq_columns.iter().zip(max_of.iter_mut()) {
                    if let Some(n) = values[*i].and_then(|v| v.trim().parse::<i64>().ok()) {
                        *max = Some(max.map_or(n, |m| m.max(n)));
                    }
                }
                target_digest.add_row(&row);
                Ok(())
            },
        )
        .await
        .map_err(|e| adapter_err(&target, e))?;
        for ((_, column), max) in seq_columns.iter().zip(&max_of) {
            maxima.push((d.table.clone(), (*column).to_owned(), *max));
        }

        let mut ok = true;
        if source_digest.rows() != target_digest.rows() {
            ok = false;
            report.diagnostics.push(err(
                "DB-MIG-100",
                format!(
                    "{}: the source has {} rows, the target {}",
                    d.table,
                    source_digest.rows(),
                    target_digest.rows()
                ),
            ));
        }
        let (sc, tc) = (source_digest.checksum(), target_digest.checksum());
        if sc != tc {
            ok = false;
            report.diagnostics.push(err(
                "DB-MIG-101",
                format!(
                    "{}: the checksums differ (source {sc}, target {tc})",
                    d.table
                ),
            ));
        }
        let mut columns = Vec::new();
        for (i, c) in d.columns.iter().enumerate() {
            let (a, b) = (source_digest.nulls()[i], target_digest.nulls()[i]);
            if a != b {
                ok = false;
                report.diagnostics.push(err(
                    "DB-MIG-102",
                    format!(
                        "{}.{}: {a} NULLs in the source, {b} in the target",
                        d.table, c.target
                    ),
                ));
            }
            columns.push(ColumnVerify {
                column: c.target.clone(),
                source_nulls: a,
                target_nulls: b,
            });
        }
        report.ok &= ok;
        report.tables.push(TableVerify {
            table: d.table.clone(),
            source_rows: source_digest.rows(),
            target_rows: target_digest.rows(),
            source_checksum: sc,
            target_checksum: tc,
            unchecked_columns: d
                .columns
                .iter()
                .filter(|c| !c.checksum)
                .map(|c| c.target.clone())
                .collect(),
            columns,
            ok,
        });
    }
    src.finish().await.map_err(|e| adapter_err(&source, e))?;

    // Foreign keys: every one the plan adds exists and is validated.
    let states = tgt
        .foreign_key_states(&plan.namespaces)
        .await
        .map_err(|e| adapter_err(&target, e))?;
    report.foreign_keys_valid = states.iter().filter(|s| s.3).count();
    for (schema, table, name, valid) in &states {
        if !valid {
            report.ok = false;
            report.diagnostics.push(err(
                "DB-MIG-103",
                format!("foreign key {name} on {schema}.{table} is not validated"),
            ));
        }
    }
    if states.len() < report.foreign_keys_expected {
        report.ok = false;
        report.diagnostics.push(err(
            "DB-MIG-103",
            format!(
                "the plan adds {} foreign keys, the target has {}",
                report.foreign_keys_expected,
                states.len()
            ),
        ));
    }

    // Sequences: the next value is above everything in the column.
    for q in &sequence_specs {
        let table = format!("{}.{}", q.schema, q.table);
        let max = maxima
            .iter()
            .find(|(t, c, _)| *t == table && *c == q.column)
            .and_then(|(_, _, m)| *m);
        let state = tgt
            .column_sequence(&q.schema, &q.table, &q.column)
            .await
            .map_err(|e| adapter_err(&target, e))?;
        let ok = match (&state, max) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(s), Some(m)) => {
                m < 1
                    || if s.is_called {
                        s.last_value >= m
                    } else {
                        s.last_value > m
                    }
            }
        };
        if !ok {
            report.ok = false;
            report.diagnostics.push(err(
                "DB-MIG-104",
                format!(
                    "{table}.{}: the sequence is at {:?}, the column holds up to {:?}",
                    q.column,
                    state.as_ref().map(|s| s.last_value),
                    max
                ),
            ));
        }
        report.sequences.push(SequenceVerify {
            table,
            column: q.column.clone(),
            max,
            last_value: state.as_ref().map(|s| s.last_value),
            is_called: state.as_ref().map(|s| s.is_called),
            ok,
        });
    }
    tgt.finish().await.map_err(|e| adapter_err(&target, e))?;
    Ok(report)
}

/// `<project>/out/transform/<name>`, the transformed project a migration plans from; for
/// tools that may work nowhere else.
pub fn migration_project_confined(
    project_dir: &Path,
    transform: &str,
) -> Result<PathBuf, CoreError> {
    let dir = crate::transform::transform_dir_confined(project_dir, transform)?;
    if !dir.join(REPORT_FILE).is_file() {
        return Err(usage(format!(
            "there is no transformed project `{transform}`; run schema_transform first"
        )));
    }
    Ok(dir)
}
