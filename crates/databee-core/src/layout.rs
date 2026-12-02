//! `diagrams/layout.json`: read, save and clean up. The layout is not part of the
//! schema, so saving a project never touches it.

use std::collections::BTreeSet;
use std::path::Path;

use databee_model::{Diagnostic, Project, Severity};
use databee_viz::Layout;

use crate::CoreError;
use crate::ops::open_existing;
use crate::project::write_atomic;

pub const LAYOUT_PATH: &str = "diagrams/layout.json";

pub const STALE_RULE: &str = "DB-LAY-001";

/// Reads the layout; `None` if the project has none yet.
pub fn read_layout(dir: &Path) -> Result<Option<Layout>, CoreError> {
    let path = dir.join(LAYOUT_PATH);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CoreError::Usage(format!("cannot read {LAYOUT_PATH}: {e}"))),
    };
    Layout::parse(&text)
        .map(Some)
        .map_err(|e| CoreError::Usage(format!("{LAYOUT_PATH}: {e}")))
}

/// Writes the layout without entries for entities that no longer exist, one info
/// diagnostic per removed ID. An unchanged file is left alone.
pub fn save_layout(
    dir: &Path,
    layout: &Layout,
    project: &Project,
) -> Result<Vec<Diagnostic>, CoreError> {
    let known: BTreeSet<_> = project.entities.iter().map(|e| e.id).collect();
    let mut layout = layout.clone();
    let diagnostics = layout
        .retain_known(&known)
        .into_iter()
        .map(|id| {
            Diagnostic::new(
                STALE_RULE,
                Severity::Info,
                format!("removed layout entry for unknown entity {id}"),
            )
            .with_file(LAYOUT_PATH)
        })
        .collect();
    let text = layout.render();
    let target = dir.join(LAYOUT_PATH);
    if std::fs::read_to_string(&target).map_or(true, |existing| existing != text) {
        write_atomic(&target, &text)?;
    }
    Ok(diagnostics)
}

/// Removes layout entries of deleted entities; writes only if something was removed.
pub fn prune_layout(dir: &Path) -> Result<Vec<Diagnostic>, CoreError> {
    let loaded = open_existing(dir)?;
    let Some(layout) = read_layout(dir)? else {
        return Ok(vec![]);
    };
    let known: BTreeSet<_> = loaded.project.entities.iter().map(|e| e.id).collect();
    if layout.clone().retain_known(&known).is_empty() {
        return Ok(vec![]);
    }
    save_layout(dir, &layout, &loaded.project)
}

/// One entity box of the automatic layout.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct BoxPosition {
    pub id: databee_model::Id,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Box positions for all entities: `diagrams/layout.json` has priority, entities without an
/// entry are placed automatically beside them. Nothing is written.
pub fn auto_layout(dir: &Path) -> Result<Vec<BoxPosition>, CoreError> {
    let loaded = open_existing(dir)?;
    let positions = read_layout(dir)?
        .map(|l| l.entities.iter().map(|(id, p)| (*id, (p.x, p.y))).collect())
        .unwrap_or_default();
    Ok(databee_render::layout_boxes(
        &loaded.project,
        databee_render::Detail::Columns,
        databee_render::Orientation::Landscape,
        &positions,
    )
    .into_iter()
    .map(|(id, b)| BoxPosition {
        id,
        x: b.x,
        y: b.y,
        w: b.w,
        h: b.h,
    })
    .collect())
}

/// Merges entity positions into `diagrams/layout.json` (groups are kept) and saves it.
pub fn set_positions(
    dir: &Path,
    positions: &std::collections::BTreeMap<databee_model::Id, databee_viz::Position>,
) -> Result<Vec<Diagnostic>, CoreError> {
    let loaded = open_existing(dir)?;
    let mut layout = read_layout(dir)?.unwrap_or_default();
    layout
        .entities
        .extend(positions.iter().map(|(k, v)| (*k, *v)));
    save_layout(dir, &layout, &loaded.project)
}
