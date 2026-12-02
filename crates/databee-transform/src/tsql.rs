//! T-SQL expressions (checks, defaults, computed columns, index filters) to PostgreSQL.
//!
//! The text is read into a small tree (groups and calls) and written again with a positive
//! list of functions and operators; anything else is `Manual` with the reason.

use std::collections::BTreeSet;

use databee_model::Dialect;

use crate::expr::{ExprOptions, Tok, Translated, ident, tokenize};

#[derive(Clone, Debug)]
enum Node {
    Tok(Tok),
    /// `( … )`; commas of an `IN` list stay inside as tokens.
    Group(Vec<Node>),
    Call {
        name: String,
        args: Vec<Vec<Node>>,
    },
}

const KEYWORDS: &[&str] = &[
    "and", "or", "not", "is", "null", "in", "between", "case", "when", "then", "else", "end",
];

const REFUSED_WORDS: &[&str] = &[
    "like", "collate", "exists", "select", "any", "all", "some", "over", "distinct", "escape",
    "contains", "freetext", "top", "from", "where", "cross", "apply",
];

/// Functions whose result is text; `+` next to one concatenates.
const STRING_FUNCTIONS: &[&str] = &[
    "lower",
    "upper",
    "ltrim",
    "rtrim",
    "trim",
    "replace",
    "left",
    "right",
    "substring",
    "reverse",
    "concat",
];

fn parse(toks: &[Tok]) -> Result<Vec<Node>, String> {
    let mut i = 0;
    let nodes = parse_seq(toks, &mut i)?;
    if i != toks.len() {
        return Err("unbalanced parentheses".into());
    }
    Ok(nodes)
}

/// Reads up to a closing parenthesis (not consumed) or the end.
fn parse_seq(toks: &[Tok], i: &mut usize) -> Result<Vec<Node>, String> {
    let mut out = Vec::new();
    while *i < toks.len() {
        match &toks[*i] {
            Tok::Close => return Ok(out),
            Tok::Open => {
                *i += 1;
                let inner = parse_seq(toks, i)?;
                if !matches!(toks.get(*i), Some(Tok::Close)) {
                    return Err("unbalanced parentheses".into());
                }
                *i += 1;
                out.push(Node::Group(inner));
            }
            Tok::Word(w) | Tok::Quoted(w)
                if matches!(toks.get(*i + 1), Some(Tok::Open))
                    && !(matches!(&toks[*i], Tok::Word(_))
                        && KEYWORDS.contains(&w.to_ascii_lowercase().as_str())) =>
            {
                let name = w.to_ascii_lowercase();
                *i += 2;
                let inner = parse_seq(toks, i)?;
                if !matches!(toks.get(*i), Some(Tok::Close)) {
                    return Err("unbalanced parentheses".into());
                }
                *i += 1;
                let mut args: Vec<Vec<Node>> = vec![Vec::new()];
                for n in inner {
                    if matches!(n, Node::Tok(Tok::Comma)) {
                        args.push(Vec::new());
                    } else {
                        args.last_mut().expect("one argument").push(n);
                    }
                }
                if args.len() == 1 && args[0].is_empty() {
                    args.clear();
                }
                out.push(Node::Call { name, args });
            }
            other => {
                out.push(Node::Tok(other.clone()));
                *i += 1;
            }
        }
    }
    Ok(out)
}

struct Cx<'a> {
    text: Option<&'a BTreeSet<String>>,
    bools: Option<&'a BTreeSet<String>>,
}

impl Cx<'_> {
    fn is_text(&self, name: &str) -> bool {
        self.text
            .is_some_and(|s| s.contains(&name.to_ascii_lowercase()))
    }

    fn is_bool(&self, name: &str) -> bool {
        self.bools
            .is_some_and(|s| s.contains(&name.to_ascii_lowercase()))
    }
}

fn pg_ident(name: &str) -> String {
    ident(name, Dialect::Postgres)
}

fn column_name(n: &Node) -> Option<&str> {
    match n {
        Node::Tok(Tok::Word(w)) if !KEYWORDS.contains(&w.to_ascii_lowercase().as_str()) => {
            Some(w.as_str())
        }
        Node::Tok(Tok::Quoted(q)) => Some(q.as_str()),
        _ => None,
    }
}

/// `0` or `1` as a number, also in parentheses.
fn bit_literal(n: &Node) -> Option<bool> {
    match n {
        Node::Tok(Tok::Num(v)) if v == "0" => Some(false),
        Node::Tok(Tok::Num(v)) if v == "1" => Some(true),
        Node::Group(inner) if inner.len() == 1 => bit_literal(&inner[0]),
        _ => None,
    }
}

fn is_compare(n: &Node) -> bool {
    matches!(n, Node::Tok(Tok::Op(o)) if matches!(o.as_str(), "=" | "<>" | "!="))
}

/// A boundary of an operand of `+`: operators of lower precedence and the logical words.
fn is_boundary(n: &Node) -> bool {
    match n {
        Node::Tok(Tok::Op(o)) => matches!(
            o.as_str(),
            "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" | "+" | "-"
        ),
        Node::Tok(Tok::Word(w)) => matches!(
            w.to_ascii_lowercase().as_str(),
            "and" | "or" | "not" | "is" | "in" | "between" | "when" | "then" | "else" | "case"
        ),
        Node::Tok(Tok::Comma) => true,
        _ => false,
    }
}

fn is_char_type(nodes: &[Node]) -> bool {
    match nodes.first() {
        Some(Node::Call { name, .. }) | Some(Node::Tok(Tok::Word(name))) => matches!(
            name.to_ascii_lowercase().as_str(),
            "varchar" | "nvarchar" | "char" | "nchar"
        ),
        _ => false,
    }
}

fn as_position(arg: &[Node]) -> Option<usize> {
    arg.iter()
        .position(|n| matches!(n, Node::Tok(Tok::Word(w)) if w.eq_ignore_ascii_case("as")))
}

fn stringish(nodes: &[Node], cx: &Cx<'_>) -> bool {
    nodes.iter().any(|n| match n {
        Node::Tok(Tok::Str(_)) => true,
        Node::Tok(_) => column_name(n).is_some_and(|c| cx.is_text(c)),
        Node::Group(inner) => stringish(inner, cx),
        Node::Call { name, args } => match name.as_str() {
            "cast" => args
                .first()
                .and_then(|a| as_position(a).map(|p| is_char_type(&a[p + 1..])))
                .unwrap_or(false),
            "convert" => args.first().is_some_and(|a| is_char_type(a)),
            "isnull" | "coalesce" | "nullif" | "iif" => args.iter().any(|a| stringish(a, cx)),
            other => STRING_FUNCTIONS.contains(&other),
        },
    })
}

/// A type name with its arguments as PostgreSQL spells it.
fn type_of(nodes: &[Node]) -> Result<String, String> {
    let (name, args): (String, Vec<String>) = match nodes {
        [Node::Tok(Tok::Word(w) | Tok::Quoted(w))] => (w.to_ascii_lowercase(), Vec::new()),
        [Node::Call { name, args }] => {
            let mut out = Vec::new();
            for a in args {
                match a.as_slice() {
                    [Node::Tok(Tok::Num(n))] => out.push(n.clone()),
                    [Node::Tok(Tok::Word(w))] => out.push(w.to_ascii_lowercase()),
                    _ => return Err("cast to an unusual type".into()),
                }
            }
            (name.clone(), out)
        }
        _ => return Err("cast to an unusual type".into()),
    };
    let varchar = || match args.first().map(String::as_str) {
        Some("max") | None => "text".to_owned(),
        Some(n) => format!("varchar({n})"),
    };
    Ok(match name.as_str() {
        "int" | "integer" => "integer".into(),
        "bigint" => "bigint".into(),
        "smallint" | "tinyint" => "smallint".into(),
        "bit" => "boolean".into(),
        "decimal" | "numeric" | "dec" => match args.as_slice() {
            [] => "numeric(18,0)".into(),
            [p] => format!("numeric({p},0)"),
            [p, s] => format!("numeric({p},{s})"),
            _ => return Err("cast to an unusual type".into()),
        },
        "float" => "double precision".into(),
        "real" => "real".into(),
        "money" => "numeric(19,4)".into(),
        "smallmoney" => "numeric(10,4)".into(),
        "varchar" | "nvarchar" => varchar(),
        "char" | "nchar" => match args.first().map(String::as_str) {
            Some("max") => "text".into(),
            Some(n) => format!("character({n})"),
            None => "character(1)".into(),
        },
        "date" => "date".into(),
        "time" => "time".into(),
        "datetime" | "datetime2" | "smalldatetime" => "timestamp".into(),
        "datetimeoffset" => "timestamptz".into(),
        "uniqueidentifier" => "uuid".into(),
        "varbinary" | "binary" => "bytea".into(),
        "xml" => "xml".into(),
        other => return Err(format!("cast to the type `{other}`")),
    })
}

fn is_integer_pg(ty: &str) -> bool {
    matches!(ty, "integer" | "bigint" | "smallint")
}

/// An expression that may hold a fraction: SQL Server cuts it off on `CONVERT(int, …)`,
/// PostgreSQL rounds.
fn may_have_fraction(nodes: &[Node]) -> bool {
    nodes.iter().any(|n| match n {
        Node::Tok(Tok::Op(o)) => matches!(o.as_str(), "*" | "/" | "+" | "-"),
        Node::Tok(Tok::Num(v)) => v.contains('.'),
        Node::Group(inner) => may_have_fraction(inner),
        Node::Call { name, args } => {
            matches!(name.as_str(), "round" | "power" | "sqrt")
                || args.iter().any(|a| may_have_fraction(a))
        }
        _ => false,
    })
}

fn cast_to(inner: &[Node], ty: &str, cx: &Cx<'_>) -> Result<String, String> {
    let value = render(inner, cx)?;
    if is_integer_pg(ty) && may_have_fraction(inner) {
        Ok(format!("CAST(trunc({value}) AS {ty})"))
    } else {
        Ok(format!("CAST({value} AS {ty})"))
    }
}

fn no_args(name: &str, args: &[Vec<Node>]) -> Result<(), String> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("`{name}` with arguments"))
    }
}

fn call(name: &str, args: &[Vec<Node>], cx: &Cx<'_>) -> Result<String, String> {
    let list = |min: usize, max: usize| -> Result<Vec<String>, String> {
        if args.len() < min || args.len() > max {
            return Err(format!("`{name}` with {} arguments", args.len()));
        }
        args.iter().map(|a| render(a, cx)).collect()
    };
    Ok(match name {
        "getdate" | "sysdatetime" => {
            no_args(name, args)?;
            "LOCALTIMESTAMP".into()
        }
        "sysdatetimeoffset" => {
            no_args(name, args)?;
            "CURRENT_TIMESTAMP".into()
        }
        "getutcdate" | "sysutcdatetime" => {
            no_args(name, args)?;
            "(CURRENT_TIMESTAMP AT TIME ZONE 'UTC')".into()
        }
        "newid" | "newsequentialid" => {
            no_args(name, args)?;
            "gen_random_uuid()".into()
        }
        "len" => format!("length(rtrim({}))", list(1, 1)?[0]),
        "isnull" => format!("coalesce({})", list(2, 2)?.join(", ")),
        "coalesce" => format!("coalesce({})", list(1, usize::MAX)?.join(", ")),
        "nullif" | "replace" | "left" | "right" | "power" => {
            format!("{name}({})", list(2, 3)?.join(", "))
        }
        "lower" | "upper" | "ltrim" | "rtrim" | "abs" | "sqrt" | "floor" | "reverse" | "trim" => {
            format!("{name}({})", list(1, 1)?[0])
        }
        "ceiling" => format!("ceil({})", list(1, 1)?[0]),
        "round" => {
            if args.len() == 3 {
                return Err("`round` with the truncation argument".into());
            }
            format!("round({})", list(2, 2)?.join(", "))
        }
        "concat" => format!("concat({})", list(2, usize::MAX)?.join(", ")),
        "substring" => {
            let a = list(3, 3)?;
            format!("substring({}, {}, {})", a[0], a[1], a[2])
        }
        "charindex" => {
            let a = list(2, 2)?;
            format!("strpos({}, {})", a[1], a[0])
        }
        "year" | "month" | "day" => format!(
            "CAST(EXTRACT({} FROM {}) AS integer)",
            name.to_ascii_uppercase(),
            list(1, 1)?[0]
        ),
        "iif" => {
            let a = list(3, 3)?;
            format!("CASE WHEN {} THEN {} ELSE {} END", a[0], a[1], a[2])
        }
        "cast" => {
            let [arg] = args else {
                return Err("`cast` without AS".into());
            };
            let at = as_position(arg).ok_or("`cast` without AS")?;
            cast_to(&arg[..at], &type_of(&arg[at + 1..])?, cx)?
        }
        "convert" => {
            if args.len() != 2 {
                return Err("`convert` with a style".into());
            }
            cast_to(&args[1], &type_of(&args[0])?, cx)?
        }
        other => {
            return Err(format!(
                "function `{other}` has no known equivalent in postgres"
            ));
        }
    })
}

fn compare_op(nodes: &[Node], at: usize) -> &str {
    match &nodes[at] {
        Node::Tok(Tok::Op(op)) if op == "=" => "=",
        _ => "<>",
    }
}

fn render(nodes: &[Node], cx: &Cx<'_>) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < nodes.len() {
        // `bit_column = 1`: PostgreSQL compares a boolean with a boolean.
        if let Some(name) = column_name(&nodes[i])
            && cx.is_bool(name)
            && nodes.get(i + 1).is_some_and(is_compare)
            && let Some(v) = nodes.get(i + 2).and_then(bit_literal)
        {
            out.push(pg_ident(name));
            out.push(compare_op(nodes, i + 1).into());
            out.push(v.to_string());
            i += 3;
            continue;
        }
        if let Some(v) = bit_literal(&nodes[i])
            && nodes.get(i + 1).is_some_and(is_compare)
            && let Some(name) = nodes.get(i + 2).and_then(column_name)
            && cx.is_bool(name)
        {
            out.push(v.to_string());
            out.push(compare_op(nodes, i + 1).into());
            out.push(pg_ident(name));
            i += 3;
            continue;
        }
        match &nodes[i] {
            Node::Group(inner) => out.push(format!("({})", render(inner, cx)?)),
            Node::Call { name, args } => out.push(call(name, args, cx)?),
            Node::Tok(Tok::Comma) => out.push(",".into()),
            Node::Tok(Tok::Num(n)) => out.push(n.clone()),
            Node::Tok(Tok::Str(s)) => out.push(format!("'{s}'")),
            Node::Tok(Tok::Quoted(q)) => out.push(pg_ident(q)),
            Node::Tok(Tok::Op(op)) => match op.as_str() {
                "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" | "-" | "*" | "/" | "%" | "&" | "|" => {
                    out.push(op.clone());
                }
                "+" => {
                    let mut start = i;
                    while start > 0 && !is_boundary(&nodes[start - 1]) {
                        start -= 1;
                    }
                    let mut end = i + 1;
                    while end < nodes.len() && !is_boundary(&nodes[end]) {
                        end += 1;
                    }
                    let concat =
                        stringish(&nodes[start..i], cx) || stringish(&nodes[i + 1..end], cx);
                    out.push(if concat { "||".into() } else { "+".into() });
                }
                other => return Err(format!("operator `{other}`")),
            },
            Node::Tok(Tok::Word(w)) => {
                let lower = w.to_ascii_lowercase();
                if lower == "n" && matches!(nodes.get(i + 1), Some(Node::Tok(Tok::Str(_)))) {
                    i += 1;
                    continue;
                }
                if REFUSED_WORDS.contains(&lower.as_str()) {
                    return Err(format!("`{w}`"));
                }
                if lower == "current_timestamp" {
                    out.push("LOCALTIMESTAMP".into());
                } else if KEYWORDS.contains(&lower.as_str()) {
                    out.push(lower);
                } else if matches!(nodes.get(i + 1), Some(Node::Tok(Tok::Str(_)))) {
                    return Err(format!("typed literal `{w}`"));
                } else {
                    out.push(pg_ident(w));
                }
            }
            Node::Tok(Tok::Open | Tok::Close) => return Err("unbalanced parentheses".into()),
        }
        i += 1;
    }
    let mut text = String::new();
    for (n, piece) in out.iter().enumerate() {
        if n > 0 && piece != "," {
            text.push(' ');
        }
        text.push_str(piece);
    }
    Ok(text)
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '[' | ']' | '"'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Strips every pair of parentheses that encloses the whole text (`((0))`, `(getdate())`).
pub(crate) fn unwrap_parens(text: &str) -> &str {
    let mut t = text.trim();
    loop {
        let inner = databee_mssql::strip_outer_parens(t);
        if inner == t {
            return t;
        }
        t = inner;
    }
}

pub(crate) fn translate(text: &str, opts: ExprOptions<'_>) -> Translated {
    let toks = match tokenize(text, Dialect::Mssql) {
        Ok(t) => t,
        Err(e) => return Translated::Manual(e),
    };
    if toks.is_empty() {
        return Translated::Manual("empty expression".into());
    }
    if opts.bool_column
        && let [Tok::Num(n)] = toks.as_slice()
    {
        return match n.as_str() {
            "0" => Translated::Ok {
                text: "false".into(),
                exact: false,
            },
            "1" => Translated::Ok {
                text: "true".into(),
                exact: false,
            },
            other => {
                Translated::Manual(format!("`{other}` is neither 0 nor 1 for a boolean column"))
            }
        };
    }
    let nodes = match parse(&toks) {
        Ok(n) => n,
        Err(e) => return Translated::Manual(e),
    };
    let cx = Cx {
        text: opts.text_columns,
        bools: opts.bool_columns,
    };
    match render(&nodes, &cx) {
        Ok(out) => {
            let exact = normalize(&out) == normalize(text);
            Translated::Ok { text: out, exact }
        }
        Err(e) => Translated::Manual(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tr(text: &str) -> Translated {
        translate(text, ExprOptions::default())
    }

    fn ok(text: &str) -> String {
        match tr(text) {
            Translated::Ok { text, .. } => text,
            Translated::Manual(why) => panic!("{text}: {why}"),
        }
    }

    #[test]
    fn checks_and_filters() {
        assert_eq!(ok("[price]>=(0)"), "price >= (0)");
        assert_eq!(ok("len([sku])>(2)"), "length(rtrim(sku)) > (2)");
        assert_eq!(
            ok("[status]='shipped' OR [status]='paid' OR [status]='new'"),
            "status = 'shipped' or status = 'paid' or status = 'new'"
        );
        assert_eq!(ok("[display_name] IS NOT NULL"), "display_name is not null");
        assert_eq!(ok("[Qty] IN (1, 2)"), "\"Qty\" in (1, 2)");
    }

    #[test]
    fn functions_and_defaults() {
        assert_eq!(ok("getdate()"), "LOCALTIMESTAMP");
        assert_eq!(
            ok("sysutcdatetime()"),
            "(CURRENT_TIMESTAMP AT TIME ZONE 'UTC')"
        );
        assert_eq!(ok("newid()"), "gen_random_uuid()");
        assert_eq!(ok("newsequentialid()"), "gen_random_uuid()");
        assert_eq!(ok("isnull([a], N'x')"), "coalesce(a, 'x')");
        assert_eq!(
            ok("iif([a] > 0, 1, 2)"),
            "CASE WHEN a > 0 THEN 1 ELSE 2 END"
        );
        assert_eq!(
            ok("CONVERT([decimal](10,2),[price]*(1.19))"),
            "CAST(price * (1.19) AS numeric(10,2))"
        );
        assert_eq!(
            ok("CONVERT([int],[price]*(100))"),
            "CAST(trunc(price * (100)) AS integer)"
        );
        assert_eq!(ok("CAST([a] AS nvarchar(20))"), "CAST(a AS varchar(20))");
        assert_eq!(ok("CAST([a] AS varchar(max))"), "CAST(a AS text)");
    }

    #[test]
    fn plus_concatenates_strings() {
        let mut text = BTreeSet::new();
        text.insert("first".to_owned());
        let opts = ExprOptions {
            text_columns: Some(&text),
            ..ExprOptions::default()
        };
        let t = |s: &str| match translate(s, opts) {
            Translated::Ok { text, .. } => text,
            Translated::Manual(why) => panic!("{why}"),
        };
        assert_eq!(t("[first]+N' '+[first]"), "first || ' ' || first");
        assert_eq!(
            t("'a'+CONVERT(varchar(5),[n])"),
            "'a' || CAST(n AS varchar(5))"
        );
        assert_eq!(t("[n]+1"), "n + 1");
    }

    #[test]
    fn bit_columns_compare_with_booleans() {
        let mut bools = BTreeSet::new();
        bools.insert("is_active".to_owned());
        let opts = ExprOptions {
            bool_columns: Some(&bools),
            ..ExprOptions::default()
        };
        assert_eq!(
            translate("[is_active]=(1)", opts),
            Translated::Ok {
                text: "is_active = true".into(),
                exact: false
            }
        );
    }

    #[test]
    fn refuses_what_is_not_safe() {
        for text in [
            "[a] LIKE 'x%'",
            "dbo.fn([a])",
            "datediff(day, [a], [b]) > 1",
            "TRY_CAST([a] AS int)",
            "CONVERT(varchar(10), [d], 121)",
            "[a] ^ 2",
            "@x > 1",
            "([a]",
            "0x1F",
            "[a] COLLATE Latin1_General_BIN",
        ] {
            assert!(
                matches!(tr(text), Translated::Manual(_)),
                "{text}: {:?}",
                tr(text)
            );
        }
    }

    #[test]
    fn parentheses_around_a_default_are_removed() {
        assert_eq!(unwrap_parens("((0))"), "0");
        assert_eq!(unwrap_parens("(N'x')"), "N'x'");
        assert_eq!(unwrap_parens("(getdate())"), "getdate()");
        assert_eq!(unwrap_parens("(1)+(2)"), "(1)+(2)");
    }
}
