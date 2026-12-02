//! Diagram, placement and routes to a scene.

use databee_model::{Diagnostic, Severity, counted};

use crate::diagram::{Card, DEdge, DNode, Diagram, Marks, Row, State};
use crate::geom::{FOOT_LINE, HEADER, Rect, row_height};
use crate::layout::{Placement, Routed};
use crate::metrics::{Face, SIZE_BODY, SIZE_SMALL, SIZE_TINY, SIZE_TITLE, fit, width};
use crate::scene::{Anchor, Element, Scene, Style};
use crate::theme::Token;
use crate::{Detail, RULE_TRUNCATED};

/// Space around the boxes; edges stay within `layout::GRID_MARGIN` of them.
const MARGIN: i32 = 56;
const LEGEND_HEIGHT: i32 = 40;
const CHIP: i32 = 18;

fn state_token(s: State) -> Option<Token> {
    match s {
        State::Same => None,
        State::Added => Some(Token::Added),
        State::Removed => Some(Token::Removed),
        State::Changed | State::Renamed => Some(Token::Changed),
        State::PossibleRename => Some(Token::Warning),
    }
}

fn state_tag(s: State) -> &'static str {
    match s {
        State::Same => "",
        State::Added => "NEW",
        State::Removed => "REMOVED",
        State::Changed => "CHANGED",
        State::Renamed => "RENAMED",
        State::PossibleRename => "RENAMED?",
    }
}

fn state_glyph(s: State) -> &'static str {
    match s {
        State::Same => "",
        State::Added => "+",
        State::Removed => "\u{2212}",
        State::Changed => "~",
        State::Renamed => "\u{2192}",
        State::PossibleRename => "?",
    }
}

fn text(x: i32, y: i32, s: &str, size: i32, face: Face, anchor: Anchor, fill: Token) -> Element {
    Element::Text {
        x,
        y,
        text: s.to_owned(),
        size,
        face,
        anchor,
        fill,
    }
}

struct Ctx<'a> {
    detail: Detail,
    warnings: &'a mut Vec<Diagnostic>,
}

impl Ctx<'_> {
    /// Text cut to `max` px; a cut is reported once per text.
    fn fit(&mut self, node: &DNode, s: &str, max: i32, size: i32, face: Face) -> String {
        let (out, cut) = fit(s, max, size, face);
        if cut {
            self.warnings.push(
                Diagnostic::new(
                    RULE_TRUNCATED,
                    Severity::Warning,
                    format!("text `{s}` was cut to fit its box in `{}`", node.name),
                )
                .with_target(node.id),
            );
        }
        out
    }
}

fn used_chips(node: &DNode) -> [bool; 4] {
    let mut used = [false; 4];
    for r in &node.rows {
        let Marks { pk, fk, uk, ix } = r.marks;
        for (slot, on) in [pk, fk, uk, ix].into_iter().enumerate() {
            used[slot] |= on;
        }
    }
    used
}

#[allow(clippy::too_many_arguments)]
fn draw_row(
    cx: &mut Ctx,
    node: &DNode,
    row: &Row,
    r: Rect,
    top: i32,
    name_x: i32,
    chips: &[Option<i32>; 4],
    diff: bool,
) -> Vec<Element> {
    let rh = row_height(cx.detail);
    let mut out = Vec::new();
    if let Some(t) = state_token(row.state) {
        out.push(Element::Rect {
            x: r.x + 1,
            y: top,
            w: r.w - 2,
            h: rh,
            rx: 0,
            style: Style::fill(t).tint(),
        });
    }
    let base = top + 16;
    for (slot, (label, token, on)) in [
        ("PK", Token::Pk, row.marks.pk),
        ("FK", Token::Fk, row.marks.fk),
        ("UK", Token::Accent, row.marks.uk),
        ("IX", Token::Muted, row.marks.ix),
    ]
    .into_iter()
    .enumerate()
    {
        if let (true, Some(x)) = (on, chips[slot]) {
            out.push(text(
                x,
                base - 1,
                label,
                SIZE_TINY,
                Face::SansBold,
                Anchor::Start,
                token,
            ));
        }
    }
    let right = r.right() - 12 - if diff { 16 } else { 0 };
    let avail = right - name_x;
    let ty_budget = (avail * 45 / 100).max(48);
    let ty_text = cx.fit(node, &row.ty, ty_budget, SIZE_SMALL, Face::Mono);
    let ty_w = width(&ty_text, SIZE_SMALL, Face::Mono);
    let mut label = row.name.clone();
    if let (State::Renamed, Some(note)) = (row.state, &row.note) {
        label = format!("{label} ({note})");
    }
    let name_text = cx.fit(node, &label, avail - ty_w - 12, SIZE_BODY, Face::Sans);
    let color = if row.state == State::Removed {
        Token::Removed
    } else {
        Token::Text
    };
    out.push(text(
        name_x,
        base,
        &name_text,
        SIZE_BODY,
        Face::Sans,
        Anchor::Start,
        color,
    ));
    if row.state == State::Removed {
        let w = width(&name_text, SIZE_BODY, Face::Sans);
        out.push(Element::Line {
            x1: name_x,
            y1: base - 4,
            x2: name_x + w,
            y2: base - 4,
            style: Style::stroke(Token::Removed),
        });
    }
    out.push(text(
        right,
        base,
        &ty_text,
        SIZE_SMALL,
        Face::Mono,
        Anchor::End,
        Token::Muted,
    ));
    if diff && let Some(t) = state_token(row.state) {
        out.push(text(
            r.right() - 12,
            base,
            state_glyph(row.state),
            SIZE_BODY,
            Face::SansBold,
            Anchor::End,
            t,
        ));
    }
    if cx.detail == Detail::Full {
        let mut parts = vec![if row.nullable { "null" } else { "not null" }.to_owned()];
        if let Some(d) = &row.default {
            parts.push(format!("default {d}"));
        }
        let line = cx.fit(
            node,
            &parts.join(" \u{b7} "),
            right - name_x,
            SIZE_SMALL,
            Face::Sans,
        );
        out.push(text(
            name_x,
            base + 16,
            &line,
            SIZE_SMALL,
            Face::Sans,
            Anchor::Start,
            Token::Muted,
        ));
    }
    out
}

fn draw_node(cx: &mut Ctx, node: &DNode, r: Rect, focus: bool, diff: bool) -> Element {
    let rh = row_height(cx.detail);
    let state_t = state_token(node.state);
    let border = if node.state == State::Removed {
        Style::filled(Token::Node, Token::Removed).dashed(true)
    } else {
        Style::filled(Token::Node, Token::Line)
    };
    let mut ch = vec![Element::Rect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
        rx: 4,
        style: border,
    }];
    ch.push(Element::Rect {
        x: r.x + 1,
        y: r.y + 1,
        w: r.w - 2,
        h: HEADER - 1,
        rx: 3,
        style: Style::fill(Token::NodeHead),
    });
    if r.h > HEADER {
        ch.push(Element::Rect {
            x: r.x + 1,
            y: r.y + HEADER / 2,
            w: r.w - 2,
            h: HEADER / 2,
            rx: 0,
            style: Style::fill(Token::NodeHead),
        });
    }
    if r.h > HEADER {
        ch.push(Element::Line {
            x1: r.x,
            y1: r.y + HEADER,
            x2: r.right(),
            y2: r.y + HEADER,
            style: Style::stroke(Token::Line),
        });
    }

    // Header: name on the left; state tag and finding badges on the right.
    let mut right = r.right() - 12;
    if !state_tag(node.state).is_empty() {
        let tag = state_tag(node.state);
        let w = width(tag, SIZE_TINY, Face::SansBold);
        ch.push(text(
            right,
            r.y + 24,
            tag,
            SIZE_TINY,
            Face::SansBold,
            Anchor::End,
            state_t.unwrap_or(Token::Muted),
        ));
        right -= w + 8;
    }
    for (count, letter, token) in [
        (node.findings[0], 'E', Token::Error),
        (node.findings[1], 'W', Token::Warning),
        (node.findings[2], 'I', Token::Accent),
    ] {
        if count > 0 {
            let badge = format!("{letter}{count}");
            let w = width(&badge, SIZE_TINY, Face::SansBold);
            ch.push(text(
                right,
                r.y + 24,
                &badge,
                SIZE_TINY,
                Face::SansBold,
                Anchor::End,
                token,
            ));
            right -= w + 6;
        }
    }
    let name = cx.fit(
        node,
        &node.name,
        right - (r.x + 12) - 8,
        SIZE_TITLE,
        Face::SansBold,
    );
    ch.push(text(
        r.x + 12,
        r.y + 25,
        &name,
        SIZE_TITLE,
        Face::SansBold,
        Anchor::Start,
        if node.state == State::Removed {
            Token::Removed
        } else {
            Token::Text
        },
    ));

    if let (State::Renamed, Some(note)) = (node.state, &node.note) {
        let sub = cx.fit(node, note, r.w - 24, SIZE_TINY, Face::Sans);
        ch.push(text(
            r.x + 12,
            r.y + HEADER - 4,
            &sub,
            SIZE_TINY,
            Face::Sans,
            Anchor::Start,
            Token::Muted,
        ));
    }

    // Rows.
    let used = used_chips(node);
    let mut chips: [Option<i32>; 4] = [None; 4];
    let mut x = r.x + 12;
    for (slot, on) in used.into_iter().enumerate() {
        if on {
            chips[slot] = Some(x);
            x += CHIP;
        }
    }
    let name_x = if used.iter().any(|u| *u) { x + 4 } else { x };
    for (i, row) in node.rows.iter().enumerate() {
        let top = r.y + HEADER + i as i32 * rh;
        let elements = draw_row(cx, node, row, r, top, name_x, &chips, diff);
        let mut attrs = vec![
            ("class", "column".to_owned()),
            ("data-id", row.id.to_string()),
        ];
        if row.state != State::Same {
            attrs.push(("data-change", row.state.label().to_owned()));
        }
        let mut title = format!("column {}: {}", row.name, row.ty);
        if row.state != State::Same {
            title.push_str(&format!(" ({})", row.state.label()));
        }
        if let Some(n) = &row.note {
            title.push_str(&format!(", {n}"));
        }
        ch.push(Element::Group {
            attrs,
            title: Some(title),
            children: elements,
        });
    }
    if node.hidden > 0 {
        let top = r.y + HEADER + node.rows.len() as i32 * rh;
        ch.push(text(
            name_x,
            top + 16,
            &format!(
                "+ {} more {}",
                node.hidden,
                if node.hidden == 1 {
                    "column"
                } else {
                    "columns"
                }
            ),
            SIZE_SMALL,
            Face::Sans,
            Anchor::Start,
            Token::Muted,
        ));
    }
    if !node.footer.is_empty() {
        let rows = node.rows.len() as i32 + i32::from(node.hidden > 0);
        let top = r.y + HEADER + rows * rh;
        ch.push(Element::Line {
            x1: r.x + 8,
            y1: top + 2,
            x2: r.right() - 8,
            y2: top + 2,
            style: Style::stroke(Token::Line),
        });
        for (i, line) in node.footer.iter().enumerate() {
            let t = cx.fit(node, &line.text, r.w - 24, SIZE_SMALL, Face::Mono);
            ch.push(text(
                r.x + 12,
                top + 8 + i as i32 * FOOT_LINE + 12,
                &t,
                SIZE_SMALL,
                Face::Mono,
                Anchor::Start,
                state_token(line.state).unwrap_or(Token::Muted),
            ));
        }
    }

    // State and focus outlines on top.
    if let Some(t) = state_t.filter(|_| node.state != State::Removed) {
        ch.push(Element::Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            rx: 4,
            style: Style::stroke(t).width(2),
        });
    } else if focus {
        ch.push(Element::Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            rx: 4,
            style: Style::stroke(Token::Accent).width(2),
        });
    }

    let mut attrs = vec![
        ("class", "entity".to_owned()),
        ("data-id", node.id.to_string()),
        ("data-name", node.name.clone()),
    ];
    if node.state != State::Same {
        attrs.push(("data-change", node.state.label().to_owned()));
    }
    let mut title = format!(
        "{} {}: {}",
        node.kind,
        node.name,
        counted(node.columns, "column", "columns")
    );
    if !node.primary_key.is_empty() {
        title.push_str(&format!(", primary key {}", node.primary_key.join(", ")));
    }
    match &node.note {
        Some(n) => title.push_str(&format!(" ({n})")),
        None if node.state != State::Same => {
            title.push_str(&format!(" ({})", node.state.label()));
        }
        None => {}
    }
    Element::Group {
        attrs,
        title: Some(title),
        children: ch,
    }
}

/// Cardinality symbol at a box side: `dx` is -1 for the left side of a box (outwards is left).
fn marker(p: (i32, i32), dx: i32, card: Card, style: Style) -> Vec<Element> {
    let (px, py) = p;
    let bar = |d: i32| Element::Line {
        x1: px + dx * d,
        y1: py - 5,
        x2: px + dx * d,
        y2: py + 5,
        style,
    };
    let circle = |d: i32| Element::Rect {
        x: px + dx * d - 4,
        y: py - 4,
        w: 8,
        h: 8,
        rx: 4,
        style: Style {
            fill: Some(Token::Background),
            ..style
        },
    };
    match card {
        Card::One => vec![bar(8), bar(12)],
        Card::ZeroOne => vec![bar(8), circle(16)],
        Card::ZeroMany => {
            let foot = |y: i32| Element::Line {
                x1: px + dx * 12,
                y1: py,
                x2: px,
                y2: py + y,
                style,
            };
            vec![foot(-6), foot(0), foot(6), circle(20)]
        }
    }
}

fn draw_edge(e: &DEdge, route: &Routed, d: &Diagram) -> Element {
    let token = state_token(e.state).unwrap_or(Token::Muted);
    let style = Style::stroke(token).dashed(e.state == State::Removed || e.inferred);
    let solid = style.dashed(false);
    let pts = &route.points;
    let mut ch = vec![Element::Polyline {
        points: pts.clone(),
        style,
    }];
    // Direction away from the box: the first segment leaves the child's side, the last one
    // the parent's; markers sit on the segment and point outwards.
    if pts.len() >= 2 {
        let (first, second) = (pts[0], pts[1]);
        let (last, before) = (pts[pts.len() - 1], pts[pts.len() - 2]);
        let out_first = if second.0 >= first.0 { 1 } else { -1 };
        let out_last = if before.0 >= last.0 { 1 } else { -1 };
        ch.extend(marker(first, out_first, e.child_card, solid));
        ch.extend(marker(last, out_last, e.parent_card, solid));
    }
    let mut attrs = vec![
        ("class", "relationship".to_owned()),
        ("data-id", e.id.to_string()),
        ("data-child", d.nodes[e.child].id.to_string()),
        ("data-parent", d.nodes[e.parent].id.to_string()),
        ("data-child-cardinality", e.child_card.label().to_owned()),
        ("data-parent-cardinality", e.parent_card.label().to_owned()),
    ];
    if e.state != State::Same {
        attrs.push(("data-change", e.state.label().to_owned()));
    }
    let mut title = format!("{}: {}", e.name, e.text);
    if e.state != State::Same {
        title.push_str(&format!(" ({})", e.state.label()));
    }
    if e.inferred {
        attrs.push(("data-origin", "inferred".to_owned()));
        title.push_str(" (inferred from data, not enforced)");
        if pts.len() >= 2 {
            let (a, b) = (pts[pts.len() / 2 - 1], pts[pts.len() / 2]);
            ch.push(text(
                (a.0 + b.0) / 2,
                (a.1 + b.1) / 2 - 4,
                "inferred",
                SIZE_SMALL,
                Face::Sans,
                Anchor::Middle,
                Token::Muted,
            ));
        }
    }
    Element::Group {
        attrs,
        title: Some(title),
        children: ch,
    }
}

fn legend(x: i32, y: i32) -> Element {
    let mut ch = Vec::new();
    let mut cx = x;
    for (state, label) in [
        (State::Added, "added"),
        (State::Removed, "removed"),
        (State::Changed, "changed"),
        (State::Renamed, "renamed"),
        (State::PossibleRename, "possible rename"),
    ] {
        let token = state_token(state).unwrap_or(Token::Muted);
        ch.push(Element::Rect {
            x: cx,
            y,
            w: 16,
            h: 12,
            rx: 2,
            style: Style::filled(token, token)
                .dashed(state == State::Removed)
                .tint(),
        });
        ch.push(text(
            cx + 24,
            y + 10,
            label,
            SIZE_SMALL,
            Face::Sans,
            Anchor::Start,
            Token::Muted,
        ));
        cx += 24 + width(label, SIZE_SMALL, Face::Sans) + 24;
    }
    Element::Group {
        attrs: vec![("class", "legend".to_owned())],
        title: Some("legend: colors of changed objects".to_owned()),
        children: ch,
    }
}

/// Textual description: also the `<desc>` of the SVG and the summary of the HTML page.
pub(crate) fn describe(d: &Diagram) -> String {
    const LIMIT: usize = 40;
    let mut out = format!(
        "{}. {} and {}.",
        d.title,
        counted(d.nodes.len(), "entity", "entities"),
        counted(d.edges.len(), "relationship", "relationships")
    );
    if !d.nodes.is_empty() {
        let names: Vec<String> = d
            .nodes
            .iter()
            .take(LIMIT)
            .map(|n| {
                if d.overview {
                    n.name.clone()
                } else {
                    format!("{} ({})", n.name, counted(n.columns, "column", "columns"))
                }
            })
            .collect();
        out.push_str(&format!(" Entities: {}", names.join(", ")));
        if d.nodes.len() > LIMIT {
            out.push_str(&format!(", and {} more", d.nodes.len() - LIMIT));
        }
        out.push('.');
    }
    if !d.edges.is_empty() {
        let rel: Vec<&str> = d
            .edges
            .iter()
            .take(LIMIT)
            .map(|e| e.text.as_str())
            .collect();
        out.push_str(&format!(" Relationships: {}", rel.join("; ")));
        if d.edges.len() > LIMIT {
            out.push_str(&format!("; and {} more", d.edges.len() - LIMIT));
        }
        out.push('.');
    }
    if d.diff {
        if d.changes.is_empty() {
            out.push_str(" No changes.");
        } else {
            let c: Vec<&str> = d.changes.iter().take(LIMIT).map(String::as_str).collect();
            out.push_str(&format!(" Changes: {}", c.join("; ")));
            if d.changes.len() > LIMIT {
                out.push_str(&format!("; and {} more", d.changes.len() - LIMIT));
            }
            out.push('.');
        }
    }
    out
}

pub(crate) fn scene(
    d: &Diagram,
    pl: &Placement,
    routes: &[Routed],
    detail: Detail,
    warnings: &mut Vec<Diagnostic>,
) -> Scene {
    let mut minx = i32::MAX;
    let mut miny = i32::MAX;
    let mut maxx = i32::MIN;
    let mut maxy = i32::MIN;
    let mut grow = |x: i32, y: i32| {
        minx = minx.min(x);
        miny = miny.min(y);
        maxx = maxx.max(x);
        maxy = maxy.max(y);
    };
    for r in pl.boxes.iter().chain(pl.frames.iter().map(|f| &f.rect)) {
        grow(r.x, r.y);
        grow(r.right(), r.bottom());
    }
    if minx > maxx {
        (minx, miny, maxx, maxy) = (0, 0, 0, 0);
    }
    let (ox, oy) = (MARGIN - minx, MARGIN - miny);
    let shift = |r: Rect| Rect {
        x: r.x + ox,
        y: r.y + oy,
        ..r
    };

    let mut cx = Ctx { detail, warnings };
    let mut elements = Vec::new();
    for f in &pl.frames {
        let r = shift(f.rect);
        elements.push(Element::Group {
            attrs: vec![
                ("class", "group".to_owned()),
                ("data-name", d.groups[f.group].clone()),
            ],
            title: Some(format!("group {}", d.groups[f.group])),
            children: vec![
                Element::Rect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    rx: 8,
                    style: Style::stroke(Token::Line),
                },
                text(
                    r.x + 12,
                    r.y + 20,
                    &d.groups[f.group],
                    SIZE_SMALL,
                    Face::SansBold,
                    Anchor::Start,
                    Token::Muted,
                ),
            ],
        });
    }
    for (e, route) in d.edges.iter().zip(routes) {
        let moved = Routed {
            points: route
                .points
                .iter()
                .map(|&(x, y)| (x + ox, y + oy))
                .collect(),
            ok: route.ok,
        };
        elements.push(draw_edge(e, &moved, d));
    }
    for (i, n) in d.nodes.iter().enumerate() {
        elements.push(draw_node(
            &mut cx,
            n,
            shift(pl.boxes[i]),
            d.focus == Some(i),
            d.diff,
        ));
    }
    let mut width_px = maxx - minx + 2 * MARGIN;
    let mut height_px = maxy - miny + 2 * MARGIN;
    if d.diff {
        width_px = width_px.max(2 * MARGIN + 520);
        elements.push(legend(MARGIN, height_px - MARGIN + 8));
        height_px += LEGEND_HEIGHT;
    }
    Scene {
        width: width_px,
        height: height_px,
        title: d.title.clone(),
        desc: describe(d),
        elements,
    }
}
