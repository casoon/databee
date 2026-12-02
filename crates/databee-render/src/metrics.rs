//! Text measurement without a browser: a width table per character class, in em.

/// Font sizes used by the renderer, in px.
pub(crate) const SIZE_TITLE: i32 = 13;
pub(crate) const SIZE_BODY: i32 = 12;
pub(crate) const SIZE_SMALL: i32 = 11;
pub(crate) const SIZE_TINY: i32 = 9;

/// Advance of a monospace character in em.
const MONO_ADVANCE: f64 = 0.6;
const BOLD_FACTOR: f64 = 1.06;
const ELLIPSIS: char = '\u{2026}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Sans,
    SansBold,
    Mono,
}

fn char_em(c: char) -> f64 {
    match c {
        'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | '`' => 0.28,
        ' ' | 'f' | 't' | 'r' | '(' | ')' | '[' | ']' | '{' | '}' | '-' | '/' | '\\' | '"' => 0.36,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.86,
        c if c.is_ascii_uppercase() => 0.66,
        c if c.is_ascii() => 0.56,
        ELLIPSIS => 0.9,
        c if is_wide(c) => 1.0,
        _ => 0.6,
    }
}

/// East Asian wide characters and emoji take a full em.
fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF)
}

/// Width in px, rounded up to whole pixels.
pub(crate) fn width(text: &str, size: i32, face: Face) -> i32 {
    let em: f64 = match face {
        Face::Mono => text.chars().count() as f64 * MONO_ADVANCE,
        Face::Sans => text.chars().map(char_em).sum(),
        Face::SansBold => text.chars().map(char_em).sum::<f64>() * BOLD_FACTOR,
    };
    (em * f64::from(size)).ceil() as i32
}

/// Fits `text` into `max` px; a cut text ends in an ellipsis. The flag tells whether it was cut.
pub(crate) fn fit(text: &str, max: i32, size: i32, face: Face) -> (String, bool) {
    if width(text, size, face) <= max {
        return (text.to_owned(), false);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = chars.len();
    while keep > 0 {
        keep -= 1;
        let mut cut: String = chars[..keep].iter().collect();
        cut.truncate(cut.trim_end().len());
        cut.push(ELLIPSIS);
        if width(&cut, size, face) <= max {
            return (cut, true);
        }
    }
    (ELLIPSIS.to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_follow_the_table() {
        assert_eq!(width("", 12, Face::Sans), 0);
        assert!(width("iii", 12, Face::Sans) < width("mmm", 12, Face::Sans));
        assert_eq!(width("abcd", 10, Face::Mono), 24);
        assert!(width("Name", 12, Face::SansBold) > width("Name", 12, Face::Sans));
        assert_eq!(width("\u{4e2d}\u{6587}", 10, Face::Sans), 20);
    }

    #[test]
    fn fitting_cuts_with_an_ellipsis() {
        let (text, cut) = fit("short", 200, 12, Face::Sans);
        assert_eq!((text.as_str(), cut), ("short", false));
        let (text, cut) = fit("a_very_long_column_name_indeed", 80, 12, Face::Sans);
        assert!(cut);
        assert!(text.ends_with('\u{2026}'));
        assert!(width(&text, 12, Face::Sans) <= 80);
        let (text, cut) = fit("anything", 2, 12, Face::Sans);
        assert_eq!((text.as_str(), cut), ("\u{2026}", true));
    }
}
