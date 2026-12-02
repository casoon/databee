use databee_export::{check_profile, parse_profile};

fn parse_err(text: &str) -> (String, String) {
    let d = parse_profile("exports/x.toml", text).unwrap_err();
    assert_eq!(d.rule_id, "DB-EXP-004");
    assert_eq!(d.file.as_deref(), Some("exports/x.toml"));
    (d.json_path.unwrap(), d.message)
}

#[test]
fn a_valid_profile_parses() {
    let p = parse_profile(
        "exports/x.toml",
        r#"
connection = "dev"
[[data]]
entities = ["public.customer", "public.*"]
format = "sql-copy"
[[schema]]
kind = "diagram"
view = "focus"
entity = "public.order"
format = "html"
"#,
    )
    .unwrap();
    assert_eq!(p.data.len(), 1);
    assert!(check_profile("exports/x.toml", &p).is_empty());
}

#[test]
fn errors_carry_the_json_path() {
    let (path, msg) = parse_err("[[data]]\nentities = [\"a.b\"]\nformat = \"xml\"\n");
    assert_eq!(path, "$.data[0].format");
    assert!(msg.contains("xml"), "{msg}");
    let (path, _) = parse_err("[[data]]\nentities = [\"a.b\"]\nformat = \"csv\"\nbogus = 1\n");
    assert_eq!(path, "$.data[0].bogus");
    let (path, _) = parse_err("[[schema]]\nkind = \"ddl\"\nview = 5\n");
    assert_eq!(path, "$.schema[0].view");
    let (path, _) = parse_err("[[data]]\nformat = \"csv\"\n");
    assert_eq!(path, "$.data[0]");
    let (path, msg) = parse_err("connection = \n");
    assert_eq!(path, "$");
    assert!(msg.contains("TOML"), "{msg}");
}

#[test]
fn subset_and_mask_fields_parse_and_are_checked() {
    let p = parse_profile(
        "exports/x.toml",
        r#"
subset = "related-only"
dangling = "null"
[[data]]
entities = ["public.customer"]
format = "csv"
where = "country = 'DE'"
sample = { percent = 10, seed = 7 }
include_children = true
[data.mask]
email = { fake = "email" }
name = "hash"
phone = "keep_format"
birth = { shift_date = 30 }
salary = { round = 100 }
note = { constant = "n/a" }
fax = "null"
"#,
    )
    .unwrap();
    assert_eq!(p.data[0].mask.len(), 7);
    assert!(check_profile("exports/x.toml", &p).is_empty());

    let bad = parse_profile(
        "exports/x.toml",
        "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\nwhere = \"id < 10; --\"\nsample = { rows = 0, seed = 1 }\ninclude_children = true\n[data.mask]\na = { round = 0 }\n[[data]]\nentities = [\"*\"]\nformat = \"csv\"\ninclude_children = true\n",
    )
    .unwrap();
    let found: Vec<_> = check_profile("exports/x.toml", &bad)
        .iter()
        .map(|d| (d.rule_id.clone(), d.json_path.clone().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("DB-EXP-011".to_owned(), "$.data[0].where".to_owned()),
            ("DB-EXP-004".to_owned(), "$.data[0].sample".to_owned()),
            ("DB-EXP-004".to_owned(), "$.data[0].sample".to_owned()),
            ("DB-EXP-004".to_owned(), "$.data[0].mask.a".to_owned()),
            (
                "DB-EXP-004".to_owned(),
                "$.data[1].include_children".to_owned()
            ),
        ]
    );

    let both = parse_profile(
        "f",
        "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\nsample = { rows = 3, percent = 5 }\n",
    )
    .unwrap();
    assert_eq!(
        check_profile("f", &both)[0].json_path.as_deref(),
        Some("$.data[0].sample")
    );
    let lonely = parse_profile(
        "f",
        "subset = \"related-only\"\n[[data]]\nentities = [\"*\"]\nformat = \"csv\"\n",
    )
    .unwrap();
    assert_eq!(
        check_profile("f", &lonely)[0].json_path.as_deref(),
        Some("$.subset")
    );

    // Wrong shapes name their path.
    let (path, _) = parse_err("[[data]]\nentities = [\"a.b\"]\nformat = \"csv\"\nsample = 5\n");
    assert_eq!(path, "$.data[0].sample");
    let (path, _) = parse_err(
        "[[data]]\nentities = [\"a.b\"]\nformat = \"csv\"\n[data.mask]\nx = \"scramble\"\n",
    );
    assert_eq!(path, "$.data[0].mask.x");
}

#[test]
fn misplaced_options_and_empty_profiles() {
    let p = parse_profile(
        "f",
        "[[schema]]\nkind = \"ddl\"\ntheme = \"dark\"\nfindings = true\n",
    )
    .unwrap();
    let found = check_profile("f", &p);
    let paths: Vec<_> = found
        .iter()
        .map(|d| d.json_path.as_deref().unwrap())
        .collect();
    assert_eq!(paths, ["$.schema[0].theme", "$.schema[0].findings"]);
    let empty = parse_profile("f", "connection = \"x\"\n").unwrap();
    assert_eq!(
        check_profile("f", &empty)[0].json_path.as_deref(),
        Some("$")
    );
}
