//! Box geometry. All sizes are multiples of 4 px; box edges lie on multiples of 8 px and the
//! ports of rows on 4 px offsets, which is where the edge router has its grid lines.

use crate::Detail;
use crate::diagram::DNode;

pub(crate) const HEADER: i32 = 40;
pub(crate) const FOOT_LINE: i32 = 16;
pub(crate) const PAD: i32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
}

pub(crate) fn row_height(detail: Detail) -> i32 {
    if detail == Detail::Full { 40 } else { 24 }
}

/// Fixed per detail level, so the width of one box never moves another.
pub(crate) fn box_width(detail: Detail, overview: bool) -> i32 {
    if overview {
        return 200;
    }
    match detail {
        Detail::Keys => 256,
        Detail::Columns => 304,
        Detail::Full => 352,
    }
}

fn row_count(node: &DNode) -> i32 {
    node.rows.len() as i32 + i32::from(node.hidden > 0)
}

fn footer_height(node: &DNode) -> i32 {
    if node.footer.is_empty() {
        0
    } else {
        PAD + FOOT_LINE * node.footer.len() as i32
    }
}

pub(crate) fn box_height(node: &DNode, detail: Detail, overview: bool) -> i32 {
    if overview {
        return HEADER;
    }
    HEADER + row_count(node) * row_height(detail) + footer_height(node) + PAD
}

/// Height of the slot a box takes in the automatic layout: the body is rounded up to whole
/// groups of three rows, so adding a column rarely moves a neighbor.
pub(crate) fn slot_height(node: &DNode, detail: Detail, overview: bool) -> i32 {
    if overview {
        return HEADER;
    }
    let grain = 3 * row_height(detail);
    let body = box_height(node, detail, overview) - HEADER - PAD;
    HEADER + PAD + (body + grain - 1) / grain * grain
}

/// Vertical position of the port of a row (the header if the row is not shown).
pub(crate) fn port_y(top: i32, row: Option<usize>, detail: Detail) -> i32 {
    match row {
        Some(r) => top + HEADER + r as i32 * row_height(detail) + row_height(detail) / 2,
        None => top + HEADER / 2,
    }
}
