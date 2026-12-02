//! Lexer and parser for the supported DBML subset.

use std::collections::BTreeMap;

use databee_model::{Diagnostic, Severity};

pub const UNSUPPORTED: &str = "DB-DBML-001";
pub const SYNTAX: &str = "DB-DBML-002";

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    /// `"..."`: a quoted identifier (or a type phrase).
    Quoted(String),
    /// `'...'` or `'''...'''`
    Str(String),
    /// `` `...` ``
    Expr(String),
    Num(String),
    /// `<>`
    NotEqual,
    P(char),
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    line: usize,
    col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

#[derive(Debug)]
pub struct Syntax {
    pos: Pos,
    message: String,
}

type PResult<T> = Result<T, Syntax>;

fn syntax(line: usize, col: usize, message: impl Into<String>) -> Syntax {
    Syntax {
        pos: Pos { line, col },
        message: message.into(),
    }
}

struct Lexer<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    line: usize,
    col: usize,
}

impl Lexer<'_> {
    fn bump(&mut self) -> Option<char> {
        let c = self.chars.next()?;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn peek(&mut self) -> Option<char> {
        self.chars.peek().copied()
    }

    /// Text up to the closing `quote`; backslash escapes the next character.
    fn quoted(&mut self, quote: char, start: (usize, usize)) -> PResult<String> {
        let mut out = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(syntax(
                        start.0,
                        start.1,
                        "unterminated string or identifier",
                    ));
                }
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(c) => out.push(c),
                    None => {}
                },
                Some(c) if c == quote => return Ok(out),
                Some(c) => out.push(c),
            }
        }
    }

    fn triple(&mut self, start: (usize, usize)) -> PResult<String> {
        let mut raw = String::new();
        loop {
            match self.bump() {
                None => return Err(syntax(start.0, start.1, "unterminated string")),
                Some('\'') if self.peek() == Some('\'') => {
                    self.bump();
                    if self.peek() == Some('\'') {
                        self.bump();
                        break;
                    }
                    raw.push_str("''");
                }
                Some(c) => raw.push(c),
            }
        }
        Ok(dedent(&raw))
    }
}

/// Strips a leading newline, the common indentation and trailing blank space.
fn dedent(raw: &str) -> String {
    let raw = raw.strip_prefix('\n').unwrap_or(raw);
    let indent = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = raw
        .lines()
        .map(|l| {
            if l.len() >= indent {
                &l[indent..]
            } else {
                l.trim_start()
            }
        })
        .collect();
    lines.join("\n").trim_end().to_owned()
}

fn lex(text: &str) -> PResult<Vec<Token>> {
    let mut lx = Lexer {
        chars: text.chars().peekable(),
        line: 1,
        col: 1,
    };
    let mut out = Vec::new();
    while let Some(c) = lx.peek() {
        let (line, col) = (lx.line, lx.col);
        let mut push = |tok: Tok| out.push(Token { tok, line, col });
        match c {
            c if c.is_whitespace() => {
                lx.bump();
            }
            '/' => {
                lx.bump();
                match lx.bump() {
                    Some('/') => {
                        while lx.peek().is_some_and(|c| c != '\n') {
                            lx.bump();
                        }
                    }
                    Some('*') => {
                        let mut prev = ' ';
                        loop {
                            match lx.bump() {
                                None => {
                                    return Err(syntax(line, col, "unterminated comment"));
                                }
                                Some('/') if prev == '*' => break,
                                Some(c) => prev = c,
                            }
                        }
                    }
                    _ => return Err(syntax(line, col, "unexpected character `/`")),
                }
            }
            '\'' => {
                lx.bump();
                if lx.peek() == Some('\'') {
                    lx.bump();
                    if lx.peek() == Some('\'') {
                        lx.bump();
                        push(Tok::Str(lx.triple((line, col))?));
                    } else {
                        push(Tok::Str(String::new()));
                    }
                } else {
                    push(Tok::Str(lx.quoted('\'', (line, col))?));
                }
            }
            '"' => {
                lx.bump();
                push(Tok::Quoted(lx.quoted('"', (line, col))?));
            }
            '`' => {
                lx.bump();
                push(Tok::Expr(lx.quoted('`', (line, col))?));
            }
            '#' => {
                let mut word = String::new();
                word.push('#');
                lx.bump();
                while lx.peek().is_some_and(|c| c.is_alphanumeric()) {
                    word.push(lx.bump().expect("peeked"));
                }
                push(Tok::Ident(word));
            }
            c if c.is_ascii_digit() => {
                let mut num = String::new();
                while lx.peek().is_some_and(|c| c.is_ascii_digit()) {
                    num.push(lx.bump().expect("peeked"));
                }
                if lx.peek() == Some('.') {
                    // A fraction only if a digit follows; `1.x` is not valid anyway.
                    let mut ahead = lx.chars.clone();
                    ahead.next();
                    if ahead.next().is_some_and(|c| c.is_ascii_digit()) {
                        num.push(lx.bump().expect("peeked"));
                        while lx.peek().is_some_and(|c| c.is_ascii_digit()) {
                            num.push(lx.bump().expect("peeked"));
                        }
                    }
                }
                push(Tok::Num(num));
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut word = String::new();
                while lx.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    word.push(lx.bump().expect("peeked"));
                }
                push(Tok::Ident(word));
            }
            '<' => {
                lx.bump();
                if lx.peek() == Some('>') {
                    lx.bump();
                    push(Tok::NotEqual);
                } else {
                    push(Tok::P('<'));
                }
            }
            '{' | '}' | '[' | ']' | '(' | ')' | ',' | ':' | '.' | '>' | '-' | '~' | ';' => {
                lx.bump();
                push(Tok::P(c));
            }
            c => return Err(syntax(line, col, format!("unexpected character `{c}`"))),
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Endpoint {
    pub schema: Option<String>,
    pub table: String,
    pub columns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Num(String),
    Expr(String),
    Word(String),
    Ref(char, Endpoint),
}

#[derive(Clone, Debug)]
struct Setting {
    key: String,
    value: Option<Value>,
    pos: Pos,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DefaultValue {
    Str(String),
    Num(String),
    Expr(String),
    Word(String),
}

#[derive(Debug)]
pub struct ColumnAst {
    pub name: String,
    pub ty: String,
    pub pk: bool,
    pub not_null: bool,
    pub unique: bool,
    pub default: Option<DefaultValue>,
    pub note: Option<String>,
    pub inline_ref: Option<(char, Endpoint)>,
    pub pos: Pos,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IndexPartAst {
    Column(String),
    Expr(String),
}

#[derive(Debug)]
pub struct IndexAst {
    pub parts: Vec<IndexPartAst>,
    pub pk: bool,
    pub unique: bool,
    pub name: Option<String>,
    pub method: Option<String>,
    pub note: Option<String>,
    pub pos: Pos,
}

#[derive(Debug)]
pub struct CheckAst {
    pub expr: String,
    pub name: Option<String>,
}

#[derive(Debug)]
pub struct TableAst {
    pub schema: Option<String>,
    pub name: String,
    pub alias: Option<String>,
    pub note: Option<String>,
    pub columns: Vec<ColumnAst>,
    pub indexes: Vec<IndexAst>,
    pub checks: Vec<CheckAst>,
}

#[derive(Debug)]
pub struct EnumAst {
    pub schema: Option<String>,
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Debug)]
pub struct RefAst {
    pub name: Option<String>,
    pub left: Endpoint,
    pub op: char,
    pub right: Endpoint,
    pub delete: Option<String>,
    pub update: Option<String>,
    pub pos: Pos,
}

#[derive(Debug, Default)]
pub struct Ast {
    pub project_name: Option<String>,
    pub schema_notes: BTreeMap<String, String>,
    pub tables: Vec<TableAst>,
    pub enums: Vec<EnumAst>,
    pub refs: Vec<RefAst>,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    diagnostics: Vec<Diagnostic>,
    last: Pos,
}

fn keyword(tok: &Tok, word: &str) -> bool {
    matches!(tok, Tok::Ident(s) if s.eq_ignore_ascii_case(word))
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|t| &t.tok)
    }

    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.tokens.get(self.pos + n).map(|t| &t.tok)
    }

    fn here(&self) -> Pos {
        self.tokens.get(self.pos).map_or(self.last, |t| Pos {
            line: t.line,
            col: t.col,
        })
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn unexpected<T>(&self, expected: &str) -> PResult<T> {
        let pos = self.here();
        let found = match self.peek() {
            None => "end of input".to_owned(),
            Some(Tok::Ident(s)) => format!("`{s}`"),
            Some(Tok::Quoted(s)) => format!("\"{s}\""),
            Some(Tok::Str(_)) => "a string".to_owned(),
            Some(Tok::Expr(_)) => "an expression".to_owned(),
            Some(Tok::Num(n)) => format!("`{n}`"),
            Some(Tok::NotEqual) => "`<>`".to_owned(),
            Some(Tok::P(c)) => format!("`{c}`"),
        };
        Err(syntax(
            pos.line,
            pos.col,
            format!("expected {expected}, found {found}"),
        ))
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(&Tok::P(c)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> PResult<()> {
        if self.eat(c) {
            Ok(())
        } else {
            self.unexpected(&format!("`{c}`"))
        }
    }

    fn is_name(&self) -> bool {
        matches!(self.peek(), Some(Tok::Ident(_) | Tok::Quoted(_)))
    }

    fn name(&mut self) -> PResult<String> {
        match self.peek() {
            Some(Tok::Ident(s) | Tok::Quoted(s)) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.unexpected("a name"),
        }
    }

    fn string(&mut self) -> PResult<String> {
        match self.peek() {
            Some(Tok::Str(s) | Tok::Quoted(s)) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.unexpected("a string"),
        }
    }

    fn warn(&mut self, pos: Pos, message: String) {
        self.diagnostics.push(Diagnostic::new(
            UNSUPPORTED,
            Severity::Warning,
            format!("line {}: {message}", pos.line),
        ));
    }

    /// Skips a balanced `{ ... }` block (and everything before it).
    fn skip_block(&mut self) {
        while let Some(t) = self.next() {
            if t.tok == Tok::P('{') {
                let mut depth = 1;
                while depth > 0 {
                    match self.next().map(|t| t.tok) {
                        Some(Tok::P('{')) => depth += 1,
                        Some(Tok::P('}')) => depth -= 1,
                        Some(_) => {}
                        None => return,
                    }
                }
                return;
            }
        }
    }

    fn parse(mut self) -> (Result<Ast, Syntax>, Vec<Diagnostic>) {
        let result = self.file();
        (result, self.diagnostics)
    }

    fn file(&mut self) -> PResult<Ast> {
        let mut ast = Ast::default();
        while let Some(tok) = self.peek().cloned() {
            let pos = self.here();
            let Tok::Ident(word) = tok else {
                return self.unexpected("`Project`, `Table`, `Enum` or `Ref`");
            };
            match word.to_ascii_lowercase().as_str() {
                "project" => {
                    self.pos += 1;
                    self.project(&mut ast)?;
                }
                "table" => {
                    self.pos += 1;
                    let table = self.table()?;
                    ast.tables.push(table);
                }
                "enum" => {
                    self.pos += 1;
                    let e = self.enum_block()?;
                    ast.enums.push(e);
                }
                "ref" => {
                    self.pos += 1;
                    self.refs(pos, &mut ast.refs)?;
                }
                "tablegroup" | "tablepartial" | "records" | "note" => {
                    self.warn(pos, format!("`{word}` is not supported and was skipped"));
                    self.pos += 1;
                    self.skip_block();
                }
                _ => return self.unexpected("`Project`, `Table`, `Enum` or `Ref`"),
            }
        }
        Ok(ast)
    }

    fn project(&mut self, ast: &mut Ast) -> PResult<()> {
        if self.is_name() {
            ast.project_name = Some(self.name()?);
        }
        self.expect('{')?;
        while !self.eat('}') {
            let key = self.name()?;
            if key.eq_ignore_ascii_case("note") && self.peek() == Some(&Tok::P('{')) {
                self.expect('{')?;
                self.string()?;
                self.expect('}')?;
                continue;
            }
            self.expect(':')?;
            let value = self.value()?;
            if key == "schema_notes"
                && let Value::Str(json) = &value
                && let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(json)
            {
                ast.schema_notes = map;
            }
        }
        Ok(())
    }

    fn enum_block(&mut self) -> PResult<EnumAst> {
        let first = self.name()?;
        let (schema, name) = if self.eat('.') {
            (Some(first), self.name()?)
        } else {
            (None, first)
        };
        self.expect('{')?;
        let mut values = Vec::new();
        while !self.eat('}') {
            values.push(self.name()?);
            if self.peek() == Some(&Tok::P('[')) {
                self.settings()?;
            }
        }
        Ok(EnumAst {
            schema,
            name,
            values,
        })
    }

    fn table(&mut self) -> PResult<TableAst> {
        let first = self.name()?;
        let (schema, name) = if self.eat('.') {
            (Some(first), self.name()?)
        } else {
            (None, first)
        };
        let alias = if self.peek().is_some_and(|t| keyword(t, "as")) {
            self.pos += 1;
            Some(self.name()?)
        } else {
            None
        };
        let mut table = TableAst {
            schema,
            name,
            alias,
            note: None,
            columns: Vec::new(),
            indexes: Vec::new(),
            checks: Vec::new(),
        };
        if self.peek() == Some(&Tok::P('[')) {
            for s in self.settings()? {
                if s.key == "note"
                    && let Some(Value::Str(n)) = s.value
                {
                    table.note = Some(n);
                }
            }
        }
        self.expect('{')?;
        while !self.eat('}') {
            let at = self.here();
            let Some(tok) = self.peek().cloned() else {
                return self.unexpected("`}`");
            };
            if keyword(&tok, "note") && matches!(self.peek_at(1), Some(Tok::P(':' | '{'))) {
                self.pos += 1;
                let braced = self.eat('{');
                if !braced {
                    self.expect(':')?;
                }
                table.note = Some(self.string()?);
                if braced {
                    self.expect('}')?;
                }
            } else if keyword(&tok, "indexes") && self.peek_at(1) == Some(&Tok::P('{')) {
                self.pos += 2;
                while !self.eat('}') {
                    let index = self.index()?;
                    table.indexes.push(index);
                }
            } else if keyword(&tok, "checks") && self.peek_at(1) == Some(&Tok::P('{')) {
                self.pos += 2;
                while !self.eat('}') {
                    let check = self.check()?;
                    table.checks.push(check);
                }
            } else if tok == Tok::P('~') {
                self.pos += 1;
                let partial = self.name()?;
                self.warn(
                    at,
                    format!("table partial `~{partial}` is not supported and was skipped"),
                );
            } else {
                let column = self.column()?;
                table.columns.push(column);
            }
        }
        Ok(table)
    }

    fn column(&mut self) -> PResult<ColumnAst> {
        let pos = self.here();
        let name = self.name()?;
        let ty = self.type_text()?;
        let mut column = ColumnAst {
            name,
            ty,
            pk: false,
            not_null: false,
            unique: false,
            default: None,
            note: None,
            inline_ref: None,
            pos,
        };
        if self.peek() == Some(&Tok::P('[')) {
            for s in self.settings()? {
                match (s.key.as_str(), s.value) {
                    ("pk" | "primary key", None) => column.pk = true,
                    ("not null", None) => column.not_null = true,
                    ("null", None) => {}
                    ("unique", None) => column.unique = true,
                    ("default", Some(v)) => {
                        column.default = match v {
                            Value::Str(s) => Some(DefaultValue::Str(s)),
                            Value::Num(s) => Some(DefaultValue::Num(s)),
                            Value::Expr(s) => Some(DefaultValue::Expr(s)),
                            Value::Word(s) => Some(DefaultValue::Word(s)),
                            Value::Ref(..) => None,
                        }
                    }
                    ("note", Some(Value::Str(n))) => column.note = Some(n),
                    ("ref", Some(Value::Ref(op, endpoint))) => {
                        column.inline_ref = Some((op, endpoint));
                    }
                    (key, _) => self.warn(
                        s.pos,
                        format!("column setting `{key}` is not supported and was ignored"),
                    ),
                }
            }
        }
        Ok(column)
    }

    /// Type text as PostgreSQL would print it: `schema.name`, `(args)` and `[]`.
    fn type_text(&mut self) -> PResult<String> {
        let mut text = self.name()?;
        while self.eat('.') {
            text.push('.');
            text.push_str(&self.name()?);
        }
        if self.eat('(') {
            let mut args = Vec::new();
            while !self.eat(')') {
                match self.next().map(|t| t.tok) {
                    Some(Tok::Num(n) | Tok::Ident(n)) => args.push(n),
                    Some(Tok::P(',')) => {}
                    _ => {
                        self.pos = self.pos.saturating_sub(1);
                        return self.unexpected("a type argument");
                    }
                }
            }
            text.push_str(&format!("({})", args.join(",")));
        }
        loop {
            let array = self.peek() == Some(&Tok::P('['))
                && match self.peek_at(1) {
                    Some(Tok::P(']')) => true,
                    Some(Tok::Num(_)) => self.peek_at(2) == Some(&Tok::P(']')),
                    _ => false,
                };
            if !array {
                break;
            }
            while !self.eat(']') {
                self.pos += 1;
            }
            text.push_str("[]");
        }
        Ok(text)
    }

    fn index(&mut self) -> PResult<IndexAst> {
        let pos = self.here();
        let mut parts = Vec::new();
        let part = |p: &mut Parser| -> PResult<IndexPartAst> {
            match p.peek().cloned() {
                Some(Tok::Expr(e)) => {
                    p.pos += 1;
                    Ok(IndexPartAst::Expr(e))
                }
                Some(Tok::Ident(_) | Tok::Quoted(_)) => Ok(IndexPartAst::Column(p.name()?)),
                _ => p.unexpected("a column or an expression"),
            }
        };
        if self.eat('(') {
            loop {
                parts.push(part(self)?);
                if self.eat(')') {
                    break;
                }
                self.expect(',')?;
            }
        } else {
            parts.push(part(self)?);
        }
        let mut index = IndexAst {
            parts,
            pk: false,
            unique: false,
            name: None,
            method: None,
            note: None,
            pos,
        };
        if self.peek() == Some(&Tok::P('[')) {
            for s in self.settings()? {
                match (s.key.as_str(), s.value) {
                    ("pk", None) => index.pk = true,
                    ("unique", None) => index.unique = true,
                    ("name", Some(Value::Str(n))) => index.name = Some(n),
                    ("type", Some(Value::Word(w))) => index.method = Some(w),
                    ("note", Some(Value::Str(n))) => index.note = Some(n),
                    (key, _) => self.warn(
                        s.pos,
                        format!("index setting `{key}` is not supported and was ignored"),
                    ),
                }
            }
        }
        Ok(index)
    }

    fn check(&mut self) -> PResult<CheckAst> {
        let Some(Tok::Expr(expr)) = self.peek().cloned() else {
            return self.unexpected("a check expression in backticks");
        };
        self.pos += 1;
        let mut check = CheckAst { expr, name: None };
        if self.peek() == Some(&Tok::P('[')) {
            for s in self.settings()? {
                match (s.key.as_str(), s.value) {
                    ("name", Some(Value::Str(n))) => check.name = Some(n),
                    (key, _) => self.warn(
                        s.pos,
                        format!("check setting `{key}` is not supported and was ignored"),
                    ),
                }
            }
        }
        Ok(check)
    }

    fn settings(&mut self) -> PResult<Vec<Setting>> {
        self.expect('[')?;
        let mut out = Vec::new();
        loop {
            let pos = self.here();
            let mut words = Vec::new();
            while let Some(Tok::Ident(w)) = self.peek() {
                words.push(w.to_ascii_lowercase());
                self.pos += 1;
            }
            if words.is_empty() {
                return self.unexpected("a setting");
            }
            let key = words.join(" ");
            let value = if self.eat(':') {
                Some(if key == "ref" {
                    let op = self.op()?;
                    Value::Ref(op, self.endpoint()?)
                } else {
                    self.value()?
                })
            } else {
                None
            };
            out.push(Setting { key, value, pos });
            if self.eat(']') {
                return Ok(out);
            }
            self.expect(',')?;
        }
    }

    fn value(&mut self) -> PResult<Value> {
        match self.peek().cloned() {
            Some(Tok::Str(s) | Tok::Quoted(s)) => {
                self.pos += 1;
                Ok(Value::Str(s))
            }
            Some(Tok::Expr(s)) => {
                self.pos += 1;
                Ok(Value::Expr(s))
            }
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok(Value::Num(n))
            }
            Some(Tok::P('-')) if matches!(self.peek_at(1), Some(Tok::Num(_))) => {
                self.pos += 1;
                let Some(Tok::Num(n)) = self.peek().cloned() else {
                    unreachable!("checked above")
                };
                self.pos += 1;
                Ok(Value::Num(format!("-{n}")))
            }
            Some(Tok::Ident(_)) => {
                let mut words = Vec::new();
                while let Some(Tok::Ident(w)) = self.peek() {
                    words.push(w.clone());
                    self.pos += 1;
                }
                Ok(Value::Word(words.join(" ")))
            }
            _ => self.unexpected("a value"),
        }
    }

    fn op(&mut self) -> PResult<char> {
        match self.peek() {
            Some(Tok::P(c @ ('<' | '>' | '-'))) => {
                let c = *c;
                self.pos += 1;
                Ok(c)
            }
            Some(Tok::NotEqual) => {
                self.pos += 1;
                Ok('x')
            }
            _ => self.unexpected("a relationship operator (`<`, `>`, `-`)"),
        }
    }

    fn endpoint(&mut self) -> PResult<Endpoint> {
        let at = self.here();
        let mut segments = vec![self.name()?];
        let mut columns = None;
        while self.eat('.') {
            if self.eat('(') {
                let mut cols = Vec::new();
                loop {
                    cols.push(self.name()?);
                    if self.eat(')') {
                        break;
                    }
                    self.expect(',')?;
                }
                columns = Some(cols);
                break;
            }
            segments.push(self.name()?);
        }
        let bad = || {
            syntax(
                at.line,
                at.col,
                "expected `table.column` or `schema.table.column`",
            )
        };
        let (schema, table, columns) = match (columns, segments.len()) {
            (Some(cols), 1) => (None, segments.remove(0), cols),
            (Some(cols), 2) => (Some(segments.remove(0)), segments.remove(0), cols),
            (None, 2) => (None, segments.remove(0), vec![segments.remove(0)]),
            (None, 3) => (
                Some(segments.remove(0)),
                segments.remove(0),
                vec![segments.remove(0)],
            ),
            _ => return Err(bad()),
        };
        Ok(Endpoint {
            schema,
            table,
            columns,
        })
    }

    fn one_ref(&mut self, name: Option<String>, pos: Pos, out: &mut Vec<RefAst>) -> PResult<()> {
        let left = self.endpoint()?;
        let op_pos = self.here();
        let op = self.op()?;
        let right = self.endpoint()?;
        let mut r = RefAst {
            name,
            left,
            op,
            right,
            delete: None,
            update: None,
            pos,
        };
        if self.peek() == Some(&Tok::P('[')) {
            for s in self.settings()? {
                match (s.key.as_str(), s.value) {
                    ("delete", Some(Value::Word(w))) => r.delete = Some(w),
                    ("update", Some(Value::Word(w))) => r.update = Some(w),
                    ("color", _) => {}
                    (key, _) => self.warn(
                        s.pos,
                        format!("reference setting `{key}` is not supported and was ignored"),
                    ),
                }
            }
        }
        if op == 'x' {
            self.warn(
                op_pos,
                "many-to-many reference `<>` is not supported and was skipped".to_owned(),
            );
        } else {
            out.push(r);
        }
        Ok(())
    }

    fn refs(&mut self, pos: Pos, out: &mut Vec<RefAst>) -> PResult<()> {
        let name = if self.is_name() {
            Some(self.name()?)
        } else {
            None
        };
        if self.eat(':') {
            self.one_ref(name, pos, out)
        } else if self.eat('{') {
            while !self.eat('}') {
                let at = self.here();
                self.one_ref(name.clone(), at, out)?;
            }
            Ok(())
        } else {
            self.unexpected("`:` or `{`")
        }
    }
}

/// Parses DBML. Warnings come back in both cases; a syntax error stops parsing.
pub fn parse(text: &str) -> (Option<Ast>, Vec<Diagnostic>) {
    let error = |s: Syntax| {
        Diagnostic::error(
            SYNTAX,
            format!("line {}, column {}: {}", s.pos.line, s.pos.col, s.message),
        )
    };
    let tokens = match lex(text) {
        Ok(t) => t,
        Err(s) => return (None, vec![error(s)]),
    };
    let last = tokens.last().map_or(Pos { line: 1, col: 1 }, |t| Pos {
        line: t.line,
        col: t.col,
    });
    let parser = Parser {
        tokens,
        pos: 0,
        diagnostics: Vec::new(),
        last,
    };
    match parser.parse() {
        (Ok(ast), diagnostics) => (Some(ast), diagnostics),
        (Err(s), mut diagnostics) => {
            diagnostics.push(error(s));
            (None, diagnostics)
        }
    }
}
