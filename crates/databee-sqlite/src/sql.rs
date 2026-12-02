//! A small SQL tokenizer and the parts of `CREATE TABLE` and `CREATE INDEX` that the
//! `pragma_*` functions do not report: constraint names, `CHECK` expressions, `AUTOINCREMENT`,
//! column collations, generated expressions, index expressions and predicates. Pure.

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// A bare or quoted identifier or keyword; the text is unquoted.
    Word {
        quoted: bool,
    },
    String,
    Number,
    Punct(char),
}

#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    text: String,
    start: usize,
    end: usize,
}

fn tokenize(sql: &str) -> Vec<Token> {
    let b = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if matches!(c, b'"' | b'`' | b'\'' | b'[') {
            let close = if c == b'[' { b']' } else { c };
            let start = i;
            i += 1;
            let mut text = String::new();
            while i < b.len() {
                if b[i] == close {
                    if close != b']' && b.get(i + 1) == Some(&close) {
                        text.push(close as char);
                        i += 2;
                        continue;
                    }
                    break;
                }
                let ch = sql[i..].chars().next().expect("inside the string");
                text.push(ch);
                i += ch.len_utf8();
            }
            i = (i + 1).min(b.len());
            tokens.push(Token {
                kind: if c == b'\'' {
                    Kind::String
                } else {
                    Kind::Word { quoted: true }
                },
                text,
                start,
                end: i,
            });
        } else if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            tokens.push(Token {
                kind: Kind::Number,
                text: sql[start..i].to_owned(),
                start,
                end: i,
            });
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80) {
                i += 1;
            }
            tokens.push(Token {
                kind: Kind::Word { quoted: false },
                text: sql[start..i].to_owned(),
                start,
                end: i,
            });
        } else {
            tokens.push(Token {
                kind: Kind::Punct(c as char),
                text: (c as char).to_string(),
                start: i,
                end: i + 1,
            });
            i += 1;
        }
    }
    tokens
}

impl Token {
    fn is_word(&self, w: &str) -> bool {
        matches!(self.kind, Kind::Word { quoted: false }) && self.text.eq_ignore_ascii_case(w)
    }

    fn is_punct(&self, p: char) -> bool {
        self.kind == Kind::Punct(p)
    }
}

/// Index of the token after the `)` that closes the `(` at `open`.
fn after_group(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate().skip(open) {
        if t.is_punct('(') {
            depth += 1;
        } else if t.is_punct(')') {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
    }
    tokens.len()
}

/// Splits `tokens` at commas outside parentheses.
fn split_items(tokens: &[Token]) -> Vec<&[Token]> {
    let mut items = Vec::new();
    let mut depth = 0;
    let mut from = 0;
    for (i, t) in tokens.iter().enumerate() {
        if t.is_punct('(') {
            depth += 1;
        } else if t.is_punct(')') {
            depth -= 1;
        } else if t.is_punct(',') && depth == 0 {
            items.push(&tokens[from..i]);
            from = i + 1;
        }
    }
    if from < tokens.len() {
        items.push(&tokens[from..]);
    }
    items
}

/// The source text between `(` and its closing `)` starting at token `open`.
fn group_text<'a>(sql: &'a str, tokens: &[Token], open: usize) -> &'a str {
    let close = after_group(tokens, open) - 1;
    sql[tokens[open].end..tokens[close].start].trim()
}

/// Column names of a parenthesized list starting at token `open`.
fn name_list(tokens: &[Token], open: usize) -> Vec<String> {
    let close = after_group(tokens, open) - 1;
    split_items(&tokens[open + 1..close])
        .into_iter()
        .filter_map(|item| item.first().map(|t| t.text.clone()))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckSql {
    pub name: Option<String>,
    pub expr: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnSql {
    pub name: String,
    pub collation: Option<String>,
    pub autoincrement: bool,
    /// `GENERATED ALWAYS AS (…)` or `AS (…)`: the expression.
    pub generated: Option<String>,
    pub checks: Vec<CheckSql>,
    /// `CONSTRAINT name` in front of `UNIQUE`.
    pub unique_name: Option<String>,
    /// `CONSTRAINT name` in front of `REFERENCES`.
    pub references_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableConstraint {
    Check(CheckSql),
    Unique {
        name: Option<String>,
        columns: Vec<String>,
    },
    PrimaryKey {
        name: Option<String>,
        columns: Vec<String>,
    },
    ForeignKey {
        name: Option<String>,
        columns: Vec<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableSql {
    pub columns: Vec<ColumnSql>,
    pub constraints: Vec<TableConstraint>,
}

/// Parses the body of a `CREATE TABLE` statement; `None` if it has no column list.
pub fn parse_table(sql: &str) -> Option<TableSql> {
    let tokens = tokenize(sql);
    let open = tokens.iter().position(|t| t.is_punct('('))?;
    let close = after_group(&tokens, open) - 1;
    let body = &tokens[open + 1..close];
    let mut out = TableSql::default();
    for item in split_items(body) {
        let Some(first) = item.first() else { continue };
        let table_level = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
            .iter()
            .any(|k| first.is_word(k));
        if table_level {
            if let Some(c) = parse_table_constraint(sql, item) {
                out.constraints.push(c);
            }
        } else {
            out.columns.push(parse_column(sql, item));
        }
    }
    Some(out)
}

fn parse_table_constraint(sql: &str, item: &[Token]) -> Option<TableConstraint> {
    let mut i = 0;
    let mut name = None;
    if item.first()?.is_word("CONSTRAINT") {
        name = Some(item.get(1)?.text.clone());
        i = 2;
    }
    let kw = item.get(i)?;
    let open_at = |from: usize| {
        item.iter()
            .skip(from)
            .position(|t| t.is_punct('('))
            .map(|p| p + from)
    };
    if kw.is_word("CHECK") {
        let open = open_at(i)?;
        Some(TableConstraint::Check(CheckSql {
            name,
            expr: group_text(sql, item, open).to_owned(),
        }))
    } else if kw.is_word("UNIQUE") {
        Some(TableConstraint::Unique {
            name,
            columns: name_list(item, open_at(i)?),
        })
    } else if kw.is_word("PRIMARY") {
        Some(TableConstraint::PrimaryKey {
            name,
            columns: name_list(item, open_at(i)?),
        })
    } else if kw.is_word("FOREIGN") {
        Some(TableConstraint::ForeignKey {
            name,
            columns: name_list(item, open_at(i)?),
        })
    } else {
        None
    }
}

fn parse_column(sql: &str, item: &[Token]) -> ColumnSql {
    let mut col = ColumnSql {
        name: item[0].text.clone(),
        ..ColumnSql::default()
    };
    let mut pending: Option<String> = None;
    let mut i = 1;
    while i < item.len() {
        let t = &item[i];
        if t.is_punct('(') {
            i = after_group(item, i);
            continue;
        }
        if t.is_word("CONSTRAINT") {
            pending = item.get(i + 1).map(|n| n.text.clone());
            i += 2;
            continue;
        }
        if t.is_word("CHECK") && item.get(i + 1).is_some_and(|n| n.is_punct('(')) {
            col.checks.push(CheckSql {
                name: pending.take(),
                expr: group_text(sql, item, i + 1).to_owned(),
            });
            i = after_group(item, i + 1);
            continue;
        }
        if t.is_word("UNIQUE") {
            col.unique_name = pending.take();
        } else if t.is_word("REFERENCES") {
            col.references_name = pending.take();
        } else if t.is_word("AUTOINCREMENT") {
            col.autoincrement = true;
        } else if t.is_word("COLLATE") {
            col.collation = item.get(i + 1).map(|n| n.text.clone());
            i += 2;
            continue;
        } else if t.is_word("AS") && item.get(i + 1).is_some_and(|n| n.is_punct('(')) {
            col.generated = Some(group_text(sql, item, i + 1).to_owned());
            i = after_group(item, i + 1);
            continue;
        } else if t.is_word("DEFAULT") && item.get(i + 1).is_some_and(|n| n.is_punct('(')) {
            i = after_group(item, i + 1);
            continue;
        }
        i += 1;
    }
    col
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexSql {
    /// The text of each key part, without `COLLATE`, `ASC` and `DESC`.
    pub parts: Vec<String>,
    pub predicate: Option<String>,
}

/// Parses `CREATE [UNIQUE] INDEX n ON t (parts) [WHERE …]`.
pub fn parse_index(sql: &str) -> Option<IndexSql> {
    let tokens = tokenize(sql);
    let open = tokens.iter().position(|t| t.is_punct('('))?;
    let close = after_group(&tokens, open) - 1;
    let mut parts = Vec::new();
    for item in split_items(&tokens[open + 1..close]) {
        let mut end = item.len();
        // Trailing ASC, DESC and COLLATE name.
        loop {
            let last = item[..end].last();
            let before = end.checked_sub(2).and_then(|i| item.get(i));
            if last.is_some_and(|t| t.is_word("ASC") || t.is_word("DESC")) {
                end -= 1;
            } else if before.is_some_and(|t| t.is_word("COLLATE")) {
                end -= 2;
            } else {
                break;
            }
        }
        if end == 0 {
            continue;
        }
        let text = sql[item[0].start..item[end - 1].end].trim();
        // One pair of parentheses around the whole part is syntax, not part of the expression.
        let whole = item[0].is_punct('(') && after_group(&item[..end], 0) == end;
        parts.push(
            if whole {
                group_text(sql, &item[..end], 0)
            } else {
                text
            }
            .to_owned(),
        );
    }
    let predicate = tokens[close + 1..]
        .iter()
        .position(|t| t.is_word("WHERE"))
        .map(|w| {
            sql[tokens[close + 1 + w].end..]
                .trim()
                .trim_end_matches(';')
                .trim()
                .to_owned()
        });
    Some(IndexSql { parts, predicate })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_with_constraints() {
        let t = parse_table(
            "CREATE TABLE \"t\" (
               id INTEGER PRIMARY KEY AUTOINCREMENT, -- comment, with comma
               name TEXT COLLATE NOCASE NOT NULL CONSTRAINT name_len CHECK (length(name) > 1),
               a INT, b INT GENERATED ALWAYS AS (a * 2) STORED,
               c INT AS (a + 1),
               d TEXT DEFAULT (lower('X,Y')) CHECK (d <> ''),
               CONSTRAINT uq UNIQUE (a, name),
               CHECK (a > (1 + 2)),
               FOREIGN KEY (a) REFERENCES o (id) ON DELETE CASCADE
             ) STRICT",
        )
        .unwrap();
        assert_eq!(t.columns.len(), 6);
        assert!(t.columns[0].autoincrement);
        assert_eq!(t.columns[1].collation.as_deref(), Some("NOCASE"));
        assert_eq!(
            t.columns[1].checks,
            vec![CheckSql {
                name: Some("name_len".into()),
                expr: "length(name) > 1".into()
            }]
        );
        assert_eq!(t.columns[3].generated.as_deref(), Some("a * 2"));
        assert_eq!(t.columns[4].generated.as_deref(), Some("a + 1"));
        assert_eq!(t.columns[5].checks[0].name, None);
        assert_eq!(t.columns[5].checks[0].expr, "d <> ''");
        assert_eq!(
            t.constraints,
            vec![
                TableConstraint::Unique {
                    name: Some("uq".into()),
                    columns: vec!["a".into(), "name".into()]
                },
                TableConstraint::Check(CheckSql {
                    name: None,
                    expr: "a > (1 + 2)".into()
                }),
                TableConstraint::ForeignKey {
                    name: None,
                    columns: vec!["a".into()]
                },
            ]
        );
    }

    #[test]
    fn quoted_names_and_named_references() {
        let t = parse_table(
            "CREATE TABLE [x y] (\"a b\" INTEGER CONSTRAINT fk_a REFERENCES p(id), `c` TEXT CONSTRAINT u UNIQUE)",
        )
        .unwrap();
        assert_eq!(t.columns[0].name, "a b");
        assert_eq!(t.columns[0].references_name.as_deref(), Some("fk_a"));
        assert_eq!(t.columns[1].unique_name.as_deref(), Some("u"));
    }

    #[test]
    fn index_parts_and_predicate() {
        let i = parse_index(
            "CREATE UNIQUE INDEX i ON t (a COLLATE NOCASE DESC, lower(b), \"c\" ASC) WHERE a > 0 AND b IS NOT NULL",
        )
        .unwrap();
        assert_eq!(i.parts, vec!["a", "lower(b)", "\"c\""]);
        assert_eq!(i.predicate.as_deref(), Some("a > 0 AND b IS NOT NULL"));
        let plain = parse_index("CREATE INDEX i ON t (a)").unwrap();
        assert_eq!(plain.predicate, None);
        let wrapped = parse_index("CREATE INDEX i ON t ((lower(a)), (a) || (b))").unwrap();
        assert_eq!(wrapped.parts, vec!["lower(a)", "(a) || (b)"]);
    }
}
