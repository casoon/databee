//! Deterministic schema renderer: model, view, layout, scene, SVG or HTML.
//! Pure: no I/O, no database; the same input yields the same bytes.

mod diagram;
mod draw;
mod geom;
mod html;
mod layout;
mod metrics;
pub mod scene;
mod select;
mod svg;
pub mod theme;

use std::collections::BTreeMap;

use databee_diff::ChangeSet;
use databee_model::{Diagnostic, Id, Project, Severity, to_files};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub use layout::{RouteBox, RouteEdge, RouteLine, route_edges};
pub use select::{field_type_texts, fk_cardinalities};
pub use theme::{Palette, Theme, Token};

/// Text was cut to fit.
pub const RULE_TRUNCATED: &str = "DB-RND-001";
/// The view is too large for a readable diagram.
pub const RULE_TOO_LARGE: &str = "DB-RND-002";
/// `Focus` names an entity the model does not contain.
pub const RULE_UNKNOWN_ENTITY: &str = "DB-RND-003";
/// An edge could not be routed around the boxes.
pub const RULE_UNROUTED: &str = "DB-RND-004";
/// A `[render.tokens]` override was ignored.
pub const RULE_TOKEN: &str = "DB-RND-005";

/// From this many entities on, `Erd` and `Diff` are too large to read.
pub const LARGE_VIEW: usize = 150;

#[derive(Clone, Debug)]
pub enum View {
    /// The whole model, or only the entities of the given namespaces.
    Erd { namespaces: Option<Vec<String>> },
    /// One entity and its neighbors over foreign keys up to `depth`.
    Focus { entity: Id, depth: u8 },
    /// The whole model with the changes since `old` marked; `changes` is `diff(old, project)`.
    Diff {
        changes: ChangeSet,
        old: Box<Project>,
    },
    /// Entity names and relationships only.
    Overview,
}

impl View {
    pub fn name(&self) -> &'static str {
        match self {
            View::Erd { .. } => "erd",
            View::Focus { .. } => "focus",
            View::Diff { .. } => "diff",
            View::Overview => "overview",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Detail {
    /// Primary and foreign key columns only.
    Keys,
    /// All columns with their types.
    #[default]
    Columns,
    /// Columns with nullability and defaults, indexes in a footer.
    Full,
}

impl Detail {
    pub fn name(self) -> &'static str {
        match self {
            Detail::Keys => "keys",
            Detail::Columns => "columns",
            Detail::Full => "full",
        }
    }

    pub fn from_name(name: &str) -> Option<Detail> {
        [Detail::Keys, Detail::Columns, Detail::Full]
            .into_iter()
            .find(|d| d.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Orientation {
    /// Parents on the left, children to the right.
    #[default]
    Landscape,
    /// Parents on top, children below.
    Portrait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Format {
    #[default]
    Svg,
    /// A page with the diagram, a text description, tables and the findings.
    Html,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Svg => "svg",
            Format::Html => "html",
        }
    }

    pub fn from_name(name: &str) -> Option<Format> {
        [Format::Svg, Format::Html]
            .into_iter()
            .find(|f| f.name() == name)
    }
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub view: View,
    pub detail: Detail,
    pub theme: Theme,
    pub format: Format,
    pub orientation: Orientation,
    /// Positions of entities (top left corner), e.g. from `diagrams/layout.json`; they take
    /// precedence over the automatic layout.
    pub positions: BTreeMap<Id, (f64, f64)>,
    /// Overrides of design tokens, by token name (`[render.tokens]` in `project.toml`).
    pub tokens: BTreeMap<String, String>,
    /// Findings of `validate` and `lint` to show as badges and in the table.
    pub findings: Vec<Diagnostic>,
}

impl RenderOptions {
    pub fn new(view: View) -> Self {
        RenderOptions {
            view,
            detail: Detail::default(),
            theme: Theme::default(),
            format: Format::default(),
            orientation: Orientation::default(),
            positions: BTreeMap::new(),
            tokens: BTreeMap::new(),
            findings: Vec::new(),
        }
    }
}

/// Hashes of input and output, so a diagram can be traced to what it shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Manifest {
    pub input_hash: String,
    pub output_hash: String,
    pub databee_version: String,
    pub view: String,
    pub theme: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stats {
    pub entities: usize,
    pub relationships: usize,
    /// Crossings between the routed edges.
    pub crossings: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rendered {
    pub svg_or_html: String,
    pub warnings: Vec<Diagnostic>,
    pub manifest: Manifest,
    pub stats: Stats,
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The canonical text of a project: its file set, or its debug form if it has no valid file set.
fn canonical(project: &Project) -> String {
    match to_files(project) {
        Ok(files) => files
            .iter()
            .map(|(p, c)| format!("{}\n{}\n", p.as_str(), c))
            .collect(),
        Err(_) => format!("{project:?}"),
    }
}

fn input_hash(project: &Project, opts: &RenderOptions) -> String {
    let mut text = canonical(project);
    text.push_str(&format!(
        "\n--\nview={} detail={} theme={} format={} orientation={:?}\n",
        opts.view.name(),
        opts.detail.name(),
        opts.theme.name(),
        opts.format.name(),
        opts.orientation
    ));
    if let View::Diff { changes, old } = &opts.view {
        text.push_str(&canonical(old));
        text.push_str(&format!("{changes:?}\n"));
    }
    if let View::Erd { namespaces } = &opts.view {
        text.push_str(&format!("{namespaces:?}\n"));
    }
    if let View::Focus { entity, depth } = &opts.view {
        text.push_str(&format!("{entity} {depth}\n"));
    }
    text.push_str(&format!("{:?}\n{:?}\n", opts.positions, opts.tokens));
    text.push_str(&serde_json::to_string(&opts.findings).expect("diagnostics serialize"));
    sha256_hex(text.as_bytes())
}

/// Position and size of an entity box in diagram units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BoxRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Box geometry of the whole-model ERD without drawing it. Entities in `positions` keep
/// their (grid-snapped) position, all others get the automatic layout beside them.
/// Unless `detail` is `Keys`, a box has room for one row per nested field as well: Studio
/// lists them, the rendered diagrams do not.
pub fn layout_boxes(
    project: &Project,
    detail: Detail,
    orientation: Orientation,
    positions: &BTreeMap<Id, (f64, f64)>,
) -> BTreeMap<Id, BoxRect> {
    let (mut diagram, _) = select::build(project, &View::Erd { namespaces: None }, detail, &[]);
    if detail != Detail::Keys {
        for node in &mut diagram.nodes {
            let nested = project
                .entities
                .iter()
                .find(|e| e.id == node.id)
                .map_or(0, |e| nested_fields(&e.fields));
            // Only the number of rows counts for the placement.
            if let Some(row) = node.rows.last().cloned() {
                node.rows.extend(std::iter::repeat_n(row, nested));
            }
        }
    }
    let params = layout::Params {
        detail,
        orientation,
        positions,
    };
    let placement = layout::place(&diagram, &params);
    diagram
        .nodes
        .iter()
        .zip(&placement.boxes)
        .map(|(n, r)| {
            (
                n.id,
                BoxRect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                },
            )
        })
        .collect()
}

fn nested_fields(fields: &[databee_model::Field]) -> usize {
    fields
        .iter()
        .map(|f| f.children.len() + nested_fields(&f.children))
        .sum()
}

/// Renders the view of `project`.
pub fn render(project: &Project, opts: &RenderOptions) -> Rendered {
    let (diagram, mut warnings) = select::build(project, &opts.view, opts.detail, &opts.findings);
    let (palette, token_warnings) = theme::resolve(opts.theme, &opts.tokens);
    warnings.extend(token_warnings);
    if diagram.nodes.len() > LARGE_VIEW && !matches!(opts.view, View::Overview) {
        warnings.push(Diagnostic::new(
            RULE_TOO_LARGE,
            Severity::Warning,
            format!(
                "the view has {} and is hard to read; use the overview, or a focus view of one entity",
                databee_model::counted(diagram.nodes.len(), "entity", "entities")
            ),
        ));
    }
    let params = layout::Params {
        detail: opts.detail,
        orientation: opts.orientation,
        positions: &opts.positions,
    };
    let placement = layout::place(&diagram, &params);
    let (routes, crossings) = layout::route(&diagram, &placement, &params);
    for (e, r) in diagram.edges.iter().zip(&routes) {
        if !r.ok {
            warnings.push(Diagnostic::new(
                RULE_UNROUTED,
                Severity::Warning,
                format!("no way around the boxes was found for the relationship {}; it is drawn straight", e.text),
            ));
        }
    }
    let scene = draw::scene(&diagram, &placement, &routes, opts.detail, &mut warnings);
    let output = match opts.format {
        Format::Svg => svg::write_svg(&scene, &palette, opts.theme, svg::Mode::Standalone),
        Format::Html => html::write_html(&diagram, &scene, &palette, opts.theme),
    };
    Rendered {
        manifest: Manifest {
            input_hash: input_hash(project, opts),
            output_hash: sha256_hex(output.as_bytes()),
            databee_version: env!("CARGO_PKG_VERSION").to_owned(),
            view: opts.view.name().to_owned(),
            theme: opts.theme.name().to_owned(),
        },
        stats: Stats {
            entities: diagram.nodes.len(),
            relationships: diagram.edges.len(),
            crossings,
        },
        svg_or_html: output,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
