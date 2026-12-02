//! Conversions of PostgreSQL text values (read with the session settings of an export:
//! UTC, ISO dates, ISO 8601 intervals, hex bytea).

/// A parsed array literal.
#[derive(Debug, PartialEq)]
pub(crate) enum Node {
    Null,
    Item(String),
    List(Vec<Node>),
}

/// Parses `{1,2,"a b",NULL}` (nested for several dimensions). A leading dimension
/// decoration (`[0:1]=`) is skipped. `None` if the text is not an array literal.
pub(crate) fn parse_array(text: &str) -> Option<Node> {
    let mut rest = text;
    if rest.starts_with('[') {
        rest = &rest[rest.find('=')? + 1..];
    }
    let chars: Vec<char> = rest.chars().collect();
    let mut pos = 0;
    let node = parse_list(&chars, &mut pos)?;
    (pos == chars.len()).then_some(node)
}

fn parse_list(c: &[char], pos: &mut usize) -> Option<Node> {
    if c.get(*pos) != Some(&'{') {
        return None;
    }
    *pos += 1;
    let mut items = Vec::new();
    if c.get(*pos) == Some(&'}') {
        *pos += 1;
        return Some(Node::List(items));
    }
    loop {
        match c.get(*pos)? {
            '{' => items.push(parse_list(c, pos)?),
            '"' => {
                *pos += 1;
                let mut s = String::new();
                loop {
                    match *c.get(*pos)? {
                        '\\' => {
                            s.push(*c.get(*pos + 1)?);
                            *pos += 2;
                        }
                        '"' => {
                            *pos += 1;
                            break;
                        }
                        ch => {
                            s.push(ch);
                            *pos += 1;
                        }
                    }
                }
                items.push(Node::Item(s));
            }
            _ => {
                let mut s = String::new();
                while let Some(&ch) = c.get(*pos) {
                    match ch {
                        ',' | '}' => break,
                        '\\' => {
                            s.push(*c.get(*pos + 1)?);
                            *pos += 2;
                        }
                        _ => {
                            s.push(ch);
                            *pos += 1;
                        }
                    }
                }
                let s = s.trim().to_owned();
                items.push(if s.eq_ignore_ascii_case("null") {
                    Node::Null
                } else {
                    Node::Item(s)
                });
            }
        }
        match c.get(*pos)? {
            ',' => *pos += 1,
            '}' => {
                *pos += 1;
                return Some(Node::List(items));
            }
            _ => return None,
        }
    }
}

/// Removes whitespace outside of strings; the text stays otherwise untouched (key order and
/// number spelling included). Needed because `json` keeps the whitespace of its input.
pub(crate) fn json_compact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut in_string, mut escaped) = (false, false);
    for ch in text.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out
}

/// Hex form of `bytea` (`\xdeadbeef`) as base64; `None` for any other spelling.
pub(crate) fn bytea_to_base64(text: &str) -> Option<String> {
    let hex = text.strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes: Option<Vec<u8>> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect();
    Some(base64(&bytes?))
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `2024-01-02 03:04:05.5+00` as RFC 3339 (`2024-01-02T03:04:05.5Z`); a timestamp without
/// time zone keeps no offset. `None` for values that are not plain ISO timestamps
/// (`infinity`, years BC).
pub(crate) fn to_rfc3339(text: &str, tz: bool) -> Option<String> {
    let b = text.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|s| s.iter().all(u8::is_ascii_digit));
    let shape = b.len() >= 19
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b' '
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19);
    if !shape {
        return None;
    }
    let mut out = format!("{}T{}", &text[..10], &text[11..]);
    if tz {
        let at = out.rfind(['+', '-'])?;
        if at < 19 {
            return None;
        }
        let offset = out[at..].to_owned();
        out.truncate(at);
        let (sign, rest) = offset.split_at(1);
        let rest: Vec<&str> = rest.split(':').collect();
        if !rest
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        if rest.iter().all(|p| *p == "00") {
            out.push('Z');
        } else {
            out.push_str(sign);
            out.push_str(rest[0]);
            out.push(':');
            out.push_str(rest.get(1).copied().unwrap_or("00"));
            if let Some(s) = rest.get(2) {
                out.push(':');
                out.push_str(s);
            }
        }
    } else if text.len() > 19 && !text[19..].starts_with('.') {
        return None;
    }
    Some(out)
}

/// `-?digits[.digits][e[+-]digits]`: valid as a JSON number and as a bare SQL number.
pub(crate) fn is_plain_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    let int_start = i;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == int_start {
        return false;
    }
    // JSON allows no leading zeros; PostgreSQL never prints them.
    if i - int_start > 1 && b[int_start] == b'0' {
        return false;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        let frac = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == frac {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exp {
            return false;
        }
    }
    i == b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays() {
        use Node::*;
        assert_eq!(
            parse_array(r#"{1,"a b",NULL,"NULL","q\"x"}"#),
            Some(List(vec![
                Item("1".into()),
                Item("a b".into()),
                Null,
                Item("NULL".into()),
                Item("q\"x".into())
            ]))
        );
        assert_eq!(
            parse_array("{{1,2},{3,4}}"),
            Some(List(vec![
                List(vec![Item("1".into()), Item("2".into())]),
                List(vec![Item("3".into()), Item("4".into())])
            ]))
        );
        assert_eq!(parse_array("{}"), Some(List(vec![])));
        assert!(parse_array("[0:1]={5,6}").is_some());
        assert_eq!(parse_array("not an array"), None);
        assert_eq!(parse_array("{1,2"), None);
    }

    #[test]
    fn json_whitespace() {
        assert_eq!(
            json_compact("{\"a\": [1, 2.50],\n \"b c\": \"x  y\\\" z\"}"),
            "{\"a\":[1,2.50],\"b c\":\"x  y\\\" z\"}"
        );
    }

    #[test]
    fn base64_of_bytea() {
        assert_eq!(bytea_to_base64("\\x").as_deref(), Some(""));
        assert_eq!(bytea_to_base64("\\x66").as_deref(), Some("Zg=="));
        assert_eq!(bytea_to_base64("\\x666f").as_deref(), Some("Zm8="));
        assert_eq!(bytea_to_base64("\\x666f6f").as_deref(), Some("Zm9v"));
        assert_eq!(bytea_to_base64("\\xzz"), None);
        assert_eq!(bytea_to_base64("abc"), None);
    }

    #[test]
    fn timestamps() {
        assert_eq!(
            to_rfc3339("2024-01-02 03:04:05.5+00", true).as_deref(),
            Some("2024-01-02T03:04:05.5Z")
        );
        assert_eq!(
            to_rfc3339("2024-01-02 03:04:05+05:30", true).as_deref(),
            Some("2024-01-02T03:04:05+05:30")
        );
        assert_eq!(
            to_rfc3339("2024-01-02 03:04:05-08", true).as_deref(),
            Some("2024-01-02T03:04:05-08:00")
        );
        assert_eq!(
            to_rfc3339("2024-01-02 03:04:05.25", false).as_deref(),
            Some("2024-01-02T03:04:05.25")
        );
        assert_eq!(to_rfc3339("infinity", true), None);
        assert_eq!(to_rfc3339("0044-03-15 10:00:00+00 BC", true), None);
        assert_eq!(to_rfc3339("0044-03-15 10:00:00 BC", false), None);
    }

    #[test]
    fn numbers() {
        for ok in ["0", "-1", "12.5", "1e+20", "-1.5E-7", "0.1"] {
            assert!(is_plain_number(ok), "{ok}");
        }
        for bad in [
            "", "-", "NaN", "Infinity", "01", ".5", "1.", "1e", "+1", "1 2",
        ] {
            assert!(!is_plain_number(bad), "{bad}");
        }
    }
}
