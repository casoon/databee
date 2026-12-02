//! Translation of simple SQL expressions between dialects. Anything that is not on the short
//! list of safe constructs is refused (the caller reports it as `Manual` and keeps the text).

use databee_model::Dialect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Translated {
    /// The expression in the target dialect; `exact` if it only differs in quoting and case.
    Ok { text: String, exact: bool },
    /// Not translated, with the reason.
    Manual(String),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ExprOptions<'a> {
    /// The column is boolean in the target: the literals `0` and `1` become `false` and `true`.
    pub bool_column: bool,
    /// T-SQL: lower-case names of the text columns of the table (`+` on them concatenates).
    pub text_columns: Option<&'a std::collections::BTreeSet<String>>,
    /// T-SQL: lower-case names of the `bit` columns of the table (`= 1` compares with `true`).
    pub bool_columns: Option<&'a std::collections::BTreeSet<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    Word(String),
    Quoted(String),
    Str(String),
    Num(String),
    Op(String),
    Open,
    Close,
    Comma,
}

pub(crate) fn tokenize(text: &str, from: Dialect) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            c if c.is_whitespace() => i += 1,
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
            '\'' => {
                let mut s = String::new();
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err("unterminated string".into()),
                        Some('\'') if chars.get(i + 1) == Some(&'\'') => {
                            s.push_str("''");
                            i += 2;
                        }
                        Some('\'') => {
                            i += 1;
                            break;
                        }
                        Some('\\') if from == Dialect::Mysql => {
                            return Err("string with a backslash escape".into());
                        }
                        Some(&ch) => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Str(s));
            }
            '`' | '"' | '[' => {
                let close = if c == '[' { ']' } else { c };
                if c == '"' && from == Dialect::Mysql {
                    return Err(
                        "double-quoted text (string or identifier depending on sql_mode)".into(),
                    );
                }
                if c == '[' && !matches!(from, Dialect::Sqlite | Dialect::Mssql) {
                    return Err("unexpected `[`".into());
                }
                let mut s = String::new();
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err("unterminated identifier".into()),
                        Some(&ch) if ch == close => {
                            i += 1;
                            break;
                        }
                        Some(&ch) => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Quoted(s));
            }
            c if c.is_ascii_digit()
                || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) =>
            {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || chars[i] == '.'
                        || ((chars[i] == '+' || chars[i] == '-')
                            && matches!(chars[i - 1], 'e' | 'E')
                            && !chars[start..i].iter().any(|c| matches!(c, 'x' | 'X'))))
                {
                    i += 1;
                }
                let n: String = chars[start..i].iter().collect();
                if n.chars()
                    .any(|c| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E'))
                {
                    return Err(format!("number form `{n}`"));
                }
                out.push(Tok::Num(n));
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
                {
                    i += 1;
                }
                out.push(Tok::Word(chars[start..i].iter().collect()));
            }
            _ => {
                const TWO: &[&str] = &[
                    "<=>", "<=", ">=", "<>", "!=", "==", "||", "&&", "::", "->", "<<", ">>", ":=",
                ];
                let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
                let op = TWO
                    .iter()
                    .find(|o| rest.starts_with(**o))
                    .map(|o| (*o).to_owned())
                    .unwrap_or_else(|| c.to_string());
                i += op.chars().count();
                out.push(Tok::Op(op));
            }
        }
    }
    Ok(out)
}

fn is_simple_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub(crate) fn ident(name: &str, to: Dialect) -> String {
    match to {
        Dialect::Postgres | Dialect::Sqlite => {
            if is_simple_ident(name) {
                name.to_owned()
            } else {
                format!("\"{}\"", name.replace('"', "\"\""))
            }
        }
        Dialect::Mysql => format!("`{}`", name.replace('`', "``")),
        Dialect::Mssql => format!("[{}]", name.replace(']', "]]")),
        // Expressions are never translated into or out of MongoDB.
        Dialect::Mongodb => name.to_owned(),
    }
}

const KEYWORDS: &[&str] = &[
    "and", "or", "not", "is", "null", "true", "false", "in", "between", "case", "when", "then",
    "else", "end",
];
const TIME_KEYWORDS: &[&str] = &["current_timestamp", "current_date", "current_time"];
const REFUSED_WORDS: &[&str] = &[
    "div", "xor", "regexp", "rlike", "binary", "collate", "interval", "escape", "glob", "match",
    "ilike", "similar", "any", "all", "some", "array", "exists", "select", "distinct", "over",
    "like", "using", "row",
];

/// Function names that mean the same in the target; `Some(new)` renames.
fn function(name: &str, from: Dialect, to: Dialect) -> Result<Option<&'static str>, String> {
    let n = name.to_ascii_lowercase();
    let same = |names: &[&str]| names.contains(&n.as_str());
    let common = [
        "lower", "upper", "abs", "coalesce", "nullif", "replace", "trim", "ltrim", "rtrim",
        "round", "ceil", "floor", "sqrt", "md5", "left", "right",
    ];
    if same(&common) {
        return Ok(None);
    }
    let renamed: Option<&'static str> = match (from, to, n.as_str()) {
        (_, _, "now" | "current_timestamp" | "localtimestamp") => None,
        (Dialect::Mysql, Dialect::Postgres, "char_length" | "character_length") => {
            Some("char_length")
        }
        (Dialect::Mysql, Dialect::Postgres, "length" | "octet_length") => Some("octet_length"),
        (Dialect::Mysql, Dialect::Postgres, "ifnull") => Some("coalesce"),
        (Dialect::Mysql, Dialect::Postgres, "uuid") => Some("gen_random_uuid"),
        (Dialect::Mysql, Dialect::Postgres, "greatest") => Some("greatest"),
        (Dialect::Mysql, Dialect::Postgres, "least") => Some("least"),
        (Dialect::Sqlite, Dialect::Postgres, "length") => Some("length"),
        (Dialect::Sqlite, Dialect::Postgres, "ifnull") => Some("coalesce"),
        (Dialect::Sqlite, Dialect::Postgres, "substr" | "substring") => Some("substr"),
        (Dialect::Postgres, Dialect::Mysql, "char_length" | "character_length" | "length") => {
            Some("char_length")
        }
        (Dialect::Postgres, Dialect::Mysql, "gen_random_uuid") => Some("uuid"),
        (Dialect::Postgres, Dialect::Mysql, "greatest") => Some("greatest"),
        (Dialect::Postgres, Dialect::Mysql, "least") => Some("least"),
        (Dialect::Postgres, Dialect::Sqlite, "char_length" | "character_length" | "length") => {
            Some("length")
        }
        (Dialect::Postgres, Dialect::Sqlite, "substr" | "substring") => Some("substr"),
        (Dialect::Mysql, Dialect::Sqlite, "char_length" | "character_length" | "length") => {
            Some("length")
        }
        (Dialect::Sqlite, Dialect::Mysql, "length") => Some("char_length"),
        (Dialect::Sqlite, Dialect::Mysql, "ifnull") => Some("ifnull"),
        (Dialect::Mysql, Dialect::Sqlite, "ifnull") => Some("ifnull"),
        _ => {
            return Err(format!("function `{name}` has no known equivalent in {to}"));
        }
    };
    Ok(renamed)
}

fn cast_type(words: &[Tok], to: Dialect) -> Result<String, String> {
    let text: Vec<String> = words
        .iter()
        .map(|t| match t {
            Tok::Word(w) => Ok(w.to_ascii_lowercase()),
            Tok::Num(n) => Ok(n.clone()),
            Tok::Open => Ok("(".to_owned()),
            Tok::Close => Ok(")".to_owned()),
            Tok::Comma => Ok(",".to_owned()),
            _ => Err("cast to an unusual type".to_owned()),
        })
        .collect::<Result<_, _>>()?;
    let joined = text.join("").replace(' ', "");
    let (base, args) = match joined.split_once('(') {
        Some((b, a)) => (b.to_owned(), format!("({a}")),
        None => (joined.clone(), String::new()),
    };
    let out = match (to, base.as_str()) {
        (Dialect::Postgres, "date") => "date".to_owned(),
        (Dialect::Postgres, "datetime" | "timestamp") => format!("timestamp{args}"),
        (Dialect::Postgres, "time") => format!("time{args}"),
        (Dialect::Postgres, "char" | "varchar" | "text") => {
            if args.is_empty() {
                "text".to_owned()
            } else {
                format!("varchar{args}")
            }
        }
        (Dialect::Postgres, "signed" | "signedinteger") => "bigint".to_owned(),
        (Dialect::Postgres, "decimal" | "numeric") => format!("numeric{args}"),
        (Dialect::Postgres, "json") => "jsonb".to_owned(),
        (Dialect::Postgres, "integer" | "int" | "bigint" | "smallint") => base.clone(),
        (Dialect::Mysql, "date" | "time" | "json") => base.clone(),
        (Dialect::Mysql, "timestamp" | "datetime") => format!("datetime{args}"),
        (Dialect::Mysql, "integer" | "int" | "bigint") => "signed".to_owned(),
        (Dialect::Mysql, "text" | "varchar" | "char") => "char".to_owned(),
        (Dialect::Mysql, "decimal" | "numeric") => format!("decimal{args}"),
        (Dialect::Sqlite, b @ ("integer" | "text" | "real" | "numeric" | "blob")) => b.to_owned(),
        _ => return Err(format!("cast to `{joined}`")),
    };
    Ok(out)
}

struct Translator<'a> {
    toks: &'a [Tok],
    from: Dialect,
    to: Dialect,
}

impl Translator<'_> {
    fn range(&self, mut i: usize, end: usize) -> Result<String, String> {
        let mut out: Vec<String> = Vec::new();
        while i < end {
            match &self.toks[i] {
                Tok::Open => {
                    out.push("(".into());
                    i += 1;
                }
                Tok::Close => {
                    out.push(")".into());
                    i += 1;
                }
                Tok::Comma => {
                    out.push(",".into());
                    i += 1;
                }
                Tok::Num(n) => {
                    // `0000000001` (ZEROFILL) is `1`.
                    let trimmed = n.trim_start_matches('0');
                    let plain = n.len() > 1 && n.chars().all(|c| c.is_ascii_digit());
                    out.push(if plain {
                        if trimmed.is_empty() {
                            "0".to_owned()
                        } else {
                            trimmed.to_owned()
                        }
                    } else {
                        n.clone()
                    });
                    i += 1;
                }
                Tok::Str(s) => {
                    out.push(format!("'{s}'"));
                    i += 1;
                }
                Tok::Quoted(q) => {
                    out.push(ident(q, self.to));
                    i += 1;
                }
                Tok::Op(op) => {
                    let mapped = match (op.as_str(), self.from) {
                        (
                            "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" | "+" | "-" | "*" | "%",
                            _,
                        ) => op.clone(),
                        ("==", Dialect::Sqlite) => "=".to_owned(),
                        ("/", Dialect::Sqlite) if self.to == Dialect::Postgres => op.clone(),
                        ("/", Dialect::Postgres) if self.to == Dialect::Sqlite => op.clone(),
                        ("/", _) => {
                            return Err("division (integer and decimal division differ)".into());
                        }
                        ("||", Dialect::Postgres | Dialect::Sqlite)
                            if self.to != Dialect::Mysql =>
                        {
                            op.clone()
                        }
                        _ => return Err(format!("operator `{op}`")),
                    };
                    out.push(mapped);
                    i += 1;
                }
                Tok::Word(w) => {
                    let lower = w.to_ascii_lowercase();
                    // `_utf8mb4'text'`: a character set introducer.
                    if self.from == Dialect::Mysql
                        && lower.starts_with('_')
                        && matches!(self.toks.get(i + 1), Some(Tok::Str(_)))
                    {
                        i += 1;
                        continue;
                    }
                    if matches!(lower.as_str(), "x" | "b" | "n")
                        && matches!(self.toks.get(i + 1), Some(Tok::Str(_)))
                    {
                        return Err("hex, bit or national string literal".into());
                    }
                    if REFUSED_WORDS.contains(&lower.as_str()) {
                        return Err(format!("`{w}`"));
                    }
                    let call = matches!(self.toks.get(i + 1), Some(Tok::Open))
                        && !KEYWORDS.contains(&lower.as_str());
                    if lower == "cast" && call {
                        let close = self.matching(i + 1)?;
                        let as_at = (i + 2..close)
                            .find(|&k| {
                                self.depth_at(i + 2, k) == 0
                                    && matches!(&self.toks[k], Tok::Word(a) if a.eq_ignore_ascii_case("as"))
                            })
                            .ok_or("cast without AS")?;
                        let inner = self.range(i + 2, as_at)?;
                        let ty = cast_type(&self.toks[as_at + 1..close], self.to)?;
                        out.push(format!("CAST({inner} AS {ty})"));
                        i = close + 1;
                        continue;
                    }
                    // `current_timestamp()` and friends are keywords without parentheses.
                    if call && matches!(self.toks.get(i + 2), Some(Tok::Close)) {
                        let keyword = match lower.as_str() {
                            "now" if self.to == Dialect::Sqlite => Some("CURRENT_TIMESTAMP"),
                            "current_timestamp" => Some("CURRENT_TIMESTAMP"),
                            "localtimestamp" | "localtime" => Some("LOCALTIMESTAMP"),
                            "current_date" | "curdate" => Some("CURRENT_DATE"),
                            "current_time" | "curtime" => Some("CURRENT_TIME"),
                            _ => None,
                        };
                        if let Some(k) = keyword {
                            out.push(k.into());
                            i += 3;
                            continue;
                        }
                    }
                    if call {
                        let name = function(w, self.from, self.to)?;
                        out.push(match name {
                            Some(n) => n.to_owned(),
                            None => lower.clone(),
                        });
                        i += 1;
                        continue;
                    }
                    if TIME_KEYWORDS.contains(&lower.as_str()) {
                        out.push(lower.to_ascii_uppercase());
                    } else if KEYWORDS.contains(&lower.as_str()) {
                        out.push(lower);
                    } else if matches!(self.toks.get(i + 1), Some(Tok::Str(_))) {
                        return Err(format!("typed literal `{w}`"));
                    } else {
                        // A column name.
                        out.push(ident(w, self.to));
                    }
                    i += 1;
                }
            }
        }
        // `is not` before anything but `null` is not portable.
        let mut text = String::new();
        for (n, piece) in out.iter().enumerate() {
            let tight_before = matches!(piece.as_str(), ")" | ",")
                || (piece == "(" && n > 0 && is_name(&out[n - 1]));
            let tight_after = n > 0 && out[n - 1] == "(";
            if n > 0 && !tight_before && !tight_after {
                text.push(' ');
            }
            text.push_str(piece);
        }
        Ok(text)
    }

    fn matching(&self, open: usize) -> Result<usize, String> {
        let mut depth = 0;
        for (k, t) in self.toks.iter().enumerate().skip(open) {
            match t {
                Tok::Open => depth += 1,
                Tok::Close => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(k);
                    }
                }
                _ => {}
            }
        }
        Err("unbalanced parentheses".into())
    }

    fn depth_at(&self, from: usize, to: usize) -> i32 {
        self.toks[from..to].iter().fold(0, |d, t| match t {
            Tok::Open => d + 1,
            Tok::Close => d - 1,
            _ => d,
        })
    }
}

fn is_name(piece: &str) -> bool {
    piece
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
        && !matches!(
            piece,
            "and" | "or" | "not" | "in" | "is" | "between" | "when" | "then" | "else" | "case"
        )
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '`' | '"'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Translates `text` from `from` to `to`.
pub fn translate(text: &str, from: Dialect, to: Dialect, opts: ExprOptions<'_>) -> Translated {
    if from == Dialect::Mssql && to == Dialect::Postgres {
        return crate::tsql::translate(text, opts);
    }
    let toks = match tokenize(text, from) {
        Ok(t) => t,
        Err(e) => return Translated::Manual(e),
    };
    if toks.is_empty() {
        return Translated::Manual("empty expression".into());
    }
    if opts.bool_column
        && let [Tok::Num(n)] = toks.as_slice()
    {
        match n.as_str() {
            "0" => {
                return Translated::Ok {
                    text: "false".into(),
                    exact: false,
                };
            }
            "1" => {
                return Translated::Ok {
                    text: "true".into(),
                    exact: false,
                };
            }
            other => {
                return Translated::Manual(format!(
                    "`{other}` is neither 0 nor 1 for a boolean column"
                ));
            }
        }
    }
    let t = Translator {
        toks: &toks,
        from,
        to,
    };
    if t.depth_at(0, toks.len()) != 0 {
        return Translated::Manual("unbalanced parentheses".into());
    }
    match t.range(0, toks.len()) {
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

    fn my_pg(text: &str) -> Translated {
        translate(
            text,
            Dialect::Mysql,
            Dialect::Postgres,
            ExprOptions::default(),
        )
    }

    fn ok(text: &str, exact: bool) -> Translated {
        Translated::Ok {
            text: text.to_owned(),
            exact,
        }
    }

    #[test]
    fn mysql_to_postgres_common_expressions() {
        assert_eq!(my_pg("CURRENT_TIMESTAMP"), ok("CURRENT_TIMESTAMP", true));
        assert_eq!(my_pg("now()"), ok("now()", true));
        assert_eq!(
            my_pg("current_timestamp(6)"),
            ok("current_timestamp(6)", true)
        );
        assert_eq!(my_pg("current_timestamp()"), ok("CURRENT_TIMESTAMP", false));
        assert_eq!(my_pg("curdate()"), ok("CURRENT_DATE", false));
        assert_eq!(my_pg("`price` >= 0"), ok("price >= 0", true));
        assert_eq!(
            my_pg("char_length(`sku`) > 2"),
            ok("char_length(sku) > 2", true)
        );
        assert_eq!(
            my_pg("length(`sku`) > 2"),
            ok("octet_length(sku) > 2", false)
        );
        assert_eq!(my_pg("lower(`actor`)"), ok("lower(actor)", true));
        assert_eq!(my_pg("`price` * 1.19"), ok("price * 1.19", true));
        assert_eq!(my_pg("'DE'"), ok("'DE'", true));
        assert_eq!(my_pg("_utf8mb4'abc'"), ok("'abc'", false));
        assert_eq!(my_pg("0.00"), ok("0.00", true));
        assert_eq!(
            my_pg("`a` is not null and `b` in (1, 2)"),
            ok("a is not null and b in (1, 2)", true)
        );
        assert_eq!(
            my_pg("CAST('2020-01-01' AS DATE)"),
            ok("CAST('2020-01-01' AS date)", true)
        );
        assert_eq!(my_pg("uuid()"), ok("gen_random_uuid()", false));
        assert_eq!(my_pg("ifnull(`a`, 0)"), ok("coalesce(a, 0)", false));
    }

    #[test]
    fn mysql_to_postgres_refuses_what_is_not_safe() {
        for text in [
            "`a` / 2",
            "`a` <=> `b`",
            "`a` regexp 'x'",
            "json_valid(`doc`)",
            "`a` like 'x%'",
            "if(`a`, 1, 2)",
            "'a\\'b'",
            "0x1F",
            "`a` || `b`",
            "`a` div 2",
            "date_add(`d`, interval 1 day)",
            "(`a`",
        ] {
            assert!(
                matches!(my_pg(text), Translated::Manual(_)),
                "{text}: {:?}",
                my_pg(text)
            );
        }
    }

    #[test]
    fn now_for_sqlite() {
        let q = |s: &str| {
            translate(
                s,
                Dialect::Postgres,
                Dialect::Sqlite,
                ExprOptions::default(),
            )
        };
        assert_eq!(q("now()"), ok("CURRENT_TIMESTAMP", false));
        assert_eq!(q("CURRENT_TIMESTAMP"), ok("CURRENT_TIMESTAMP", true));
    }

    #[test]
    fn zerofill_literals_lose_their_zeros() {
        assert_eq!(my_pg("0000000001"), ok("1", false));
        assert_eq!(my_pg("0"), ok("0", true));
        assert_eq!(my_pg("0.5"), ok("0.5", true));
    }

    #[test]
    fn boolean_literals() {
        let b = ExprOptions {
            bool_column: true,
            ..ExprOptions::default()
        };
        assert_eq!(
            translate("1", Dialect::Mysql, Dialect::Postgres, b),
            ok("true", false)
        );
        assert_eq!(
            translate("0", Dialect::Mysql, Dialect::Postgres, b),
            ok("false", false)
        );
        assert!(matches!(
            translate("2", Dialect::Mysql, Dialect::Postgres, b),
            Translated::Manual(_)
        ));
    }

    #[test]
    fn sqlite_to_postgres() {
        let t = |s: &str| {
            translate(
                s,
                Dialect::Sqlite,
                Dialect::Postgres,
                ExprOptions::default(),
            )
        };
        assert_eq!(t("(lower('Untitled'))"), ok("(lower('Untitled'))", true));
        assert_eq!(t("price >= 0"), ok("price >= 0", true));
        assert_eq!(t("length(sku) > 2"), ok("length(sku) > 2", true));
        assert_eq!(t("\"a\" == 1"), ok("a = 1", false));
        assert_eq!(t("a / 2"), ok("a / 2", true));
        assert!(matches!(t("datetime('now')"), Translated::Manual(_)));
        assert!(matches!(t("a glob 'x*'"), Translated::Manual(_)));
        assert!(matches!(t("a like 'x%'"), Translated::Manual(_)));
    }

    #[test]
    fn postgres_to_mysql_and_sqlite() {
        let m = |s: &str| translate(s, Dialect::Postgres, Dialect::Mysql, ExprOptions::default());
        let q = |s: &str| {
            translate(
                s,
                Dialect::Postgres,
                Dialect::Sqlite,
                ExprOptions::default(),
            )
        };
        assert_eq!(m("price >= 0"), ok("`price` >= 0", true));
        assert_eq!(m("\"Price\" >= 0"), ok("`Price` >= 0", true));
        assert_eq!(m("length(sku) > 2"), ok("char_length(`sku`) > 2", false));
        assert_eq!(q("length(sku) > 2"), ok("length(sku) > 2", true));
        assert_eq!(q("a || b"), ok("a || b", true));
        assert!(matches!(m("a || b"), Translated::Manual(_)));
        assert!(matches!(m("(price)::numeric >= 0"), Translated::Manual(_)));
        assert!(matches!(q("a ~ 'x'"), Translated::Manual(_)));
        assert!(matches!(q("a ilike 'x'"), Translated::Manual(_)));
    }
}
