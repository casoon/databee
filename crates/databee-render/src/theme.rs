//! Design tokens and themes. Tokens become CSS custom properties `--databee-<name>`.

use std::collections::BTreeMap;

use databee_model::{Diagnostic, Severity};

use crate::RULE_TOKEN;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Token {
    Text,
    Muted,
    Line,
    Background,
    Node,
    NodeHead,
    Accent,
    Pk,
    Fk,
    Added,
    Removed,
    Changed,
    Warning,
    Error,
}

impl Token {
    pub const ALL: [Token; 14] = [
        Token::Text,
        Token::Muted,
        Token::Line,
        Token::Background,
        Token::Node,
        Token::NodeHead,
        Token::Accent,
        Token::Pk,
        Token::Fk,
        Token::Added,
        Token::Removed,
        Token::Changed,
        Token::Warning,
        Token::Error,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Token::Text => "text",
            Token::Muted => "muted",
            Token::Line => "line",
            Token::Background => "background",
            Token::Node => "node",
            Token::NodeHead => "node-head",
            Token::Accent => "accent",
            Token::Pk => "pk",
            Token::Fk => "fk",
            Token::Added => "added",
            Token::Removed => "removed",
            Token::Changed => "changed",
            Token::Warning => "warning",
            Token::Error => "error",
        }
    }

    pub fn from_name(name: &str) -> Option<Token> {
        Token::ALL.into_iter().find(|t| t.name() == name)
    }

    /// The CSS custom property that carries the token.
    pub fn property(self) -> String {
        format!("--databee-{}", self.name())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
    /// Resolved colors only, no custom properties.
    Print,
}

impl Theme {
    pub fn name(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::Print => "print",
        }
    }

    pub fn from_name(name: &str) -> Option<Theme> {
        [Theme::Light, Theme::Dark, Theme::Print]
            .into_iter()
            .find(|t| t.name() == name)
    }

    /// Token values in the order of `Token::ALL`.
    fn values(self) -> [&'static str; 14] {
        match self {
            Theme::Light => [
                "#1f2328", "#59636e", "#d0d7de", "#f6f8fa", "#ffffff", "#eaeef2", "#0b6bcb",
                "#8250df", "#0f766e", "#1a7f37", "#cf222e", "#bc4c00", "#9a6700", "#a40e26",
            ],
            Theme::Dark => [
                "#e6edf3", "#9198a1", "#3d444d", "#0d1117", "#151b23", "#212830", "#58a6ff",
                "#d2a8ff", "#2dd4bf", "#3fb950", "#f85149", "#ffa657", "#d29922", "#ff7b72",
            ],
            Theme::Print => [
                "#000000", "#444444", "#666666", "#ffffff", "#ffffff", "#e6e6e6", "#00468c",
                "#4b2a8a", "#00574f", "#006400", "#8b0000", "#8a4b00", "#6b4e00", "#8b0000",
            ],
        }
    }
}

/// The values of all tokens for one render.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette(pub BTreeMap<Token, String>);

impl Palette {
    pub fn get(&self, token: Token) -> &str {
        &self.0[&token]
    }
}

/// A color value as it may stand in a CSS declaration: no braces, quotes or markup.
fn is_safe_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '#' | '(' | ')' | ',' | '.' | '%' | ' ' | '-' | '/')
        })
}

/// The theme with `[render.tokens]` overrides applied; unusable overrides are reported and skipped.
pub(crate) fn resolve(
    theme: Theme,
    overrides: &BTreeMap<String, String>,
) -> (Palette, Vec<Diagnostic>) {
    let mut map: BTreeMap<Token, String> = Token::ALL
        .into_iter()
        .zip(theme.values())
        .map(|(t, v)| (t, v.to_owned()))
        .collect();
    let mut warnings = Vec::new();
    for (name, value) in overrides {
        let token = Token::from_name(name.trim_start_matches("--databee-"));
        match token {
            Some(t) if is_safe_value(value) => {
                map.insert(t, value.clone());
            }
            Some(_) => warnings.push(Diagnostic::new(
                RULE_TOKEN,
                Severity::Warning,
                format!("token override `{name}` ignored: the value is not a plain color"),
            )),
            None => warnings.push(Diagnostic::new(
                RULE_TOKEN,
                Severity::Warning,
                format!("token override `{name}` ignored: unknown token"),
            )),
        }
    }
    (Palette(map), warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_properties() {
        assert_eq!(Token::NodeHead.property(), "--databee-node-head");
        assert_eq!(Token::from_name("fk"), Some(Token::Fk));
        assert_eq!(Token::from_name("nope"), None);
        assert_eq!(Theme::from_name("print"), Some(Theme::Print));
    }

    #[test]
    fn overrides_apply_and_bad_ones_are_reported() {
        let mut o = BTreeMap::new();
        o.insert("accent".to_owned(), "#ff0000".to_owned());
        o.insert("text".to_owned(), "red; } svg { display:none".to_owned());
        o.insert("bogus".to_owned(), "#000".to_owned());
        let (p, w) = resolve(Theme::Light, &o);
        assert_eq!(p.get(Token::Accent), "#ff0000");
        assert_eq!(p.get(Token::Text), "#1f2328");
        assert_eq!(w.len(), 2);
    }
}
