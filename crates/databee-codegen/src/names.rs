//! Identifier conversion and collision handling shared by all generators.

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Case {
    Pascal,
    Camel,
    Snake,
}

/// Splits an identifier into lower-case words at separators, case changes and acronym ends.
pub(crate) fn words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if let Some(&prev) = i.checked_sub(1).and_then(|p| chars.get(p)) {
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            let boundary = c.is_uppercase()
                && (prev.is_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_uppercase() && next_lower));
            if boundary && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn capitalize(w: &str) -> String {
    let mut chars = w.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Converts to the case; the result is never empty and never starts with a digit.
pub(crate) fn convert(s: &str, case: Case) -> String {
    let ws = words(s);
    let mut out = match case {
        Case::Snake => ws.join("_"),
        Case::Pascal => ws.iter().map(|w| capitalize(w)).collect(),
        Case::Camel => ws
            .iter()
            .enumerate()
            .map(|(i, w)| if i == 0 { w.clone() } else { capitalize(w) })
            .collect(),
    };
    if out.is_empty() {
        out = "unnamed".to_owned();
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// Plural of a snake-case name, for collection properties (regular English rules only).
pub(crate) fn plural(snake: &str) -> String {
    let (head, last) = match snake.rfind('_') {
        Some(i) => (&snake[..=i], &snake[i + 1..]),
        None => ("", snake),
    };
    let vowel = |c: char| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u');
    let p = if last.ends_with("s")
        || last.ends_with('x')
        || last.ends_with('z')
        || last.ends_with("ch")
        || last.ends_with("sh")
    {
        format!("{last}es")
    } else {
        match last.strip_suffix('y') {
            Some(stem) if stem.chars().last().is_some_and(|c| !vowel(c)) => {
                format!("{stem}ies")
            }
            _ => format!("{last}s"),
        }
    };
    format!("{head}{p}")
}

/// Why a name differs from the plain case conversion of the model name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Adjusted {
    Reserved,
    Collision,
}

pub(crate) struct Claimed {
    pub name: String,
    pub adjusted: Option<Adjusted>,
}

/// Hands out unique identifiers in one scope. Reserved words get a `_` suffix, taken names
/// a number (`order_2`, `Order2`). With `fold`, names that differ only in case collide
/// (file names).
pub(crate) struct Namer {
    used: BTreeSet<String>,
    reserved: &'static [&'static str],
    case: Case,
    fold: bool,
}

impl Namer {
    pub fn new(case: Case, reserved: &'static [&'static str]) -> Self {
        Namer {
            used: BTreeSet::new(),
            reserved,
            case,
            fold: false,
        }
    }

    pub fn folded(mut self) -> Self {
        self.fold = true;
        self
    }

    fn key(&self, name: &str) -> String {
        if self.fold {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    pub fn is_taken(&self, name: &str) -> bool {
        self.used.contains(&self.key(name))
    }

    /// Marks a name as taken (an import, a fixed helper).
    pub fn reserve(&mut self, name: &str) {
        let k = self.key(name);
        self.used.insert(k);
    }

    pub fn claim(&mut self, source: &str) -> Claimed {
        let mut name = convert(source, self.case);
        let mut adjusted = None;
        if self.reserved.contains(&name.as_str()) {
            name.push('_');
            adjusted = Some(Adjusted::Reserved);
        }
        if self.is_taken(&name) {
            let base = name.clone();
            let mut n = 2;
            while self.is_taken(&name) {
                name = match self.case {
                    Case::Snake => format!("{}_{n}", base.trim_end_matches('_')),
                    _ => format!("{base}{n}"),
                };
                n += 1;
            }
            adjusted = Some(Adjusted::Collision);
        }
        let k = self.key(&name);
        self.used.insert(k);
        Claimed { name, adjusted }
    }
}

/// Text in a double-quoted string literal that works in Rust, C#, TypeScript and Python.
pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Comment lines with the given prefix; line breaks inside the text cannot leave the comment.
pub(crate) fn comment_lines(prefix: &str, indent: &str, text: &str) -> String {
    text.replace('\r', "")
        .trim_end()
        .split('\n')
        .map(|l| format!("{indent}{prefix} {l}").trim_end().to_owned() + "\n")
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_converts() {
        assert_eq!(convert("order_item", Case::Pascal), "OrderItem");
        assert_eq!(convert("order_item", Case::Camel), "orderItem");
        assert_eq!(convert("OrderItem", Case::Snake), "order_item");
        assert_eq!(convert("HTTPServer", Case::Snake), "http_server");
        assert_eq!(convert("my col-2", Case::Pascal), "MyCol2");
        assert_eq!(convert("2fa", Case::Snake), "_2fa");
        assert_eq!(convert("!!", Case::Snake), "unnamed");
        assert_eq!(convert("customerID", Case::Snake), "customer_id");
    }

    #[test]
    fn plurals() {
        assert_eq!(plural("order"), "orders");
        assert_eq!(plural("address"), "addresses");
        assert_eq!(plural("order_category"), "order_categories");
        assert_eq!(plural("day"), "days");
        assert_eq!(plural("box"), "boxes");
    }

    #[test]
    fn claims_are_unique_and_deterministic() {
        let mut n = Namer::new(Case::Snake, &["type"]);
        assert_eq!(n.claim("Type").name, "type_");
        assert_eq!(n.claim("type_").name, "type_2");
        assert_eq!(n.claim("a b").name, "a_b");
        let c = n.claim("a-b");
        assert_eq!(
            (c.name.as_str(), c.adjusted),
            ("a_b_2", Some(Adjusted::Collision))
        );
        let mut p = Namer::new(Case::Pascal, &[]).folded();
        assert_eq!(p.claim("order").name, "Order");
        assert_eq!(p.claim("ORDER").name, "Order2");
    }

    #[test]
    fn quoting_and_comments() {
        assert_eq!(quoted("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(comment_lines("//", "  ", "a\r\nb\n"), "  // a\n  // b\n");
    }
}
