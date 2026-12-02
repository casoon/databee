//! The part of a check constraint that generated data can respect: ranges (`x > 0`,
//! `x >= a AND x <= b`, `x BETWEEN a AND b`) and value lists (`x IN (...)`, `x = ANY (ARRAY[...])`)
//! on single columns. Everything else is reported as not understood.

use std::collections::BTreeMap;

/// What the checks say about one column.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Bounds {
    pub lo: Option<f64>,
    pub lo_strict: bool,
    pub hi: Option<f64>,
    pub hi_strict: bool,
    /// The only allowed values, as written.
    pub values: Option<Vec<String>>,
}

impl Bounds {
    fn lower(&mut self, v: f64, strict: bool) {
        match self.lo {
            Some(old) if old > v || (old == v && self.lo_strict) => {}
            _ => {
                self.lo = Some(v);
                self.lo_strict = strict;
            }
        }
    }

    fn upper(&mut self, v: f64, strict: bool) {
        match self.hi {
            Some(old) if old < v || (old == v && self.hi_strict) => {}
            _ => {
                self.hi = Some(v);
                self.hi_strict = strict;
            }
        }
    }

    fn only(&mut self, list: Vec<String>) {
        self.values = Some(match self.values.take() {
            Some(old) => old.into_iter().filter(|v| list.contains(v)).collect(),
            None => list,
        });
    }
}

#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub columns: BTreeMap<String, Bounds>,
    /// False if some part of the expression was not understood (and so is not respected).
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Num(String),
    Str(String),
    Op(&'static str),
    Open,
    Close,
    Comma,
    OpenBracket,
    CloseBracket,
    Other,
}

fn is_kw(t: &Tok, kw: &str) -> bool {
    matches!(t, Tok::Ident(s) if s.eq_ignore_ascii_case(kw))
}

fn tokenize(text: &str) -> Vec<Tok> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        match ch {
            _ if ch.is_whitespace() => i += 1,
            '\'' => {
                let mut s = String::new();
                i += 1;
                while i < c.len() {
                    if c[i] == '\'' {
                        if c.get(i + 1) == Some(&'\'') {
                            s.push('\'');
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    s.push(c[i]);
                    i += 1;
                }
                i += 1;
                out.push(Tok::Str(s));
            }
            '"' | '`' => {
                let mut s = String::new();
                i += 1;
                while i < c.len() && c[i] != ch {
                    s.push(c[i]);
                    i += 1;
                }
                i += 1;
                out.push(Tok::Ident(format!("\u{0}{s}")));
            }
            ':' if c.get(i + 1) == Some(&':') => {
                i += 2;
                // A cast: `::numeric`, `::character varying(20)`, `::text[]`, `::timestamp with time zone`.
                let word = |i: &mut usize| {
                    let start = *i;
                    while *i < c.len() && (c[*i].is_alphanumeric() || c[*i] == '_') {
                        *i += 1;
                    }
                    c[start..*i].iter().collect::<String>().to_lowercase()
                };
                word(&mut i);
                loop {
                    let mut j = i;
                    while j < c.len() && c[j] == ' ' {
                        j += 1;
                    }
                    let mut k = j;
                    let next = word(&mut k);
                    if matches!(
                        next.as_str(),
                        "varying" | "precision" | "with" | "without" | "time" | "zone"
                    ) {
                        i = k;
                    } else {
                        break;
                    }
                }
                if c.get(i) == Some(&'(') {
                    while i < c.len() && c[i] != ')' {
                        i += 1;
                    }
                    i += 1;
                }
                while c.get(i) == Some(&'[') && c.get(i + 1) == Some(&']') {
                    i += 2;
                }
            }
            '0'..='9' | '.' if ch != '.' || c.get(i + 1).is_some_and(char::is_ascii_digit) => {
                let start = i;
                while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                    i += 1;
                }
                if i < c.len() && (c[i] == 'e' || c[i] == 'E') {
                    let mut j = i + 1;
                    if matches!(c.get(j), Some('+' | '-')) {
                        j += 1;
                    }
                    if c.get(j).is_some_and(char::is_ascii_digit) {
                        i = j;
                        while i < c.len() && c[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Num(c[start..i].iter().collect()));
            }
            _ if ch.is_alphabetic() || ch == '_' => {
                let start = i;
                while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '$')) {
                    i += 1;
                }
                let mut word: String = c[start..i].iter().collect();
                // A MySQL character set introducer (`_utf8mb4'a'`) is no operand.
                if word.starts_with('_') && c.get(i) == Some(&'\'') {
                    continue;
                }
                // `t.col` or `"t"."col"`: the column is the last part.
                if c.get(i) == Some(&'.') {
                    i += 1;
                    let start = i;
                    while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '$')) {
                        i += 1;
                    }
                    word = c[start..i].iter().collect();
                }
                out.push(Tok::Ident(word));
            }
            '>' | '<' | '=' | '!' => {
                let two: String = c[i..(i + 2).min(c.len())].iter().collect();
                let op = match two.as_str() {
                    ">=" => Some(">="),
                    "<=" => Some("<="),
                    "<>" => Some("<>"),
                    "!=" => Some("<>"),
                    _ => None,
                };
                if let Some(op) = op {
                    out.push(Tok::Op(op));
                    i += 2;
                } else {
                    out.push(match ch {
                        '>' => Tok::Op(">"),
                        '<' => Tok::Op("<"),
                        '=' => Tok::Op("="),
                        _ => Tok::Other,
                    });
                    i += 1;
                }
            }
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            '[' => {
                out.push(Tok::OpenBracket);
                i += 1;
            }
            ']' => {
                out.push(Tok::CloseBracket);
                i += 1;
            }
            '-' => {
                // A sign is folded into the number that follows (not after an operand).
                let after_operand =
                    matches!(out.last(), Some(Tok::Num(_) | Tok::Ident(_) | Tok::Close));
                if !after_operand && c.get(i + 1).is_some_and(char::is_ascii_digit) {
                    let start = i + 1;
                    let mut j = start;
                    while j < c.len() && (c[j].is_ascii_digit() || c[j] == '.') {
                        j += 1;
                    }
                    out.push(Tok::Num(format!(
                        "-{}",
                        c[start..j].iter().collect::<String>()
                    )));
                    i = j;
                } else {
                    out.push(Tok::Other);
                    i += 1;
                }
            }
            _ => {
                out.push(Tok::Other);
                i += 1;
            }
        }
    }
    out
}

/// The tokens inside one pair of parentheses that wraps all of `t`.
fn unwrap_parens(t: &[Tok]) -> Option<&[Tok]> {
    if t.first() != Some(&Tok::Open) || t.last() != Some(&Tok::Close) {
        return None;
    }
    let mut depth = 0;
    for (i, tok) in t.iter().enumerate() {
        match tok {
            Tok::Open => depth += 1,
            Tok::Close => {
                depth -= 1;
                if depth == 0 && i != t.len() - 1 {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(&t[1..t.len() - 1])
}

fn strip_all_parens(mut t: &[Tok]) -> &[Tok] {
    while let Some(inner) = unwrap_parens(t) {
        t = inner;
    }
    t
}

/// The top-level `AND` parts; `None` if there is a top-level `OR`.
fn conjuncts(t: &[Tok]) -> Option<Vec<&[Tok]>> {
    let mut parts = Vec::new();
    let (mut depth, mut between, mut start) = (0i32, 0, 0);
    for (i, tok) in t.iter().enumerate() {
        match tok {
            Tok::Open | Tok::OpenBracket => depth += 1,
            Tok::Close | Tok::CloseBracket => depth -= 1,
            _ if depth == 0 && is_kw(tok, "or") => return None,
            _ if depth == 0 && is_kw(tok, "between") => between += 1,
            _ if depth == 0 && is_kw(tok, "and") => {
                if between > 0 {
                    between -= 1;
                } else {
                    parts.push(&t[start..i]);
                    start = i + 1;
                }
            }
            _ => {}
        }
    }
    parts.push(&t[start..]);
    Some(parts)
}

#[derive(Clone, Debug)]
enum Lit {
    Num(f64, String),
    Str(String),
}

impl Lit {
    fn text(&self) -> String {
        match self {
            Lit::Num(_, t) | Lit::Str(t) => t.clone(),
        }
    }
}

fn literal(t: &[Tok]) -> Option<Lit> {
    match strip_all_parens(t) {
        [Tok::Num(n)] => Some(Lit::Num(n.parse().ok()?, n.clone())),
        [Tok::Str(s)] => Some(Lit::Str(s.clone())),
        _ => None,
    }
}

fn column<'a>(t: &[Tok], columns: &'a [&'a str]) -> Option<&'a str> {
    let [Tok::Ident(name)] = strip_all_parens(t) else {
        return None;
    };
    let quoted = name.strip_prefix('\u{0}');
    let wanted = quoted.unwrap_or(name);
    columns.iter().copied().find(|c| {
        if quoted.is_some() {
            *c == wanted
        } else {
            c.eq_ignore_ascii_case(wanted)
        }
    })
}

fn list(t: &[Tok]) -> Option<Vec<Lit>> {
    let mut out = Vec::new();
    for part in t.split(|x| *x == Tok::Comma) {
        out.push(literal(part)?);
    }
    (!out.is_empty()).then_some(out)
}

fn atom(t: &[Tok], columns: &[&str], out: &mut BTreeMap<String, Bounds>) -> bool {
    let t = strip_all_parens(t);
    if let Some(parts) = conjuncts(t).filter(|p| p.len() > 1) {
        return parts.into_iter().all(|p| atom(p, columns, out));
    }
    let op_at = t.iter().position(|x| matches!(x, Tok::Op(_)));
    if let Some(i) = op_at
        && let Tok::Op(op) = t[i]
    {
        let (left, right) = (&t[..i], &t[i + 1..]);
        // `col = ANY (ARRAY[...])`
        if op == "="
            && let Some(col) = column(left, columns)
            && let [any, rest @ ..] = right
            && is_kw(any, "any")
            && let [array, Tok::OpenBracket, items @ .., Tok::CloseBracket] = strip_all_parens(rest)
            && is_kw(array, "array")
            && let Some(lits) = list(items)
        {
            out.entry(col.to_owned())
                .or_default()
                .only(lits.iter().map(Lit::text).collect());
            return true;
        }
        let (col, lit, op) = match (column(left, columns), literal(right)) {
            (Some(c), Some(l)) => (c, l, op),
            _ => match (literal(left), column(right, columns)) {
                (Some(l), Some(c)) => (
                    c,
                    l,
                    match op {
                        ">" => "<",
                        ">=" => "<=",
                        "<" => ">",
                        "<=" => ">=",
                        o => o,
                    },
                ),
                _ => return false,
            },
        };
        let b = out.entry(col.to_owned()).or_default();
        return match (op, lit) {
            (">", Lit::Num(v, _)) => {
                b.lower(v, true);
                true
            }
            (">=", Lit::Num(v, _)) => {
                b.lower(v, false);
                true
            }
            ("<", Lit::Num(v, _)) => {
                b.upper(v, true);
                true
            }
            ("<=", Lit::Num(v, _)) => {
                b.upper(v, false);
                true
            }
            ("=", Lit::Num(v, text)) => {
                b.lower(v, false);
                b.upper(v, false);
                b.only(vec![text]);
                true
            }
            ("=", Lit::Str(s)) => {
                b.only(vec![s]);
                true
            }
            _ => false,
        };
    }
    // `col BETWEEN a AND b`
    if let Some(i) = t.iter().position(|x| is_kw(x, "between"))
        && let Some(col) = column(&t[..i], columns)
        && let Some(j) = t.iter().position(|x| is_kw(x, "and"))
        && let (Some(Lit::Num(a, _)), Some(Lit::Num(b, _))) =
            (literal(&t[i + 1..j]), literal(&t[j + 1..]))
    {
        let bounds = out.entry(col.to_owned()).or_default();
        bounds.lower(a, false);
        bounds.upper(b, false);
        return true;
    }
    // `col IN (a, b, c)`
    if let Some(i) = t.iter().position(|x| is_kw(x, "in"))
        && let Some(col) = column(&t[..i], columns)
        && let Some(inner) = unwrap_parens(&t[i + 1..])
        && let Some(lits) = list(inner)
    {
        out.entry(col.to_owned())
            .or_default()
            .only(lits.iter().map(Lit::text).collect());
        return true;
    }
    // `col IS NOT NULL` holds for every generated value that is not NULL.
    if t.len() == 4 && is_kw(&t[1], "is") && is_kw(&t[2], "not") && is_kw(&t[3], "null") {
        return column(&t[..1], columns).is_some();
    }
    false
}

/// What a check constraint says about single columns. `columns` are the column names of the
/// entity.
pub(crate) fn parse_check(expr: &str, columns: &[&str]) -> Parsed {
    // MySQL stores string literals with escaped quotes (`_utf8mb4\'a\'`).
    let tokens = tokenize(&expr.replace("\\'", "'"));
    let mut parsed = Parsed {
        columns: BTreeMap::new(),
        complete: true,
    };
    let Some(parts) = conjuncts(strip_all_parens(&tokens)) else {
        parsed.complete = false;
        return parsed;
    };
    for part in parts {
        if !atom(part, columns, &mut parsed.columns) {
            parsed.complete = false;
        }
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(expr: &str) -> Parsed {
        parse_check(expr, &["total", "status", "qty", "Mixed"])
    }

    #[test]
    fn ranges_and_lists_are_understood() {
        let p = parse("(total >= (0)::numeric)");
        assert!(p.complete);
        assert_eq!(p.columns["total"].lo, Some(0.0));
        assert!(!p.columns["total"].lo_strict);

        let p = parse("qty > 0 AND qty <= 99");
        assert!(p.complete);
        let q = &p.columns["qty"];
        assert_eq!(
            (q.lo, q.lo_strict, q.hi, q.hi_strict),
            (Some(0.0), true, Some(99.0), false)
        );

        let p = parse("((qty >= 1) AND (qty <= 5))");
        assert!(p.complete);
        assert_eq!(p.columns["qty"].hi, Some(5.0));

        let p = parse("qty BETWEEN 3 AND 8");
        assert!(p.complete);
        assert_eq!(
            (p.columns["qty"].lo, p.columns["qty"].hi),
            (Some(3.0), Some(8.0))
        );

        let p = parse("0 < qty");
        assert_eq!(p.columns["qty"].lo, Some(0.0));
        assert!(p.columns["qty"].lo_strict);

        let p = parse("status IN ('new', 'paid')");
        assert_eq!(
            p.columns["status"].values,
            Some(vec!["new".into(), "paid".into()])
        );

        let p = parse(
            "((status)::text = ANY ((ARRAY['new'::character varying, 'paid'::character varying])::text[]))",
        );
        assert!(p.complete, "{p:?}");
        assert_eq!(
            p.columns["status"].values,
            Some(vec!["new".into(), "paid".into()])
        );

        let p =
            parse("(`status` in (_utf8mb4\\'a\\',_utf8mb4\\'b\\')) and (`qty` between 1 and 3)");
        assert!(p.complete, "{p:?}");
        assert_eq!(
            p.columns["status"].values,
            Some(vec!["a".into(), "b".into()])
        );

        let p = parse("qty >= -5 AND \"Mixed\" IS NOT NULL");
        assert!(p.complete);
        assert_eq!(p.columns["qty"].lo, Some(-5.0));
    }

    #[test]
    fn the_rest_is_reported() {
        for expr in [
            "qty > 0 OR status = 'x'",
            "length(status) > 2",
            "qty < total",
            "qty <> 0",
            "status ~ '^a'",
        ] {
            assert!(!parse(expr).complete, "{expr}");
        }
        let p = parse("qty > 0 AND length(status) > 2");
        assert!(!p.complete);
        assert_eq!(p.columns["qty"].lo, Some(0.0));
    }
}
