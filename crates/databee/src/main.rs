mod check;
mod migrate;
mod plan;
mod studio;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use databee_core::connections::config_dir;
use databee_core::{
    ErdFormat, Lang, PullRequest, connection_list, connection_test, default_code_dir,
    generate_code, generate_dbml, generate_ddl_for, import_dbml, init_with_dialect, inspect,
    pull_sampled, visualize_erd, write_code,
};
use databee_model::{Diagnostic, counted};
use serde_json::{Map, Value, json};

#[derive(Parser)]
#[command(
    name = "databee",
    version,
    about = "Design, inspect and migrate databases"
)]
struct Cli {
    /// Project directory.
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,
    /// Print a single JSON object instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Colour human-readable output: auto (terminals only, honours NO_COLOR), always or never.
    #[arg(long, global = true, value_enum, default_value_t)]
    color: ui::ColorArg,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an empty project.
    Init {
        #[arg(long)]
        name: Option<String>,
        /// SQL dialect of the project (default postgres); `pull` takes it from the URL scheme.
        #[arg(long, value_enum, default_value = "postgres")]
        dialect: DialectArg,
    },
    /// Read a database into the project.
    Pull {
        /// Connection profile from connections.toml.
        #[arg(long, conflicts_with = "url")]
        connection: Option<String>,
        /// Connection URL (falls back to DATABASE_URL).
        #[arg(long)]
        url: Option<String>,
        /// Only read this namespace; repeatable.
        #[arg(long = "schema")]
        schemas: Vec<String>,
        /// MongoDB: documents sampled per collection (default 1000).
        #[arg(long)]
        sample_size: Option<usize>,
        /// MongoDB: `first` (the first documents by _id, reproducible) or `random` (default).
        #[arg(long, value_parser = ["first", "random"])]
        sample_mode: Option<String>,
    },
    /// Summarize the project and report diagnostics.
    Inspect,
    /// Check the project files and the model; optionally apply fixes.
    Validate(check::ValidateArgs),
    /// Run the lint rules; optionally apply fixes.
    Lint(check::LintArgs),
    /// Store the current model files as an immutable snapshot.
    Snapshot {
        /// Snapshot name (default: UTC time, YYYYMMDD-HHMMSS).
        name: Option<String>,
    },
    /// Review, approve and apply ALTER plans.
    Plan {
        #[command(subcommand)]
        command: PlanCommand,
    },
    /// Manage connection profiles.
    Connection {
        #[command(subcommand)]
        command: ConnectionCommand,
    },
    /// Generate artifacts from the project.
    Generate {
        #[command(subcommand)]
        command: GenerateCommand,
    },
    /// Draw diagrams of the project.
    Visualize {
        #[command(subcommand)]
        command: VisualizeCommand,
    },
    /// Apply a changeset to the model as a whole or not at all.
    Changeset {
        #[command(subcommand)]
        command: ChangesetCommand,
    },
    /// Take the last applied changeset back (only if the model did not change since).
    Undo {
        /// Report whether undo is possible and which changeset it would take back; writes nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the revision of the model, the value `base_revision` of a changeset needs.
    Revision,
    /// Serve the project to AI clients over the Model Context Protocol.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Open a project in databee studio (the installed desktop app).
    Studio {
        /// Project directory (default: --project, else the current directory).
        path: Option<PathBuf>,
    },
    /// Write row data and schema artifacts as an export profile (`exports/<name>.toml`) says.
    Export(ExportArgs),
    /// Import a model from another format into an empty project.
    Import {
        #[command(subcommand)]
        command: ImportCommand,
    },
    /// Derive a project for another dialect from this one (model, mapping and conversion report).
    Transform {
        /// Target dialect: postgres, mysql (also MariaDB), sqlite or mongodb. SQL Server is not a target; `generate ddl --dialect mssql` writes T-SQL.
        #[arg(long, value_enum, hide_possible_values = true)]
        to: DialectArg,
        /// Directory of the new project; it must be missing, empty or an earlier result of `transform`.
        #[arg(long)]
        into: PathBuf,
        /// Mapping decisions (default: `mappings/<source>-to-<target>.toml` of the project).
        #[arg(long)]
        mapping: Option<PathBuf>,
    },
    /// Check compatibility with other dialects and the fit of the model for each of them.
    Analyze {
        #[command(subcommand)]
        command: AnalyzeCommand,
    },
    /// Migrate a database with its data into PostgreSQL. `--project` is the transformed project.
    Migrate {
        #[command(subcommand)]
        command: MigrateCommand,
    },
}

#[derive(Subcommand)]
enum MigrateCommand {
    /// Plan the migration into `migrations/<name>.json` of the transformed project.
    Plan {
        /// Source: connection profile name or URL (MySQL, MariaDB, SQLite or SQL Server).
        #[arg(long)]
        from: String,
        /// Target: connection profile name or URL (PostgreSQL).
        #[arg(long)]
        to: String,
        /// Plan name (default: `migrate-<UTC time>`).
        #[arg(long)]
        name: Option<String>,
        /// Rows per batch (default 10000).
        #[arg(long)]
        batch_size: Option<u64>,
    },
    /// Steps, row counts, open decisions and risks of a plan.
    Preview {
        name: String,
        /// Source connection (profile or URL) for the row counts.
        #[arg(long)]
        from: Option<String>,
    },
    /// Approve a plan for its current hash (needs a terminal).
    Approve { name: String },
    /// Run an approved plan: schema, data in batches, then foreign keys, indexes and sequences.
    Execute {
        name: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Continue an interrupted run after its last checkpoint.
    Resume {
        name: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Compare source and target: row counts, checksums, NULLs, foreign keys, sequences.
    Verify {
        name: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
}

#[derive(Subcommand)]
enum AnalyzeCommand {
    /// The conversion report for a target dialect, without writing anything.
    Compatibility {
        /// Target dialect: postgres, mysql (also MariaDB), sqlite or mongodb. SQL Server is not a target; `generate ddl --dialect mssql` writes T-SQL.
        #[arg(long, value_enum, hide_possible_values = true)]
        to: DialectArg,
        /// Mapping decisions (default: `mappings/<source>-to-<target>.toml` of the project).
        #[arg(long)]
        mapping: Option<PathBuf>,
    },
    /// Score the model for PostgreSQL, MySQL/MariaDB, SQLite, MongoDB and SQL Server, with the reason of each deduction.
    Fit,
}

#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
struct ExportArgs {
    #[command(subcommand)]
    command: Option<ExportCommand>,
    /// Export profile: `exports/<profile>.toml` in the project.
    profile: Option<String>,
    /// Connection profile for the data part (default: the one in the export profile).
    #[arg(long, conflicts_with = "url")]
    connection: Option<String>,
    /// Connection URL for the data part (falls back to DATABASE_URL if the profile names none).
    #[arg(long)]
    url: Option<String>,
    /// Write to this directory instead of the one in the profile.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Stop (and write nothing) if a column marked sensitive is exported without a `mask` rule.
    #[arg(long)]
    strict: bool,
}

#[derive(clap::Args)]
struct GenerateDataArgs {
    /// Run the generating export profile `exports/<profile>.toml` instead (its `[[data]]`
    /// entries have `generate`).
    #[arg(long, conflicts_with_all = ["rows", "seed", "format"])]
    profile: Option<String>,
    /// Rows per entity.
    #[arg(long, default_value_t = 10)]
    rows: u64,
    /// The same seed gives the same data.
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Output format (repeatable; default sql-insert).
    #[arg(long, value_enum)]
    format: Vec<DataFormatArg>,
    /// Write to this directory (default: out/generated in the project).
    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum DataFormatArg {
    Csv,
    Ndjson,
    SqlInsert,
    SqlCopy,
}

#[derive(Subcommand)]
enum ExportCommand {
    /// List the export profiles of the project.
    List,
    /// Validate an export profile against the model without running it.
    Check {
        #[arg(value_name = "PROFILE")]
        name: String,
    },
}

#[derive(Subcommand)]
enum ChangesetCommand {
    /// Apply a changeset file (JSON; `-` reads stdin). A rejected changeset changes nothing.
    Apply {
        file: String,
        /// Check and report, but write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the JSON Schema of changesets.
    Schema,
}

#[derive(Subcommand)]
enum McpCommand {
    /// Serve tools over stdio. Every profile has the reader tools (schema_summary,
    /// schema_validate, schema_visualize, schema_diff, schema_get); add more with --profile.
    Serve {
        #[arg(long, value_parser = ["stdio"], default_value = "stdio")]
        transport: String,
        /// Tool profile; repeatable. designer: changesets and undo. generator: DDL and DBML.
        /// planner: snapshots and ALTER plans. operator: apply a plan a human approved.
        /// exporter: export profiles and runs (writes only below out/).
        #[arg(long = "profile", value_parser = ["reader", "designer", "generator", "planner", "operator", "exporter"])]
        profiles: Vec<String>,
    },
}

#[derive(Subcommand)]
enum VisualizeCommand {
    /// Entity relationship diagram (stdout, or a file with --output).
    Erd {
        #[arg(long, value_parser = ["mermaid", "dot"], default_value = "mermaid")]
        format: String,
        /// Only draw this namespace; repeatable.
        #[arg(long = "schema")]
        schemas: Vec<String>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Diagram as SVG or HTML (default: `diagrams/<view>.<format>` in the project).
    Render {
        #[arg(long, value_parser = ["erd", "focus", "diff", "overview"], default_value = "erd")]
        view: String,
        /// Entity for the focus view: `name` or `namespace.name`.
        #[arg(long)]
        entity: Option<String>,
        /// How far the focus view follows foreign keys.
        #[arg(long, default_value_t = 1)]
        depth: u8,
        /// Snapshot the diff view starts from (default: the newest).
        #[arg(long)]
        from: Option<String>,
        /// Only draw this namespace (erd view); repeatable.
        #[arg(long = "schema")]
        schemas: Vec<String>,
        #[arg(long, value_parser = ["keys", "columns", "full"], default_value = "columns")]
        detail: String,
        #[arg(long, value_parser = ["light", "dark", "print"], default_value = "light")]
        theme: String,
        #[arg(long, value_parser = ["svg", "html"], default_value = "svg")]
        format: String,
        #[arg(long)]
        output: Option<PathBuf>,
        /// Open the file with the system viewer (only in an interactive terminal).
        #[arg(long)]
        open: bool,
    },
}

#[derive(Subcommand)]
enum ImportCommand {
    /// Read a DBML file into an empty project.
    Dbml { file: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum DialectArg {
    Postgres,
    #[value(alias = "mariadb")]
    Mysql,
    Sqlite,
    Mongodb,
    #[value(alias = "sqlserver")]
    Mssql,
}

impl From<DialectArg> for databee_model::Dialect {
    fn from(d: DialectArg) -> Self {
        match d {
            DialectArg::Postgres => databee_model::Dialect::Postgres,
            DialectArg::Mysql => databee_model::Dialect::Mysql,
            DialectArg::Sqlite => databee_model::Dialect::Sqlite,
            DialectArg::Mongodb => databee_model::Dialect::Mongodb,
            DialectArg::Mssql => databee_model::Dialect::Mssql,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CodeLang {
    Rust,
    Typescript,
    Python,
    Csharp,
}

impl From<CodeLang> for Lang {
    fn from(l: CodeLang) -> Lang {
        match l {
            CodeLang::Rust => Lang::Rust,
            CodeLang::Typescript => Lang::TypeScript,
            CodeLang::Python => Lang::Python,
            CodeLang::Csharp => Lang::CSharp,
        }
    }
}

#[derive(Subcommand)]
enum GenerateCommand {
    /// Synthetic test data from the model, without a database: rows that keep every reference
    /// (foreign keys, unique keys, enums, simple checks), in the load order of an export; the
    /// same model, seed and options always give the same bytes. Without `--profile`: `--rows`
    /// rows for every entity.
    Data(GenerateDataArgs),
    /// DDL script (stdout, or a file with --output) in the dialect of the project or --dialect.
    Ddl {
        #[arg(long)]
        output: Option<PathBuf>,
        /// postgres, mysql (also MariaDB), sqlite or mongodb; default: the dialect of the project.
        #[arg(long, value_enum)]
        dialect: Option<DialectArg>,
    },
    /// DBML for the project (stdout, or a file with --output).
    Dbml {
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Code for the model: Rust (sqlx), TypeScript (Drizzle), Python (SQLAlchemy) or C# (EF Core).
    /// Writes files to `generated/<lang>/` in the project, or to --output.
    Code {
        #[arg(long, value_enum)]
        lang: CodeLang,
        /// Directory to write to (default: `generated/<lang>/` in the project).
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// ALTER plan between two snapshots or a snapshot and the current model.
    Alter {
        /// Snapshot to start from (default: the newest).
        #[arg(long)]
        from: Option<String>,
        /// Snapshot to end at (default: the current model).
        #[arg(long)]
        to: Option<String>,
        /// Confirm a rename as old=new (`schema.table` or `schema.table.column`); repeatable.
        #[arg(long = "rename")]
        renames: Vec<String>,
        /// Plan name (default: `alter-<UTC time>`).
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand)]
enum PlanCommand {
    /// Show the steps, risks and hash of a plan.
    Show { name: String },
    /// Approve a plan for its current hash (needs a terminal).
    Approve { name: String },
    /// Run an approved plan against a database; a second run continues an interrupted one.
    Apply {
        name: String,
        /// Connection profile from connections.toml.
        #[arg(long, conflicts_with = "url")]
        connection: Option<String>,
        /// Connection URL (falls back to DATABASE_URL).
        #[arg(long)]
        url: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConnectionCommand {
    /// List configured profiles.
    List,
    /// Connect with a profile and print the server version.
    Test { name: String },
}

/// What a command produced: a JSON body (with `diagnostics` removed) and text.
struct Output {
    body: Map<String, Value>,
    diagnostics: Vec<Diagnostic>,
    text: String,
}

/// The console form of an export or generate report.
fn export_output(report: databee_core::ExportReport, verb: &str) -> Output {
    let mut text = if report.written {
        let rows: u64 = report.files.iter().filter_map(|f| f.rows).sum();
        let mut text = format!(
            "{verb} {} ({}) to {} at {}",
            counted(report.files.len(), "file", "files"),
            counted(rows as usize, "row", "rows"),
            report.output,
            databee_core::utc_now_iso()
        );
        for f in &report.files {
            text.push_str(&format!(
                "\n  {}  {}  {}",
                f.path,
                f.rows
                    .map_or(String::new(), |n| counted(n as usize, "row", "rows")),
                &f.sha256[..12]
            ));
        }
        text
    } else {
        format!("Export `{}` failed, nothing was written", report.profile)
    };
    let mut body = to_body(&report);
    let diagnostics = body
        .remove("diagnostics")
        .map(|v| serde_json::from_value(v).expect("diagnostics round-trip"))
        .unwrap_or_default();
    text = text.trim_end().to_owned();
    Output {
        body,
        diagnostics,
        text,
    }
}

/// `changeset 3`, or `changesets 3, 2, 1 in one step`; numbers newest first.
fn changesets(numbers: &[u32]) -> String {
    let list: Vec<String> = numbers.iter().map(u32::to_string).collect();
    match list.len() {
        1 => format!("changeset {}", list[0]),
        _ => format!("changesets {} in one step", list.join(", ")),
    }
}

fn to_body<T: serde::Serialize>(report: &T) -> Map<String, Value> {
    match serde_json::to_value(report).expect("reports serialize") {
        Value::Object(map) => map,
        _ => unreachable!("reports are objects"),
    }
}

/// A person is at the terminal: stdin and stdout are terminals (`DATABEE_NO_OPEN` turns it off).
fn interactive() -> bool {
    use std::io::IsTerminal;
    std::env::var_os("DATABEE_NO_OPEN").is_none()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
}

fn open_with_viewer(path: &std::path::Path) -> Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    command.arg(path).spawn()?;
    Ok(())
}

fn counts_line(c: &databee_transform::Counts) -> String {
    format!(
        "{} exact, {} equivalent, {} lossy, {} open decisions, {} unsupported",
        c.exact, c.equivalent, c.lossy, c.manual, c.unsupported
    )
}

async fn run(cli: &Cli) -> Result<Output> {
    let diagnostics_of = |body: &mut Map<String, Value>| -> Vec<Diagnostic> {
        body.remove("diagnostics")
            .map(|v| serde_json::from_value(v).expect("diagnostics round-trip"))
            .unwrap_or_default()
    };
    Ok(match &cli.command {
        Command::Init { name, dialect } => {
            let report = init_with_dialect(&cli.project, name.as_deref(), (*dialect).into())?;
            Output {
                text: format!(
                    "Created project `{}` in {}",
                    report.project,
                    report.path.display()
                ),
                body: to_body(&report),
                diagnostics: vec![],
            }
        }
        Command::Pull {
            connection,
            url,
            schemas,
            sample_size,
            sample_mode,
        } => {
            let sampling = if sample_size.is_some() || sample_mode.is_some() {
                Some(databee_core::Sampling {
                    size: sample_size.unwrap_or(databee_core::DEFAULT_SAMPLE_SIZE),
                    mode: sample_mode
                        .as_deref()
                        .and_then(databee_core::SampleMode::parse)
                        .unwrap_or_default(),
                })
            } else {
                None
            };
            let report = pull_sampled(
                PullRequest {
                    project_dir: &cli.project,
                    config_dir: &config_dir()?,
                    connection: connection.as_deref(),
                    url: url.as_deref(),
                    schemas,
                },
                sampling,
            )
            .await?;
            let s = &report.summary;
            let text = format!("Pulled {} from `{}`", s.describe(), report.connection);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Changeset {
            command: ChangesetCommand::Schema,
        } => {
            let schema = schemars::schema_for!(databee_core::Changeset);
            let schema =
                databee_model::sort_keys(serde_json::to_value(&schema).expect("schema serializes"));
            Output {
                text: serde_json::to_string_pretty(&schema).expect("schema serializes"),
                body: to_body(&schema),
                diagnostics: vec![],
            }
        }
        Command::Changeset {
            command: ChangesetCommand::Apply { file, dry_run },
        } => {
            let text = if file == "-" {
                let mut buf = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
                buf
            } else {
                std::fs::read_to_string(file)
                    .map_err(|e| anyhow::anyhow!("cannot read {file}: {e}"))?
            };
            let mut changeset: databee_core::Changeset = databee_core::Changeset::parse(&text)
                .map_err(|e| anyhow::anyhow!("not a valid changeset: {e}"))?;
            changeset.dry_run |= *dry_run;
            let report = databee_core::apply_changeset_system(&cli.project, &changeset)?;
            let text = if report.applied {
                format!(
                    "Applied {}: {} changed, revision {}",
                    counted(changeset.ops.len(), "operation", "operations"),
                    counted(report.changed_files.len(), "file", "files"),
                    report.revision
                )
            } else if report.dry_run && !report.diagnostics.iter().any(Diagnostic::is_error) {
                format!(
                    "Dry run: {} would change, nothing was written",
                    counted(report.changed_files.len(), "file", "files")
                )
            } else {
                "Changeset rejected, nothing was written".to_owned()
            };
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Undo { dry_run: true } => {
            let status = databee_core::undo_status(&cli.project)?;
            let text = if status.available {
                format!(
                    "Undo would take back {} (revision {})",
                    changesets(&status.history_entries),
                    status.revision
                )
            } else {
                "Nothing can be undone".to_owned()
            };
            let mut body = to_body(&status);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Undo { dry_run: false } => {
            let report = databee_core::undo(&cli.project)?;
            let text = if report.undone {
                format!(
                    "Undid {}: {} restored, revision {}",
                    changesets(&report.history_entries),
                    counted(report.changed_files.len(), "file", "files"),
                    report.revision
                )
            } else {
                "Nothing was undone".to_owned()
            };
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Studio { path } => {
            let project = path.as_ref().unwrap_or(&cli.project);
            studio::launch(project)?;
            Output {
                text: format!("Opening {} in databee studio", project.display()),
                body: Map::new(),
                diagnostics: vec![],
            }
        }
        Command::Revision => {
            let report = databee_core::revision(&cli.project)?;
            Output {
                text: report.revision.clone(),
                body: to_body(&report),
                diagnostics: vec![],
            }
        }
        Command::Export(ExportArgs {
            command: Some(ExportCommand::List),
            ..
        }) => {
            let report = databee_core::export_list(&cli.project)?;
            let mut text = String::new();
            for p in &report.profiles {
                text.push_str(&format!(
                    "{}  {} data, {} schema  -> {}",
                    p.name, p.data_entries, p.schema_entries, p.output
                ));
                if let Some(c) = &p.connection {
                    text.push_str(&format!("  connection={c}"));
                }
                text.push('\n');
            }
            if report.profiles.is_empty() {
                text.push_str("No export profiles; they live in exports/<name>.toml");
            }
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text: text.trim_end().to_owned(),
            }
        }
        Command::Export(ExportArgs {
            command: Some(ExportCommand::Check { name: profile }),
            ..
        }) => {
            let report = databee_core::export_check(&cli.project, profile)?;
            let failed = report.diagnostics.iter().any(Diagnostic::is_error);
            let text = if failed {
                format!("Export profile `{profile}` is not valid")
            } else {
                format!(
                    "Export profile `{profile}` is valid: {}{}",
                    counted(report.tables.len(), "table", "tables"),
                    if report.needs_connection {
                        ", needs a connection"
                    } else {
                        ", needs no connection"
                    }
                )
            };
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Export(args) => {
            let report = databee_core::run_export(databee_core::ExportRequest {
                project_dir: &cli.project,
                config_dir: &config_dir()?,
                profile: args
                    .profile
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("give an export profile: `databee export <profile>`, `export list` or `export check <profile>`"))?,
                connection: args.connection.as_deref(),
                url: args.url.as_deref(),
                output: args.output.as_deref(),
                confined: false,
                strict: args.strict,
                mask_key: None,
            })
            .await?;
            export_output(report, "Exported")
        }
        Command::Generate {
            command: GenerateCommand::Data(args),
        } => {
            let report = match &args.profile {
                Some(profile) => {
                    databee_core::run_export(databee_core::ExportRequest {
                        project_dir: &cli.project,
                        config_dir: &config_dir()?,
                        profile,
                        connection: None,
                        url: None,
                        output: args.output.as_deref(),
                        confined: false,
                        strict: false,
                        mask_key: None,
                    })
                    .await?
                }
                None => {
                    let formats: Vec<databee_model::DataFormat> = args
                        .format
                        .iter()
                        .map(|f| match f {
                            DataFormatArg::Csv => databee_model::DataFormat::Csv,
                            DataFormatArg::Ndjson => databee_model::DataFormat::Ndjson,
                            DataFormatArg::SqlInsert => databee_model::DataFormat::SqlInsert,
                            DataFormatArg::SqlCopy => databee_model::DataFormat::SqlCopy,
                        })
                        .collect();
                    databee_core::generate_data(databee_core::GenerateRequest {
                        project_dir: &cli.project,
                        config_dir: &config_dir()?,
                        rows: args.rows,
                        seed: args.seed,
                        formats: &formats,
                        output: args.output.as_deref(),
                        confined: false,
                    })
                    .await?
                }
            };
            export_output(report, "Generated")
        }
        Command::Validate(_) | Command::Lint(_) | Command::Mcp { .. } => {
            unreachable!("handled in main")
        }
        Command::Transform { to, into, mapping } => {
            let dialect: databee_model::Dialect = (*to).into();
            let report = databee_core::transform_project(
                &cli.project,
                dialect.as_str(),
                into,
                mapping.as_deref(),
            )?;
            let open = report.unresolved().count();
            let mut text = format!(
                "Transformed {} to {} in {}: {}\n  {}",
                report.source_dialect,
                report.target_dialect,
                into.display(),
                match report.status {
                    databee_transform::Status::Complete => "complete".to_owned(),
                    databee_transform::Status::Incomplete => format!(
                        "incomplete, {} open; the model holds placeholders until the mapping decides them",
                        counted(open, "decision", "decisions")
                    ),
                },
                counts_line(&report.counts)
            );
            if report.status == databee_transform::Status::Complete {
                text.push_str("\n  every conversion is decided");
            }
            let mut body = to_body(&report);
            body.remove("conversions");
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Analyze {
            command: AnalyzeCommand::Compatibility { to, mapping },
        } => {
            let dialect: databee_model::Dialect = (*to).into();
            let report = databee_core::analyze_compatibility(
                &cli.project,
                dialect.as_str(),
                mapping.as_deref(),
            )?;
            let text = format!(
                "{} to {}: {}\n  {}",
                report.source_dialect,
                report.target_dialect,
                match report.status {
                    databee_transform::Status::Complete => "complete",
                    databee_transform::Status::Incomplete => "incomplete (open decisions)",
                },
                counts_line(&report.counts)
            );
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Migrate { command } => run_migrate(cli, command).await?,
        Command::Analyze {
            command: AnalyzeCommand::Fit,
        } => {
            let report = databee_core::analyze_fit(&cli.project)?;
            let text = report.render_text();
            Output {
                body: to_body(&report),
                diagnostics: Vec::new(),
                text: text.trim_end().to_owned(),
            }
        }
        Command::Inspect => {
            let report = inspect(&cli.project)?;
            let s = &report.summary;
            let text = format!(
                "Project `{}`\n  namespaces:  {}\n  entities:    {}\n  fields:      {}\n  constraints: {}\n  indexes:     {}\n  types:       {}",
                report.project,
                s.namespaces,
                s.entities,
                s.fields,
                s.constraints,
                s.indexes,
                s.types
            );
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Generate {
            command: GenerateCommand::Ddl { output, dialect },
        } => {
            let report = generate_ddl_for(&cli.project, dialect.map(Into::into))?;
            let failed = report.diagnostics.iter().any(Diagnostic::is_error);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            let mut text = report.sql.trim_end().to_owned();
            if let (Some(path), false) = (output, failed) {
                std::fs::write(path, &report.sql)?;
                body.remove("sql");
                body.insert("output".into(), json!(path));
                text = format!(
                    "Wrote {} to {}",
                    counted(report.statements, "statement", "statements"),
                    path.display()
                );
            }
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Generate {
            command: GenerateCommand::Code { lang, output },
        } => {
            let lang = Lang::from(*lang);
            let report = generate_code(&cli.project, lang)?;
            let failed = report.diagnostics.iter().any(Diagnostic::is_error);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            let mut text = String::new();
            if !failed {
                let dir = output
                    .clone()
                    .unwrap_or_else(|| default_code_dir(&cli.project, lang));
                let written = write_code(&dir, &report.files)?;
                text = format!(
                    "Wrote {} to {}",
                    counted(written.len(), "file", "files"),
                    dir.display()
                );
                body.insert("files".into(), json!(written));
                body.insert("output".into(), json!(dir));
            }
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Generate {
            command: GenerateCommand::Dbml { output },
        } => {
            let report = generate_dbml(&cli.project)?;
            let failed = report.diagnostics.iter().any(Diagnostic::is_error);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            let mut text = report.dbml.trim_end().to_owned();
            if let (Some(path), false) = (output, failed) {
                std::fs::write(path, &report.dbml)?;
                body.remove("dbml");
                body.insert("output".into(), json!(path));
                text = format!("Wrote DBML to {}", path.display());
            }
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Visualize {
            command:
                VisualizeCommand::Erd {
                    format,
                    schemas,
                    output,
                },
        } => {
            let format = if format == "dot" {
                ErdFormat::Dot
            } else {
                ErdFormat::Mermaid
            };
            let report = visualize_erd(&cli.project, format, schemas)?;
            let failed = report.diagnostics.iter().any(Diagnostic::is_error);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            let mut text = report.erd.trim_end().to_owned();
            if let (Some(path), false) = (output, failed) {
                std::fs::write(path, &report.erd)?;
                body.remove("erd");
                body.insert("output".into(), json!(path));
                text = format!("Wrote {} diagram to {}", report.format, path.display());
            }
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Visualize {
            command:
                VisualizeCommand::Render {
                    view,
                    entity,
                    depth,
                    from,
                    schemas,
                    detail,
                    theme,
                    format,
                    output,
                    open,
                },
        } => {
            let report = databee_core::render(&databee_core::RenderRequest {
                project_dir: &cli.project,
                view,
                schemas,
                entity: entity.as_deref(),
                depth: *depth,
                from: from.as_deref(),
                detail,
                theme,
                format,
            })?;
            let mut body = to_body(&report);
            body.remove("content");
            body.remove("warnings");
            let mut diagnostics = diagnostics_of(&mut body);
            diagnostics.extend(report.warnings.iter().cloned());
            let mut text = String::new();
            if report.manifest.is_some() {
                let target = match output {
                    Some(path) => path.clone(),
                    None => cli.project.join(databee_core::default_diagram_path(
                        &report.view,
                        report.format,
                    )),
                };
                let size = databee_core::write_diagram(&target, &report.content)?;
                body.insert("output".into(), json!(target));
                body.insert("bytes".into(), json!(size));
                text = format!("Wrote {} diagram to {}", report.view, target.display());
                if *open && interactive() {
                    open_with_viewer(&target)?;
                }
            }
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Snapshot { name } => {
            let report = databee_core::snapshot(&cli.project, name.as_deref())?;
            Output {
                text: format!("Created snapshot `{}`", report.name),
                body: to_body(&report),
                diagnostics: vec![],
            }
        }
        Command::Generate {
            command:
                GenerateCommand::Alter {
                    from,
                    to,
                    renames,
                    name,
                },
        } => {
            let report = databee_core::generate_alter(databee_core::AlterRequest {
                project_dir: &cli.project,
                from: from.as_deref(),
                to: to.as_deref(),
                renames,
                name: name.as_deref(),
            })?;
            let text = format!(
                "Wrote {} and {}\nplan hash {}\n{}: {} destructive, {} rewriting, {} needing a backfill{}",
                report.plan_file.display(),
                report.script_file.display(),
                report.plan_hash,
                counted(report.steps, "step", "steps"),
                report.destructive,
                report.rewrites,
                report.backfills,
                if report.applicable {
                    ""
                } else {
                    "\nThe plan cannot be applied: see the errors above"
                }
            );
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Import {
            command: ImportCommand::Dbml { file },
        } => {
            let report = import_dbml(&cli.project, file)?;
            let s = &report.summary;
            let text = if report.saved {
                format!("Imported {} from {}", s.describe(), file.display())
            } else {
                format!("Nothing imported from {}", file.display())
            };
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Plan {
            command: PlanCommand::Show { name },
        } => {
            let report = databee_core::show_plan(&cli.project, &config_dir()?, name)?;
            let text = plan::render_show(ui::out(), &report);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Plan {
            command: PlanCommand::Approve { name },
        } => {
            plan::ensure_terminal()?;
            let report =
                databee_core::approve_plan(&cli.project, &config_dir()?, name, &mut |show| {
                    plan::confirm_on_terminal(show).unwrap_or(false)
                })?;
            Output {
                text: format!(
                    "Approved plan `{}` ({}); the approval is stored in {}",
                    report.name,
                    &report.plan_hash[..8],
                    report.approval_file.display()
                ),
                body: to_body(&report),
                diagnostics: vec![],
            }
        }
        Command::Plan {
            command:
                PlanCommand::Apply {
                    name,
                    connection,
                    url,
                },
        } => {
            let report = databee_core::apply_plan(databee_core::ApplyRequest {
                project_dir: &cli.project,
                config_dir: &config_dir()?,
                name,
                connection: connection.as_deref(),
                url: url.as_deref(),
                stop_after_groups: None,
            })
            .await?;
            let text = if report.completed {
                format!(
                    "Applied {} of {} of plan `{}`; the database matches the target model",
                    report.steps_applied + report.resumed_from,
                    counted(report.steps_total, "step", "steps"),
                    report.name
                )
            } else {
                format!(
                    "Plan `{}` is not complete: {} of {} done",
                    report.name,
                    report.steps_applied + report.resumed_from,
                    counted(report.steps_total, "step", "steps")
                )
            };
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        Command::Connection {
            command: ConnectionCommand::List,
        } => {
            let profiles = connection_list(&config_dir()?)?;
            let mut text = String::new();
            for p in &profiles {
                text.push_str(&format!("{}  {}  {}", p.name, p.dialect.as_str(), p.url));
                if let Some(source) = &p.password_source {
                    text.push_str(&format!("  password={source}"));
                }
                text.push('\n');
            }
            if profiles.is_empty() {
                text.push_str("No connections configured");
            }
            let mut body = Map::new();
            body.insert("connections".into(), json!(profiles));
            Output {
                body,
                diagnostics: vec![],
                text: text.trim_end().to_owned(),
            }
        }
        Command::Connection {
            command: ConnectionCommand::Test { name },
        } => {
            let report = connection_test(&config_dir()?, name).await?;
            let text = format!("Connected to `{}`: {}", report.name, report.server_version);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
    })
}

async fn run_migrate(cli: &Cli, command: &MigrateCommand) -> Result<Output> {
    use databee_core::{
        MigratePlanRequest, MigrateRunRequest, MigrateVerifyRequest, migrate_approve, migrate_plan,
        migrate_preview, migrate_run, migrate_verify,
    };
    let config = config_dir()?;
    let diagnostics_of = |body: &mut Map<String, Value>| -> Vec<Diagnostic> {
        body.remove("diagnostics")
            .map(|v| serde_json::from_value(v).expect("diagnostics round-trip"))
            .unwrap_or_default()
    };
    Ok(match command {
        MigrateCommand::Plan {
            from,
            to,
            name,
            batch_size,
        } => {
            let report = migrate_plan(MigratePlanRequest {
                project_dir: &cli.project,
                config_dir: &config,
                from,
                to,
                name: name.as_deref(),
                batch_size: *batch_size,
            })
            .await?;
            let text = format!(
                "Planned migration `{}` ({} tables, {}) in {}\nhash {}\nReview it with `databee migrate preview {}`, approve it with `databee migrate approve {}`.",
                report.name,
                report.tables,
                counted(report.steps, "step", "steps"),
                report.plan_file.display(),
                report.plan_hash,
                report.name,
                report.name
            );
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        MigrateCommand::Preview { name, from } => {
            let report = migrate_preview(&cli.project, &config, name, from.as_deref()).await?;
            let text = migrate::render_preview(ui::out(), &report);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        MigrateCommand::Approve { name } => {
            migrate::ensure_terminal()?;
            let report = migrate_approve(&cli.project, &config, name, &mut |show| {
                migrate::confirm_on_terminal(show).unwrap_or(false)
            })?;
            Output {
                text: format!(
                    "Approved migration `{}` ({}); the approval is stored in {}",
                    report.name,
                    &report.plan_hash[..8],
                    report.approval_file.display()
                ),
                body: to_body(&report),
                diagnostics: vec![],
            }
        }
        MigrateCommand::Execute { name, from, to } | MigrateCommand::Resume { name, from, to } => {
            let resume = matches!(command, MigrateCommand::Resume { .. });
            let report = migrate_run(MigrateRunRequest {
                project_dir: &cli.project,
                config_dir: &config,
                name,
                from,
                to,
                resume,
                stop_after_batches: None,
            })
            .await?;
            let text = migrate::render_run(ui::out(), &report);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
        MigrateCommand::Verify { name, from, to } => {
            let report = migrate_verify(MigrateVerifyRequest {
                project_dir: &cli.project,
                config_dir: &config,
                name,
                from,
                to,
            })
            .await?;
            let text = migrate::render_verify(ui::out(), &report);
            let mut body = to_body(&report);
            let diagnostics = diagnostics_of(&mut body);
            Output {
                body,
                diagnostics,
                text,
            }
        }
    })
}

fn render(cli: &Cli, out: Output) -> ExitCode {
    let failed = out.diagnostics.iter().any(Diagnostic::is_error);
    if cli.json {
        let mut body = out.body;
        body.insert("ok".into(), json!(!failed));
        body.insert("diagnostics".into(), json!(out.diagnostics));
        println!("{}", serde_json::to_string_pretty(&body).expect("json"));
    } else if matches!(
        cli.command,
        Command::Generate { .. } | Command::Visualize { .. }
    ) {
        // stdout carries only the artifact.
        if !out.text.is_empty() {
            println!("{}", out.text);
        }
        for d in &out.diagnostics {
            eprintln!("{}", ui::diagnostic_line(ui::plain(), d));
        }
    } else {
        println!("{}", out.text);
        for d in &out.diagnostics {
            println!("{}", ui::diagnostic_line(ui::out(), d));
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

async fn serve_mcp(project: &std::path::Path, names: &[String]) -> Result<()> {
    let profiles = names
        .iter()
        .map(|n| databee_mcp::Profile::parse(n).expect("clap restricts the profile names"))
        .collect();
    let config = config_dir()?;
    databee_mcp::serve_stdio(project.to_owned(), profiles, config)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    ui::set_mode(cli.color);
    let result = match &cli.command {
        Command::Validate(args) => check::run_validate(&cli.project, cli.json, args),
        Command::Lint(args) => check::run_lint(&cli.project, cli.json, args),
        // stdout carries the protocol, so nothing else may print there.
        Command::Mcp {
            command: McpCommand::Serve { profiles, .. },
        } => serve_mcp(&cli.project, profiles)
            .await
            .map(|()| ExitCode::SUCCESS),
        _ => run(&cli).await.map(|out| render(&cli, out)),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            if cli.json {
                let body = json!({ "ok": false, "diagnostics": [], "error": format!("{e:#}") });
                println!("{}", serde_json::to_string_pretty(&body).expect("json"));
            } else {
                eprintln!("{} {e:#}", ui::err().paint(runemark::Tone::Error, "error:"));
            }
            ExitCode::from(2)
        }
    }
}
