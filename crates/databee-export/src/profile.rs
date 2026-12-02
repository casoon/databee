//! Reading and checking `exports/<name>.toml`.

use databee_model::{Diagnostic, ExportProfile, MaskRule, SchemaKind};

pub const UNSUPPORTED: &str = "DB-EXP-001";
pub const NO_PRIMARY_KEY: &str = "DB-EXP-002";
pub const INVALID_PROFILE: &str = "DB-EXP-004";
pub const NO_MATCH: &str = "DB-EXP-005";
pub const NOT_A_TABLE: &str = "DB-EXP-006";
pub const DUPLICATE: &str = "DB-EXP-007";
pub const CYCLE: &str = "DB-EXP-008";
pub const COPY_NOT_POSTGRES: &str = "DB-EXP-009";
pub const COLLECTION_FORMAT: &str = "DB-EXP-010";
pub const INVALID_WHERE: &str = "DB-EXP-011";
pub const SERVER_REJECTED: &str = "DB-EXP-012";
pub const CONFLICT: &str = "DB-EXP-013";
pub const MASK_MISMATCH: &str = "DB-EXP-014";
pub const SENSITIVE_UNMASKED: &str = "DB-EXP-015";
pub const SENSITIVE_HINT: &str = "DB-EXP-016";
pub const SUBSET_KEY: &str = "DB-EXP-017";
pub const SUBSET_LIMIT: &str = "DB-EXP-018";
pub const SUBSET_PARTIAL: &str = "DB-EXP-019";
pub const MASK_PROPAGATED: &str = "DB-EXP-020";
pub const RANDOM_KEY: &str = "DB-EXP-021";
pub const DANGLING: &str = "DB-EXP-022";
pub const GEN_NATIVE: &str = "DB-EXP-023";
pub const GEN_CHECK: &str = "DB-EXP-024";
pub const GEN_REFERENCE: &str = "DB-EXP-025";
pub const GEN_UNIQUE: &str = "DB-EXP-026";
pub const GEN_OVERRIDE: &str = "DB-EXP-027";

/// Most rows one generated entity can get.
pub const MAX_GENERATED_ROWS: u64 = 5_000_000;
/// Most rows per parent row.
pub const MAX_PER_PARENT: u64 = 1_000;

/// Parses `per_parent`: `"3"` or `"1..5"` (inclusive), at most [`MAX_PER_PARENT`].
pub fn parse_per_parent(text: &str) -> Result<(u64, u64), String> {
    let number = |s: &str| {
        s.trim()
            .parse::<u64>()
            .map_err(|_| format!("`{text}` is not a number or a range like `1..5`"))
    };
    let (min, max) = match text.split_once("..") {
        Some((a, b)) => (number(a)?, number(b)?),
        None => {
            let n = number(text)?;
            (n, n)
        }
    };
    if min > max {
        return Err(format!("the range `{text}` starts above its end"));
    }
    if max > MAX_PER_PARENT {
        return Err(format!("at most {MAX_PER_PARENT} rows per parent row"));
    }
    Ok((min, max))
}

/// Rules reported by exports, with a one-line description.
pub const RULES: &[(&str, &str)] = &[
    (
        UNSUPPORTED,
        "An option or a combination of options is not supported (subsets and masks on a MongoDB collection)",
    ),
    (
        NO_PRIMARY_KEY,
        "A table has no primary key; its rows are sorted by all columns, so the order is only stable while the rows are",
    ),
    (
        "DB-EXP-003",
        "A JSON Schema cannot carry a detail of an entity (native type, check constraint, nested field)",
    ),
    (
        INVALID_PROFILE,
        "An export profile is not valid TOML, has an unknown or misplaced field, or a wrong value",
    ),
    (
        NO_MATCH,
        "An entity pattern of a data export matches no entity of the model",
    ),
    (
        NOT_A_TABLE,
        "An entity is not a table or a collection with fields and is skipped",
    ),
    (
        DUPLICATE,
        "An export entry produces a file another entry already produces and is ignored, or two entities map to the same file name (error)",
    ),
    (
        CYCLE,
        "Exported tables reference each other through foreign keys that are neither nullable nor deferrable; no load order satisfies them",
    ),
    (
        COPY_NOT_POSTGRES,
        "The format sql-copy is PostgreSQL only; a MySQL or SQLite project writes sql-insert",
    ),
    (
        COLLECTION_FORMAT,
        "A collection is exported as ndjson (its documents as relaxed Extended JSON); csv and the SQL formats need rows and are refused",
    ),
    (
        INVALID_WHERE,
        "A `where` predicate contains `;`, a comment, an unbalanced parenthesis or an unterminated quote",
    ),
    (
        SERVER_REJECTED,
        "The database rejected a `where` predicate or a read of the subset; the message names the profile file and JSON path",
    ),
    (
        CONFLICT,
        "Entries of a profile give one entity different `where`, `sample` or `mask` rules, or masked columns that reference each other get different rules",
    ),
    (
        MASK_MISMATCH,
        "A mask rule does not fit its column (unknown column, type, nullability, length) or would give different keys the same value",
    ),
    (
        SENSITIVE_UNMASKED,
        "A column marked `sensitive` is exported without a `mask` rule (`export run --strict` stops)",
    ),
    (
        SENSITIVE_HINT,
        "The name of an unmasked column suggests personal data (email, phone, iban, birth, name, address); nothing is masked on its own",
    ),
    (
        SUBSET_KEY,
        "A table of a subset has no primary key, or its key has a type a subset cannot look up",
    ),
    (
        SUBSET_LIMIT,
        "The subset needs more keys in memory than the limit (1,000,000 rows); narrow the roots",
    ),
    (
        SUBSET_PARTIAL,
        "A table is related to a subset root but only part of it is selected, or a key points to a table outside the export",
    ),
    (
        MASK_PROPAGATED,
        "A column is masked like the column it references, so that keys keep joining",
    ),
    (
        RANDOM_KEY,
        "DATABEE_MASK_KEY is not set: this run masks with a random key and cannot be reproduced",
    ),
    (
        DANGLING,
        "`dangling = \"null\"` cannot cut a foreign key whose columns are not nullable",
    ),
    (
        GEN_NATIVE,
        "A column of a native type that generated data cannot make: NULL for a nullable column (info), an error for a required one; give it a rule in `[data.columns]` or a different type",
    ),
    (
        GEN_CHECK,
        "A check constraint (or a part of it) is more than a range or `IN` list on one column; values are generated without it, so loading shows whether they pass",
    ),
    (
        GEN_REFERENCE,
        "A foreign key of a generated table points to an entity that is not generated, is loaded later, has no rows or cannot be satisfied by an earlier row: NULL for a nullable key, an error for a required one",
    ),
    (
        GEN_UNIQUE,
        "A primary or unique key cannot get as many distinct values as rows (a small type, a narrow range, too few parent rows); lower the row count or widen the column",
    ),
    (
        GEN_OVERRIDE,
        "A rule in `[data.columns]` does not fit its column (unknown column, type, length, empty range)",
    ),
];

fn invalid(file: &str, path: &str, message: impl Into<String>) -> Diagnostic {
    Diagnostic::error(INVALID_PROFILE, message)
        .with_file(file)
        .with_json_path(path)
}

fn json_path(path: &serde_path_to_error::Path) -> String {
    let p = path.to_string();
    match p.as_str() {
        "." => "$".to_owned(),
        s if s.starts_with('[') => format!("${s}"),
        s => format!("$.{s}"),
    }
}

/// `exports/<name>.toml`: letters, digits, `.`, `_` and `-`, not starting with a dot.
pub fn check_profile_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Parses a profile. The diagnostic names the file and the JSON path of the value at fault.
pub fn parse_profile(file: &str, text: &str) -> Result<ExportProfile, Box<Diagnostic>> {
    let de = toml::de::Deserializer::parse(text)
        .map_err(|e| Box::new(invalid(file, "$", format!("invalid TOML: {}", e.message()))))?;
    serde_path_to_error::deserialize(de).map_err(|e| {
        let message = e.inner().message().to_owned();
        let path = json_path(e.path());
        Box::new(invalid(file, &path, format!("invalid profile: {message}")))
    })
}

/// Checks everything that needs no model: reserved fields and options that do not fit
/// their entry.
pub fn check_profile(file: &str, profile: &ExportProfile) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if profile.data.is_empty() && profile.schema.is_empty() {
        out.push(invalid(
            file,
            "$",
            "the profile exports nothing; add a `[[data]]` or `[[schema]]` entry",
        ));
    }
    if let Some(output) = &profile.output {
        let path = std::path::Path::new(output);
        let relative = !output.is_empty()
            && path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !relative {
            out.push(invalid(
                file,
                "$.output",
                "`output` must be a path inside the project (no `..`, not absolute); `--output` picks any directory",
            ));
        }
    }
    let any_generate = profile.data.iter().any(|d| d.generate.is_some());
    for (i, d) in profile.data.iter().enumerate() {
        if any_generate && d.generate.is_none() {
            out.push(invalid(
                file,
                &format!("$.data[{i}]"),
                "a profile either generates data (every entry has `generate`) or reads it; the entries cannot be mixed",
            ));
        }
        check_generate(file, i, d, &mut out);
        if d.entities.is_empty() {
            out.push(invalid(
                file,
                &format!("$.data[{i}].entities"),
                "list at least one entity (`public.customer`, `public.*` or `*`)",
            ));
        }
        let path = format!("$.data[{i}]");
        if let Some(w) = &d.r#where
            && let Err(why) = check_where(w)
        {
            out.push(
                Diagnostic::error(INVALID_WHERE, format!("invalid `where`: {why}"))
                    .with_file(file)
                    .with_json_path(format!("{path}.where")),
            );
        }
        if let Some(sample) = &d.sample {
            let bad = |msg: &str| invalid(file, &format!("{path}.sample"), msg.to_owned());
            match (sample.rows, sample.percent) {
                (Some(_), Some(_)) => out.push(bad("give `rows` or `percent`, not both")),
                (None, None) => out.push(bad("give `rows` or `percent`")),
                (Some(0), None) => out.push(bad("`rows` must be at least 1")),
                (None, Some(p)) if !(p > 0.0 && p <= 100.0) => {
                    out.push(bad("`percent` must be above 0 and at most 100"));
                }
                _ => {}
            }
            if sample.seed.is_some() && sample.percent.is_none() {
                out.push(bad("`seed` only applies to `percent`"));
            }
        }
        if d.include_children.is_some() && d.r#where.is_none() && d.sample.is_none() {
            out.push(invalid(
                file,
                &format!("{path}.include_children"),
                "`include_children` needs a `where` or `sample` in the same entry: it belongs to a subset root",
            ));
        }
        for (column, rule) in &d.mask {
            let mask_path = format!("{path}.mask.{column}");
            match rule {
                MaskRule::ShiftDate(0) => out.push(invalid(
                    file,
                    &mask_path,
                    "`shift_date` needs at least 1 day",
                )),
                MaskRule::Round(0) => {
                    out.push(invalid(file, &mask_path, "`round` needs a step above 0"));
                }
                _ => {}
            }
        }
    }
    let has_root = profile
        .data
        .iter()
        .any(|d| d.r#where.is_some() || d.sample.is_some());
    for (key, set) in [
        ("subset", profile.subset.is_some()),
        ("dangling", profile.dangling.is_some()),
    ] {
        if set && !has_root {
            out.push(invalid(
                file,
                &format!("$.{key}"),
                format!("`{key}` only applies with a subset: add a `where` or `sample` to a `[[data]]` entry"),
            ));
        }
    }
    for (i, s) in profile.schema.iter().enumerate() {
        let diagram_only = [
            ("view", s.view.is_some()),
            ("entity", s.entity.is_some()),
            ("depth", s.depth.is_some()),
            ("from", s.from.is_some()),
            ("schemas", !s.schemas.is_empty()),
            ("detail", s.detail.is_some()),
            ("theme", s.theme.is_some()),
            ("format", s.format.is_some()),
        ];
        if s.kind != SchemaKind::Diagram {
            for (key, set) in diagram_only {
                if set {
                    out.push(invalid(
                        file,
                        &format!("$.schema[{i}].{key}"),
                        format!("`{key}` only applies to `kind = \"diagram\"`"),
                    ));
                }
            }
        }
        if s.kind != SchemaKind::Dictionary && s.findings.is_some() {
            out.push(invalid(
                file,
                &format!("$.schema[{i}].findings"),
                "`findings` only applies to `kind = \"dictionary\"`",
            ));
        }
        if s.kind == SchemaKind::Diagram
            && s.view == Some(databee_model::DiagramView::Focus)
            && s.entity.is_none()
        {
            out.push(invalid(
                file,
                &format!("$.schema[{i}].entity"),
                "the `focus` view needs an `entity`",
            ));
        }
    }
    out
}

fn check_generate(file: &str, i: usize, d: &databee_model::DataExport, out: &mut Vec<Diagnostic>) {
    let path = format!("$.data[{i}]");
    let Some(g) = &d.generate else {
        if !d.columns.is_empty() {
            out.push(invalid(
                file,
                &format!("{path}.columns"),
                "`columns` belongs to an entry with `generate`",
            ));
        }
        return;
    };
    for (key, set) in [
        ("where", d.r#where.is_some()),
        ("sample", d.sample.is_some()),
        ("include_children", d.include_children.is_some()),
        ("mask", !d.mask.is_empty()),
    ] {
        if set {
            out.push(invalid(
                file,
                &format!("{path}.{key}"),
                format!("`{key}` reads from a database and cannot go with `generate`"),
            ));
        }
    }
    let gen_path = format!("{path}.generate");
    match (g.rows, &g.per_parent) {
        (Some(_), Some(_)) => out.push(invalid(
            file,
            &gen_path,
            "give `rows` or `per_parent`, not both",
        )),
        (None, None) => out.push(invalid(file, &gen_path, "give `rows` or `per_parent`")),
        (Some(n), None) if n > MAX_GENERATED_ROWS => out.push(invalid(
            file,
            &format!("{gen_path}.rows"),
            format!("at most {MAX_GENERATED_ROWS} rows per entity"),
        )),
        (None, Some(p)) => {
            if let Err(why) = parse_per_parent(p) {
                out.push(invalid(file, &format!("{gen_path}.per_parent"), why));
            }
        }
        _ => {}
    }
    let share_ok = |s: f64| (0.0..=100.0).contains(&s);
    if g.null_share.is_some_and(|s| !share_ok(s)) {
        out.push(invalid(
            file,
            &format!("{gen_path}.null_share"),
            "`null_share` is a percentage from 0 to 100",
        ));
    }
    for (column, rule) in &d.columns {
        let rule_path = format!("{path}.columns.{column}");
        let strategies = [
            rule.fake.is_some(),
            rule.constant.is_some(),
            !rule.values.is_empty(),
            rule.min.is_some() || rule.max.is_some(),
        ];
        let count = strategies.iter().filter(|s| **s).count();
        if count > 1 {
            out.push(invalid(
                file,
                &rule_path,
                "give one of `fake`, `constant`, `values` or `min`/`max`",
            ));
        } else if count == 0 && rule.null_share.is_none() {
            out.push(invalid(
                file,
                &rule_path,
                "the rule is empty: give `fake`, `constant`, `values`, `min`/`max` or `null_share`",
            ));
        }
        if rule.null_share.is_some_and(|s| !share_ok(s)) {
            out.push(invalid(
                file,
                &format!("{rule_path}.null_share"),
                "`null_share` is a percentage from 0 to 100",
            ));
        }
    }
}

/// Checks a `where` predicate: no `;`, no comments (`--`, `/* */`, `#`), balanced
/// parentheses and terminated quotes. Quotes are `'…'`, `"…"` and `` `…` ``, with a doubled
/// quote inside; a backslash is an ordinary character (write `''` for a quote).
pub fn check_where(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("the predicate is empty".to_owned());
    }
    let chars: Vec<char> = text.chars().collect();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if let Some(q) = quote {
            if c == q {
                if next == Some(q) {
                    i += 1;
                } else {
                    quote = None;
                }
            }
        } else {
            match c {
                '\'' | '"' | '`' => quote = Some(c),
                ';' => {
                    return Err(
                        "`;` is not allowed (one predicate, no second statement)".to_owned()
                    );
                }
                '#' => return Err("comments are not allowed (`#`)".to_owned()),
                '-' if next == Some('-') => {
                    return Err("comments are not allowed (`--`)".to_owned());
                }
                '/' if next == Some('*') => {
                    return Err("comments are not allowed (`/*`)".to_owned());
                }
                '(' => depth += 1,
                ')' => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| "a `)` closes nothing".to_owned())?;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if quote.is_some() {
        return Err("a quote is not closed".to_owned());
    }
    if depth != 0 {
        return Err("a `(` is not closed".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_predicates_are_checked_up_front() {
        for ok in [
            "country = 'DE'",
            "name = 'a;b -- c' AND (id < 10 OR id > 20)",
            "\"weird;col\" = 'it''s'",
            "created_at >= '2024-01-01' AND id IN (1, 2)",
        ] {
            assert_eq!(check_where(ok), Ok(()), "{ok}");
        }
        for bad in [
            "id = 1; DROP TABLE x",
            "id = 1 -- rest",
            "id = 1 /* x */",
            "id = 1 # rest",
            "name = 'open",
            "(id = 1",
            "id = 1)",
            "  ",
        ] {
            assert!(check_where(bad).is_err(), "{bad}");
        }
    }
}
