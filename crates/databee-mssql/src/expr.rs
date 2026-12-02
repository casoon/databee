//! Small helpers for T-SQL expression text. Pure.

/// Removes one pair of parentheses that encloses the whole text. SQL Server reports check
/// clauses, computed column definitions and index filters wrapped in one more pair than
/// they were written with.
pub fn strip_outer_parens(text: &str) -> &str {
    let t = text.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return t;
    }
    if encloses(t) {
        t[1..t.len() - 1].trim()
    } else {
        t
    }
}

/// True if the opening parenthesis at the start closes at the very end.
fn encloses(t: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (i, c) in t.char_indices() {
        if let Some(q) = quote {
            if c == q {
                // A doubled quote is an escape, which toggles twice and so changes nothing.
                quote = None;
            }
            continue;
        }
        match c {
            '\'' => quote = Some('\''),
            '[' => quote = Some(']'),
            '"' => quote = Some('"'),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && i != t.len() - 1 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// The text of a default as `DEFAULT` takes it: the server's own form is already wrapped in
/// parentheses, anything else gets them (any expression is valid inside).
pub fn default_sql(text: &str) -> String {
    let t = text.trim();
    if t.starts_with('(') && encloses(t) {
        t.to_owned()
    } else {
        format!("({t})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outer_parentheses_are_removed_once() {
        assert_eq!(strip_outer_parens("([qty]>(0))"), "[qty]>(0)");
        assert_eq!(strip_outer_parens("(([a])+([b]))"), "([a])+([b])");
        assert_eq!(strip_outer_parens("([a])+([b])"), "([a])+([b])");
        assert_eq!(strip_outer_parens("a > 0"), "a > 0");
        assert_eq!(strip_outer_parens("(N')')"), "N')'");
        assert_eq!(strip_outer_parens("([a)b])"), "[a)b]");
    }

    #[test]
    fn defaults_are_wrapped_once() {
        assert_eq!(default_sql("((0))"), "((0))");
        assert_eq!(default_sql("getdate()"), "(getdate())");
        assert_eq!(default_sql("(N'x')"), "(N'x')");
        assert_eq!(default_sql("(1)+(2)"), "((1)+(2))");
    }
}
