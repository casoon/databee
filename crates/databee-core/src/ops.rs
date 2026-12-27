//! Core operations behind the CLI: `init`, `pull`, `inspect`, `connection_*`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_adapter::{AdapterError, CatalogRefs, Dialect, IntrospectOptions, SchemaIntrospector};
use databee_model::{Diagnostic, Files, MANIFEST_PATH, Project, file_stem};
use databee_mongodb::{MongodbIntrospector, Sampling};
use databee_mssql::MssqlIntrospector;
use databee_mysql::MysqlIntrospector;
use databee_postgres::PgIntrospector;
use databee_sqlite::SqliteIntrospector;
use serde::Serialize;

use crate::CoreError;
use crate::connections::{self, ProfileInfo, Resolved};
use crate::project::{self, ProjectError, ProjectLock};
use crate::reconcile::reconcile;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub namespaces: usize,
    pub entities: usize,
    pub fields: usize,
    pub constraints: usize,
    pub indexes: usize,
    pub types: usize,
}

impl Summary {
    /// "1 namespace, 4 entities, ..." for the CLI messages.
    pub fn describe(&self) -> String {
        use databee_model::counted;
        format!(
            "{}, {}, {}, {}, {}, {}",
            counted(self.namespaces, "namespace", "namespaces"),
            counted(self.entities, "entity", "entities"),
            counted(self.fields, "field", "fields"),
            counted(self.constraints, "constraint", "constraints"),
            counted(self.indexes, "index", "indexes"),
            counted(self.types, "type", "types"),
        )
    }

    pub fn of(p: &Project) -> Summary {
        fn count(fields: &[databee_model::Field]) -> usize {
            fields.iter().map(|f| 1 + count(&f.children)).sum()
        }
        let mut s = Summary {
            namespaces: p.namespaces.len(),
            entities: p.entities.len(),
            types: p.types.len(),
            ..Summary::default()
        };
        for e in &p.entities {
            s.fields += count(&e.fields);
            s.constraints += usize::from(e.primary_key.is_some())
                + e.unique_keys.len()
                + e.foreign_keys.len()
                + e.checks.len();
            s.indexes += e.indexes.len();
        }
        s
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct InitReport {
    pub project: String,
    pub path: PathBuf,
}

/// Creates an empty PostgreSQL project in `path`; refuses if one already exists.
pub fn init(path: &Path, name: Option<&str>) -> Result<InitReport, CoreError> {
    init_with_dialect(path, name, Dialect::Postgres)
}

/// Creates an empty project of `dialect` in `path`; refuses if one already exists.
pub fn init_with_dialect(
    path: &Path,
    name: Option<&str>,
    dialect: Dialect,
) -> Result<InitReport, CoreError> {
    if path.join(MANIFEST_PATH).exists() {
        return Err(CoreError::Usage(format!(
            "a project already exists at {}",
            path.display()
        )));
    }
    refuse_lost_manifest(path)?;
    let name = match name {
        Some(n) => n.to_owned(),
        None => std::fs::canonicalize(path)
            .ok()
            .or_else(|| std::env::current_dir().ok().map(|d| d.join(path)))
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "project".to_owned()),
    };
    let mut empty = Project::new(&name);
    empty.dialect = dialect;
    project::save(path, &empty)?;
    crate::changeset::ignore_databee_dir(path)?;
    crate::changeset::ignore_dir(path, "out")?;
    Ok(InitReport {
        project: name,
        path: path.to_owned(),
    })
}

/// Model files without `project.toml` are a damaged project, not an empty directory: `init`
/// would delete them.
fn refuse_lost_manifest(path: &Path) -> Result<(), CoreError> {
    if project::has_model_files(path)? {
        return Err(CoreError::Usage(format!(
            "project.toml is missing at {}, but schema/ holds model files; restore project.toml from version control",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn require_project(path: &Path) -> Result<(), CoreError> {
    if path.join(MANIFEST_PATH).exists() {
        return Ok(());
    }
    refuse_lost_manifest(path)?;
    Err(CoreError::Usage(format!(
        "no databee project at {}; run `databee init` first",
        path.display()
    )))
}

pub(crate) fn open_existing(path: &Path) -> Result<databee_model::Loaded, CoreError> {
    require_project(path)?;
    Ok(project::open(path)?)
}

#[derive(Clone, Debug, Serialize)]
pub struct InspectReport {
    pub project: String,
    pub summary: Summary,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn inspect(path: &Path) -> Result<InspectReport, CoreError> {
    let loaded = open_existing(path)?;
    Ok(InspectReport {
        project: loaded.project.name.clone(),
        summary: Summary::of(&loaded.project),
        diagnostics: loaded.diagnostics,
    })
}

pub struct PullRequest<'a> {
    pub project_dir: &'a Path,
    /// Directory holding `connections.toml`.
    pub config_dir: &'a Path,
    pub connection: Option<&'a str>,
    pub url: Option<&'a str>,
    pub schemas: &'a [String],
}

#[derive(Clone, Debug, Serialize)]
pub struct PullReport {
    pub connection: String,
    pub summary: Summary,
    /// Objects removed because they no longer exist in the database, by kind.
    pub removed: BTreeMap<String, usize>,
    pub refs_file: String,
    pub diagnostics: Vec<Diagnostic>,
}

pub(crate) fn adapter_err(r: &Resolved, e: AdapterError) -> CoreError {
    CoreError::Adapter(match e {
        AdapterError::Connection(m) => AdapterError::Connection(r.scrub(&m)),
        AdapterError::Query(m) => AdapterError::Query(r.scrub(&m)),
    })
}

/// Locks the project for writing what was computed from `read`; refuses if the files are no
/// longer those.
fn lock_unchanged(root: &Path, read: &Files) -> Result<ProjectLock, CoreError> {
    let lock = project::lock(root)?;
    if project::open_with_files(root)?.0 != *read {
        return Err(CoreError::Usage(
            "the project changed while the database was read; run `databee pull` again".to_owned(),
        ));
    }
    Ok(lock)
}

/// Reads the database into the project; see `reconcile` for how IDs are kept.
pub async fn pull(req: PullRequest<'_>) -> Result<PullReport, CoreError> {
    pull_sampled(req, None).await
}

/// Like `pull`, with the sampling of a document database (`None` is the default: 1000
/// documents per collection, random). Other databases are read whole, so asking for a
/// sample of them is an error.
pub async fn pull_sampled(
    req: PullRequest<'_>,
    sampling: Option<Sampling>,
) -> Result<PullReport, CoreError> {
    require_project(req.project_dir)?;
    let (files, loaded) = project::open_with_files(req.project_dir)?;
    let errors: Vec<_> = loaded
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(ProjectError::Invalid(errors).into());
    }
    let resolved = connections::resolve(req.config_dir, req.connection, req.url)?;
    let existing = &loaded.project;
    if existing.dialect != resolved.dialect
        && !(existing.entities.is_empty() && existing.types.is_empty())
    {
        return Err(CoreError::Usage(format!(
            "the project has the dialect {} and holds objects; the connection is {}. Pull into a new project (`databee init --dialect {}`)",
            existing.dialect, resolved.dialect, resolved.dialect
        )));
    }

    if sampling.is_some_and(|s| s.size == 0) {
        return Err(CoreError::Usage(
            "the sample size must be at least 1".to_owned(),
        ));
    }
    if sampling.is_some() && resolved.dialect != Dialect::Mongodb {
        return Err(CoreError::Usage(format!(
            "sampling options apply to MongoDB only; the connection is {}",
            resolved.dialect
        )));
    }
    let opts = IntrospectOptions {
        namespaces: (!req.schemas.is_empty()).then(|| req.schemas.to_vec()),
    };
    let introspection = match resolved.dialect {
        Dialect::Mongodb => {
            let introspector =
                MongodbIntrospector::connect(&resolved.url, resolved.password.as_deref())
                    .await
                    .map_err(|e| adapter_err(&resolved, e))?
                    .with_sampling(sampling.unwrap_or_default());
            introspector
                .introspect(&opts)
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Postgres => {
            let introspector = PgIntrospector::connect(&resolved.url, resolved.password.as_deref())
                .await
                .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .introspect(&opts)
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Mysql => {
            let introspector =
                MysqlIntrospector::connect(&resolved.url, resolved.password.as_deref())
                    .await
                    .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .introspect(&opts)
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Sqlite => {
            let introspector = SqliteIntrospector::connect(&resolved.url)
                .await
                .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .introspect(&opts)
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Mssql => {
            let introspector =
                MssqlIntrospector::connect(&resolved.url, resolved.password.as_deref())
                    .await
                    .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .introspect(&opts)
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
    };
    let _lock = lock_unchanged(req.project_dir, &files)?;
    let refs_file = format!("snapshots/{}.refs.json", file_stem(&resolved.name));
    let refs_path = req.project_dir.join(&refs_file);
    let existing_refs: CatalogRefs = std::fs::read(&refs_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut reconciled = reconcile(
        &loaded.project,
        introspection,
        opts.namespaces.as_deref(),
        &existing_refs,
    );
    let errors: Vec<_> = reconciled
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(ProjectError::Invalid(errors).into());
    }
    reconciled.project.lint = loaded.project.lint.clone();
    project::save(req.project_dir, &reconciled.project)?;
    let mut text = serde_json::to_string_pretty(&reconciled.refs).expect("refs serialize");
    text.push('\n');
    if std::fs::read_to_string(&refs_path).map_or(true, |existing| existing != text) {
        project::write_atomic(&refs_path, &text)?;
    }

    let mut diagnostics = resolved.diagnostics.clone();
    diagnostics.extend(reconciled.diagnostics);
    Ok(PullReport {
        connection: resolved.name,
        summary: Summary::of(&reconciled.project),
        removed: reconciled
            .removed
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
        refs_file,
        diagnostics,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct DdlReport {
    pub dialect: Dialect,
    pub statements: usize,
    /// The script; empty if there are error diagnostics.
    pub sql: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// DDL for the project in the dialect of the project; needs no database.
pub fn generate_ddl(path: &Path) -> Result<DdlReport, CoreError> {
    generate_ddl_for(path, None)
}

/// DDL for the project in `dialect` (that of the project if `None`); needs no database.
/// A model of another dialect is emitted from its logical model; see `emit_ddl`.
pub fn generate_ddl_for(path: &Path, dialect: Option<Dialect>) -> Result<DdlReport, CoreError> {
    let loaded = open_existing(path)?;
    let dialect = dialect.unwrap_or(loaded.project.dialect);
    let mut diagnostics = loaded.diagnostics;
    if diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(DdlReport {
            dialect,
            statements: 0,
            sql: String::new(),
            diagnostics,
        });
    }
    Ok(match crate::ddl::emit(&loaded.project, Some(dialect)) {
        Ok(artifact) => {
            diagnostics.extend(artifact.diagnostics.iter().cloned());
            DdlReport {
                dialect,
                statements: artifact.statements.len(),
                sql: artifact.to_sql(),
                diagnostics,
            }
        }
        Err(errors) => {
            diagnostics.extend(errors);
            DdlReport {
                dialect,
                statements: 0,
                sql: String::new(),
                diagnostics,
            }
        }
    })
}

pub fn connection_list(config_dir: &Path) -> Result<Vec<ProfileInfo>, CoreError> {
    connections::list(config_dir)
}

#[derive(Clone, Debug, Serialize)]
pub struct ConnectionTest {
    pub name: String,
    pub server_version: String,
    pub diagnostics: Vec<Diagnostic>,
}

pub async fn connection_test(config_dir: &Path, name: &str) -> Result<ConnectionTest, CoreError> {
    let resolved = connections::resolve_named(config_dir, name)?;
    let server_version = match resolved.dialect {
        Dialect::Mongodb => {
            let introspector =
                MongodbIntrospector::connect(&resolved.url, resolved.password.as_deref())
                    .await
                    .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .server_version()
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Postgres => {
            let introspector = PgIntrospector::connect(&resolved.url, resolved.password.as_deref())
                .await
                .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .server_version()
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Mysql => {
            let introspector =
                MysqlIntrospector::connect(&resolved.url, resolved.password.as_deref())
                    .await
                    .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .server_version()
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Sqlite => {
            let introspector = SqliteIntrospector::connect(&resolved.url)
                .await
                .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .server_version()
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
        Dialect::Mssql => {
            let introspector =
                MssqlIntrospector::connect(&resolved.url, resolved.password.as_deref())
                    .await
                    .map_err(|e| adapter_err(&resolved, e))?;
            introspector
                .server_version()
                .await
                .map_err(|e| adapter_err(&resolved, e))?
        }
    };
    Ok(ConnectionTest {
        name: resolved.name,
        server_version,
        diagnostics: resolved.diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_refuses_to_write_over_a_project_that_changed_meanwhile() {
        let tmp = tempfile::tempdir().unwrap();
        init(tmp.path(), Some("shop")).unwrap();
        let (read, _) = project::open_with_files(tmp.path()).unwrap();
        drop(lock_unchanged(tmp.path(), &read).unwrap());

        let mut changed = Project::new("shop");
        changed.namespaces.push(databee_model::Namespace {
            id: databee_model::IdGen::next_id(&mut databee_model::SystemIdGen),
            name: "added".to_owned(),
            comment: None,
            extensions: Default::default(),
        });
        project::save(tmp.path(), &changed).unwrap();
        let Err(error) = lock_unchanged(tmp.path(), &read) else {
            panic!("expected a refusal");
        };
        assert!(
            error.to_string().contains("run `databee pull` again"),
            "{error}"
        );
    }
}
