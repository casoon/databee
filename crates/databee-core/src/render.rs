//! Diagrams of the project (SVG, HTML) and the change set against a snapshot.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use databee_diff::{ChangeSet, Op, diff};
use databee_model::{Diagnostic, Id, Project};
use databee_render::{
    Detail, Format, Manifest, RenderOptions, Stats, Theme, View, render as render_view,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::CoreError;
use crate::check::lint_loaded;
use crate::layout::read_layout;
use crate::ops::open_existing;
use crate::project::write_atomic;
use crate::snapshot::{list_snapshots, load_snapshot};

/// Directory for generated diagrams, relative to the project.
pub const DIAGRAMS_DIR: &str = "diagrams";

#[derive(Clone, Debug)]
pub struct RenderRequest<'a> {
    pub project_dir: &'a Path,
    /// `erd`, `focus`, `diff` or `overview`.
    pub view: &'a str,
    /// Namespaces for `erd`; all if empty.
    pub schemas: &'a [String],
    /// Entity for `focus`: `name` or `namespace.name`.
    pub entity: Option<&'a str>,
    pub depth: u8,
    /// Snapshot for `diff`; the newest if `None`.
    pub from: Option<&'a str>,
    pub detail: &'a str,
    pub theme: &'a str,
    pub format: &'a str,
}

#[derive(Clone, Debug, Serialize)]
pub struct RenderReport {
    pub view: String,
    pub format: &'static str,
    /// Snapshot a diff started from.
    pub from: Option<String>,
    /// The SVG or HTML; empty if there are error diagnostics.
    pub content: String,
    pub warnings: Vec<Diagnostic>,
    pub manifest: Option<Manifest>,
    pub stats: Option<Stats>,
    pub diagnostics: Vec<Diagnostic>,
}

fn parse<T>(
    what: &str,
    value: &str,
    f: fn(&str) -> Option<T>,
    allowed: &str,
) -> Result<T, CoreError> {
    f(value).ok_or_else(|| CoreError::Usage(format!("unknown {what} `{value}`; use {allowed}")))
}

fn tokens(dir: &Path) -> Result<BTreeMap<String, String>, CoreError> {
    let Ok(text) = std::fs::read_to_string(dir.join(databee_model::MANIFEST_PATH)) else {
        return Ok(BTreeMap::new());
    };
    let value: toml::Table = text
        .parse()
        .map_err(|e| CoreError::Config(format!("invalid project.toml: {e}")))?;
    Ok(value
        .get("render")
        .and_then(|r| r.get("tokens"))
        .and_then(toml::Value::as_table)
        .map(|t| {
            t.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default())
}

fn find_entity(project: &Project, name: &str) -> Id {
    let namespace = |e: &databee_model::Entity| {
        project
            .namespaces
            .iter()
            .find(|n| n.id == e.namespace)
            .map(|n| n.name.as_str())
    };
    project
        .entities
        .iter()
        .find(|e| e.name == name || namespace(e).is_some_and(|n| format!("{n}.{}", e.name) == name))
        .map(|e| e.id)
        .unwrap_or_else(|| {
            "00000000000000000000000000"
                .parse()
                .expect("the nil id parses")
        })
}

/// Renders a view of the project. Positions from `diagrams/layout.json` and token
/// overrides from `[render.tokens]` in `project.toml` apply.
pub fn render(req: &RenderRequest) -> Result<RenderReport, CoreError> {
    let detail = parse(
        "detail",
        req.detail,
        Detail::from_name,
        "keys, columns or full",
    )?;
    let theme = parse("theme", req.theme, Theme::from_name, "light, dark or print")?;
    let format = parse("format", req.format, Format::from_name, "svg or html")?;
    let loaded = open_existing(req.project_dir)?;
    let mut report = RenderReport {
        view: req.view.to_owned(),
        format: format.name(),
        from: None,
        content: String::new(),
        warnings: Vec::new(),
        manifest: None,
        stats: None,
        diagnostics: loaded.diagnostics.clone(),
    };
    if loaded.diagnostics.iter().any(Diagnostic::is_error) {
        return Ok(report);
    }
    let project = &loaded.project;
    let view = match req.view {
        "erd" => View::Erd {
            namespaces: (!req.schemas.is_empty()).then(|| req.schemas.to_vec()),
        },
        "overview" => View::Overview,
        "focus" => {
            let name = req.entity.ok_or_else(|| {
                CoreError::Usage("the focus view needs an entity (--entity <name>)".to_owned())
            })?;
            View::Focus {
                entity: find_entity(project, name),
                depth: req.depth,
            }
        }
        "diff" => {
            let name = match req.from {
                Some(n) => n.to_owned(),
                None => list_snapshots(req.project_dir)?.pop().ok_or_else(|| {
                    CoreError::Usage(
                        "no snapshot to compare with; create one with `databee snapshot`"
                            .to_owned(),
                    )
                })?,
            };
            let old = load_snapshot(req.project_dir, &name)?;
            if old.diagnostics.iter().any(Diagnostic::is_error) {
                report.diagnostics.extend(old.diagnostics);
                return Ok(report);
            }
            report.from = Some(name);
            View::Diff {
                changes: diff(&old.project, project),
                old: Box::new(old.project),
            }
        }
        other => {
            return Err(CoreError::Usage(format!(
                "unknown view `{other}`; use erd, focus, diff or overview"
            )));
        }
    };
    let mut opts = RenderOptions::new(view);
    opts.detail = detail;
    opts.theme = theme;
    opts.format = format;
    opts.tokens = tokens(req.project_dir)?;
    if let Some(layout) = read_layout(req.project_dir)? {
        opts.positions = layout
            .entities
            .iter()
            .map(|(id, p)| (*id, (p.x, p.y)))
            .collect();
    }
    opts.findings = loaded.diagnostics;
    opts.findings.extend(lint_loaded(project));
    let rendered = render_view(project, &opts);
    report.content = rendered.svg_or_html;
    report.warnings = rendered.warnings;
    report.manifest = Some(rendered.manifest);
    report.stats = Some(rendered.stats);
    Ok(report)
}

/// `diagrams/<view>.<svg|html>`
pub fn default_diagram_path(view: &str, format: &str) -> PathBuf {
    Path::new(DIAGRAMS_DIR).join(format!("{view}.{format}"))
}

/// Writes a diagram to `target` (any path the caller chose); returns the size in bytes.
pub fn write_diagram(target: &Path, content: &str) -> Result<usize, CoreError> {
    write_atomic(target, content)?;
    Ok(content.len())
}

/// Writes a diagram below `<project>/diagrams/`. `relative` is a path inside that directory;
/// anything that would land elsewhere (absolute paths, `..`, links out of the project) is
/// rejected. Returns the path written and its size.
pub fn write_diagram_confined(
    project_dir: &Path,
    relative: &Path,
    content: &str,
) -> Result<(PathBuf, usize), CoreError> {
    write_confined(project_dir, DIAGRAMS_DIR, relative, content)
}

/// Writes `content` to `<project>/<root>/<relative>` and rejects every path that would land
/// elsewhere.
pub(crate) fn write_confined(
    project_dir: &Path,
    root_name: &str,
    relative: &Path,
    content: &str,
) -> Result<(PathBuf, usize), CoreError> {
    let target = confined_target(project_dir, root_name, relative)?;
    write_atomic(&target, content)?;
    Ok((target, content.len()))
}

/// The path `<project>/<root>/<relative>` for a file about to be written, after the
/// directories exist and are known to lie inside `<project>/<root>`. Rejects every path
/// that would land elsewhere (absolute paths, `..`, links out of the project).
pub(crate) fn confined_target(
    project_dir: &Path,
    root_name: &str,
    relative: &Path,
) -> Result<PathBuf, CoreError> {
    let reject = || {
        CoreError::Usage(format!(
            "`{}` is outside {root_name}/ of the project; output is only written there",
            relative.display()
        ))
    };
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(reject());
    }
    let root = project_dir
        .canonicalize()
        .map_err(|e| CoreError::Usage(format!("cannot read {}: {e}", project_dir.display())))?;
    let dir = root.join(root_name);
    let target = dir.join(relative);
    let parent = target.parent().expect("the target has a parent");
    // Links may lead out: look at where the directories that exist really are before
    // creating any below them, and again once they are there.
    let inside = |path: &Path| -> Result<bool, CoreError> {
        let Ok(real_dir) = dir.canonicalize() else {
            // `<root>/<root_name>` does not exist yet: it is created below the project.
            return Ok(path.starts_with(&root));
        };
        Ok(real_dir.starts_with(&root) && path.starts_with(&real_dir))
    };
    let existing = parent
        .ancestors()
        .find(|a| a.exists())
        .expect("the project directory exists");
    let real_existing = existing.canonicalize().map_err(|_| reject())?;
    if !inside(&real_existing)? {
        return Err(reject());
    }
    std::fs::create_dir_all(parent)
        .map_err(|e| CoreError::Usage(format!("cannot create {}: {e}", parent.display())))?;
    let real_parent = parent.canonicalize().map_err(|_| reject())?;
    if !inside(&real_parent)? {
        return Err(reject());
    }
    if target
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(reject());
    }
    Ok(target)
}

#[derive(Clone, Debug, Serialize)]
pub struct DiffReport {
    pub from: String,
    pub changes: Vec<Value>,
    pub diagnostics: Vec<Diagnostic>,
}

fn change_json(c: &databee_diff::Change) -> Value {
    let mut v = json!({
        "object": c.object.to_string(),
        "kind": format!("{:?}", c.kind).to_lowercase(),
    });
    let m = v.as_object_mut().expect("object");
    match &c.op {
        Op::Add => {
            m.insert("op".into(), json!("add"));
        }
        Op::Remove => {
            m.insert("op".into(), json!("remove"));
        }
        Op::Rename { from, to } => {
            m.insert("op".into(), json!("rename"));
            m.insert("from".into(), json!(from));
            m.insert("to".into(), json!(to));
        }
        Op::Modify { path, old, new } => {
            m.insert("op".into(), json!("modify"));
            m.insert("path".into(), json!(path));
            m.insert("old".into(), json!(old));
            m.insert("new".into(), json!(new));
        }
        Op::PossibleRename {
            removed,
            added,
            score,
        } => {
            m.insert("op".into(), json!("possible_rename"));
            m.insert("removed".into(), json!(removed.to_string()));
            m.insert("added".into(), json!(added.to_string()));
            m.insert("score".into(), json!(score));
        }
    }
    v
}

/// The change set from a snapshot (the newest if `from` is `None`) to the current model.
pub fn diff_since_snapshot(
    project_dir: &Path,
    from: Option<&str>,
) -> Result<DiffReport, CoreError> {
    let current = open_existing(project_dir)?;
    let name = match from {
        Some(n) => n.to_owned(),
        None => list_snapshots(project_dir)?.pop().ok_or_else(|| {
            CoreError::Usage(
                "no snapshot to compare with; create one with `databee snapshot`".to_owned(),
            )
        })?,
    };
    let old = load_snapshot(project_dir, &name)?;
    let mut diagnostics = current.diagnostics.clone();
    diagnostics.extend(old.diagnostics.clone());
    let changes: ChangeSet = if diagnostics.iter().any(Diagnostic::is_error) {
        ChangeSet::default()
    } else {
        diff(&old.project, &current.project)
    };
    Ok(DiffReport {
        from: name,
        changes: changes.iter().map(change_json).collect(),
        diagnostics,
    })
}
