//! Backend-neutral drawing: what to draw and where, in whole pixels on a 4 px grid.

pub use crate::metrics::Face;
use crate::theme::Token;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub fill: Option<Token>,
    pub stroke: Option<Token>,
    pub dashed: bool,
    /// Stroke width in px.
    pub width: i32,
    /// Fill at a low opacity, for highlighting a row.
    pub tint: bool,
}

impl Style {
    pub const NONE: Style = Style {
        fill: None,
        stroke: None,
        dashed: false,
        width: 1,
        tint: false,
    };

    pub fn fill(token: Token) -> Style {
        Style {
            fill: Some(token),
            ..Style::NONE
        }
    }

    pub fn stroke(token: Token) -> Style {
        Style {
            stroke: Some(token),
            ..Style::NONE
        }
    }

    pub fn filled(fill: Token, stroke: Token) -> Style {
        Style {
            fill: Some(fill),
            stroke: Some(stroke),
            ..Style::NONE
        }
    }

    pub fn dashed(mut self, dashed: bool) -> Style {
        self.dashed = dashed;
        self
    }

    pub fn width(mut self, width: i32) -> Style {
        self.width = width;
        self
    }

    pub fn tint(mut self) -> Style {
        self.tint = true;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Element {
    Rect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rx: i32,
        style: Style,
    },
    Line {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        style: Style,
    },
    Polyline {
        points: Vec<(i32, i32)>,
        style: Style,
    },
    Text {
        x: i32,
        y: i32,
        text: String,
        size: i32,
        face: Face,
        anchor: Anchor,
        fill: Token,
    },
    /// A named group: its attributes (`class`, `data-*`), an accessible title and children.
    Group {
        attrs: Vec<(&'static str, String)>,
        title: Option<String>,
        children: Vec<Element>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub width: i32,
    pub height: i32,
    pub title: String,
    pub desc: String,
    pub elements: Vec<Element>,
}
