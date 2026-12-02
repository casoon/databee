//! Scene to SVG, written by hand.

use std::collections::BTreeSet;
use std::fmt::Write;

use crate::metrics::Face;
use crate::scene::{Anchor, Element, Scene, Style};
use crate::theme::{Palette, Theme, Token};

pub(crate) const SANS: &str = "system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif";
pub(crate) const MONO: &str = "ui-monospace, 'SF Mono', Menlo, Consolas, monospace";

/// Escapes text for XML content and attribute values; characters XML 1.0 forbids are dropped.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if (c as u32) < 0x20 || matches!(c as u32, 0xFFFE | 0xFFFF | 0xD800..=0xDFFF) => {}
            c => out.push(c),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A file of its own: custom properties on the root (not for the print theme).
    Standalone,
    /// Inside an HTML page that defines the custom properties itself.
    Inline,
}

fn class_of(style: &Style) -> String {
    let mut classes = Vec::new();
    if let Some(t) = style.fill {
        classes.push(format!("f-{}", t.name()));
    }
    if let Some(t) = style.stroke {
        classes.push(format!("s-{}", t.name()));
    }
    classes.join(" ")
}

fn used(elements: &[Element], fills: &mut BTreeSet<Token>, strokes: &mut BTreeSet<Token>) {
    for e in elements {
        match e {
            Element::Rect { style, .. }
            | Element::Line { style, .. }
            | Element::Polyline { style, .. } => {
                fills.extend(style.fill);
                strokes.extend(style.stroke);
            }
            Element::Text { fill, .. } => {
                fills.insert(*fill);
            }
            Element::Group { children, .. } => used(children, fills, strokes),
        }
    }
}

/// CSS rules for the classes in use. With `resolved` the colors are written out; else they
/// refer to the custom properties.
pub(crate) fn token_css(scene: &Scene, palette: &Palette, resolved: bool) -> String {
    let (mut fills, mut strokes) = (BTreeSet::new(), BTreeSet::new());
    used(&scene.elements, &mut fills, &mut strokes);
    fills.insert(Token::Background);
    let value = |t: Token| {
        if resolved {
            palette.get(t).to_owned()
        } else {
            format!("var({})", t.property())
        }
    };
    let mut css = String::new();
    for t in fills {
        let _ = writeln!(css, ".f-{}{{fill:{}}}", t.name(), value(t));
    }
    for t in strokes {
        let _ = writeln!(css, ".s-{}{{stroke:{}}}", t.name(), value(t));
    }
    css
}

/// The custom properties of a palette as declarations.
pub(crate) fn property_declarations(palette: &Palette) -> String {
    Token::ALL
        .iter()
        .map(|t| format!("{}:{}", t.property(), palette.get(*t)))
        .collect::<Vec<_>>()
        .join(";")
}

fn write_element(out: &mut String, e: &Element, depth: usize) {
    let pad = "  ".repeat(depth);
    match e {
        Element::Rect {
            x,
            y,
            w,
            h,
            rx,
            style,
        } => {
            let _ = write!(
                out,
                "{pad}<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\""
            );
            if *rx > 0 {
                let _ = write!(out, " rx=\"{rx}\"");
            }
            write_style(out, style, false);
            out.push_str("/>\n");
        }
        Element::Line {
            x1,
            y1,
            x2,
            y2,
            style,
        } => {
            let _ = write!(
                out,
                "{pad}<line x1=\"{x1}\" y1=\"{y1}\" x2=\"{x2}\" y2=\"{y2}\""
            );
            write_style(out, style, true);
            out.push_str("/>\n");
        }
        Element::Polyline { points, style } => {
            let pts: Vec<String> = points.iter().map(|(x, y)| format!("{x},{y}")).collect();
            let _ = write!(out, "{pad}<polyline points=\"{}\"", pts.join(" "));
            write_style(out, style, true);
            out.push_str("/>\n");
        }
        Element::Text {
            x,
            y,
            text,
            size,
            face,
            anchor,
            fill,
        } => {
            let _ = write!(
                out,
                "{pad}<text x=\"{x}\" y=\"{y}\" class=\"f-{}\"",
                fill.name()
            );
            if *size != 12 {
                let _ = write!(out, " font-size=\"{size}\"");
            }
            match face {
                Face::Sans => {}
                Face::SansBold => out.push_str(" font-weight=\"600\""),
                Face::Mono => {
                    let _ = write!(out, " font-family=\"{}\"", MONO);
                }
            }
            match anchor {
                Anchor::Start => {}
                Anchor::Middle => out.push_str(" text-anchor=\"middle\""),
                Anchor::End => out.push_str(" text-anchor=\"end\""),
            }
            let _ = writeln!(out, ">{}</text>", escape(text));
        }
        Element::Group {
            attrs,
            title,
            children,
        } => {
            let _ = write!(out, "{pad}<g");
            for (k, v) in attrs {
                let _ = write!(out, " {k}=\"{}\"", escape(v));
            }
            out.push_str(">\n");
            if let Some(t) = title {
                let _ = writeln!(out, "{pad}  <title>{}</title>", escape(t));
            }
            for c in children {
                write_element(out, c, depth + 1);
            }
            let _ = writeln!(out, "{pad}</g>");
        }
    }
}

fn write_style(out: &mut String, style: &Style, crisp: bool) {
    let class = class_of(style);
    if !class.is_empty() {
        let _ = write!(out, " class=\"{class}\"");
    }
    if style.fill.is_none() {
        out.push_str(" fill=\"none\"");
    } else if style.tint {
        out.push_str(" fill-opacity=\"0.14\"");
    }
    if style.stroke.is_some() {
        if style.width != 1 {
            let _ = write!(out, " stroke-width=\"{}\"", style.width);
        }
        if style.dashed {
            out.push_str(" stroke-dasharray=\"4 3\"");
        }
        if crisp {
            out.push_str(" shape-rendering=\"crispEdges\"");
        }
    }
}

/// The SVG document for a scene. The print theme always carries resolved colors.
pub(crate) fn write_svg(scene: &Scene, palette: &Palette, theme: Theme, mode: Mode) -> String {
    let (w, h) = (scene.width, scene.height);
    let resolved = theme == Theme::Print;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" role=\"img\" aria-labelledby=\"databee-title databee-desc\" font-family=\"{SANS}\" font-size=\"12\">"
    );
    let _ = writeln!(
        out,
        "  <title id=\"databee-title\">{}</title>",
        escape(&scene.title)
    );
    let _ = writeln!(
        out,
        "  <desc id=\"databee-desc\">{}</desc>",
        escape(&scene.desc)
    );
    out.push_str("  <style>\n");
    if mode == Mode::Standalone && !resolved {
        let _ = writeln!(out, ":root{{{}}}", property_declarations(palette));
    }
    out.push_str(&token_css(scene, palette, resolved));
    out.push_str("  </style>\n");
    out.push_str("  <rect width=\"100%\" height=\"100%\" class=\"f-background\"/>\n");
    for e in &scene.elements {
        write_element(&mut out, e, 1);
    }
    out.push_str("</svg>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::resolve;
    use std::collections::BTreeMap;

    fn scene() -> Scene {
        Scene {
            width: 64,
            height: 32,
            title: "T <&> \"x\"".into(),
            desc: "d".into(),
            elements: vec![Element::Group {
                attrs: vec![("class", "a\"b".into())],
                title: Some("a<b".into()),
                children: vec![
                    Element::Rect {
                        x: 0,
                        y: 0,
                        w: 8,
                        h: 8,
                        rx: 4,
                        style: Style::filled(Token::Node, Token::Line),
                    },
                    Element::Text {
                        x: 4,
                        y: 12,
                        text: "a<b & \u{1}c'\"".into(),
                        size: 12,
                        face: Face::Sans,
                        anchor: Anchor::Start,
                        fill: Token::Text,
                    },
                ],
            }],
        }
    }

    #[test]
    fn escape_covers_markup_and_control_characters() {
        assert_eq!(
            escape("a<b>&\"'\u{0}\u{1f}x"),
            "a&lt;b&gt;&amp;&quot;&apos;x"
        );
        assert_eq!(escape("l1\nl2"), "l1 l2");
    }

    #[test]
    fn svg_is_escaped_and_deterministic() {
        let (p, _) = resolve(Theme::Light, &BTreeMap::new());
        let a = write_svg(&scene(), &p, Theme::Light, Mode::Standalone);
        let b = write_svg(&scene(), &p, Theme::Light, Mode::Standalone);
        assert_eq!(a, b);
        assert!(a.contains("T &lt;&amp;&gt; &quot;x&quot;"));
        assert!(a.contains("a&lt;b &amp; c&apos;&quot;"));
        assert!(a.contains("class=\"a&quot;b\""));
        assert!(a.contains("var(--databee-node)"));
        assert!(a.contains("--databee-accent:#0b6bcb"));
    }

    #[test]
    fn print_theme_has_resolved_colors_only() {
        let (p, _) = resolve(Theme::Print, &BTreeMap::new());
        let svg = write_svg(&scene(), &p, Theme::Print, Mode::Standalone);
        assert!(!svg.contains("var("));
        assert!(!svg.contains("--databee"));
        assert!(svg.contains(".f-node{fill:#ffffff}"));
    }
}
