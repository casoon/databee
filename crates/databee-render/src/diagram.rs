//! The diagram as data: what a view selected, before any geometry exists.

use databee_model::Id;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Same,
    Added,
    Removed,
    Changed,
    Renamed,
    PossibleRename,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Same => "",
            State::Added => "added",
            State::Removed => "removed",
            State::Changed => "changed",
            State::Renamed => "renamed",
            State::PossibleRename => "possible rename",
        }
    }
}

/// Cardinality of one end of a relationship.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Card {
    One,
    ZeroOne,
    ZeroMany,
}

impl Card {
    pub fn label(self) -> &'static str {
        match self {
            Card::One => "1",
            Card::ZeroOne => "0..1",
            Card::ZeroMany => "0..n",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    pub pk: bool,
    pub fk: bool,
    pub uk: bool,
    pub ix: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub id: Id,
    pub name: String,
    pub ty: String,
    pub marks: Marks,
    pub nullable: bool,
    pub default: Option<String>,
    pub state: State,
    /// Old name of a renamed column, or the change of a modified one.
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct FooterLine {
    pub text: String,
    pub state: State,
}

#[derive(Clone, Debug)]
pub(crate) struct DNode {
    pub id: Id,
    pub name: String,
    pub group: usize,
    pub kind: &'static str,
    pub rows: Vec<Row>,
    /// Columns left out of a `Keys` box.
    pub hidden: usize,
    pub footer: Vec<FooterLine>,
    pub state: State,
    pub note: Option<String>,
    /// Findings per severity: error, warning, info.
    pub findings: [usize; 3],
    pub columns: usize,
    pub primary_key: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct DEdge {
    pub id: Id,
    pub name: String,
    pub child: usize,
    pub parent: usize,
    /// Row of the first foreign key column in the child box.
    pub child_row: Option<usize>,
    pub parent_row: Option<usize>,
    pub child_card: Card,
    pub parent_card: Card,
    pub state: State,
    /// `order.customer_id -> customer.id`
    pub text: String,
    /// Found in data, not a constraint: drawn dashed and labeled.
    pub inferred: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FindingLine {
    pub rule: String,
    pub severity: &'static str,
    pub entity: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Diagram {
    pub title: String,
    pub nodes: Vec<DNode>,
    pub edges: Vec<DEdge>,
    /// Frame names, sorted; frames are drawn from two groups on.
    pub groups: Vec<String>,
    pub changes: Vec<String>,
    pub findings: Vec<FindingLine>,
    /// Index of the focused node.
    pub focus: Option<usize>,
    pub overview: bool,
    pub diff: bool,
}
