#[path = "common/fixture.rs"]
mod fixture;

use std::collections::BTreeMap;

use databee_model::*;
use fixture::*;

fn configured() -> Project {
    let (mut p, _) = project();
    let order = find(&p, "order").id;
    p.lint = LintConfig {
        fail_on: Some(Severity::Warning),
        severity: BTreeMap::from([("PG005".to_owned(), RuleSeverity::Off)]),
        suppress: vec![Suppression {
            rule: "PG001".into(),
            target: order,
            reason: Some("legacy audit table".into()),
        }],
    };
    p
}

fn manifest(p: &Project) -> String {
    to_files(p).unwrap()[&RelativePath::new(MANIFEST_PATH)].clone()
}

#[test]
fn default_manifest_has_no_lint_section() {
    let (p, _) = project();
    assert_eq!(manifest(&p), "format_version = 1\nname = \"orders\"\n");
}

#[test]
fn lint_config_roundtrips_through_project_toml() {
    let p = configured();
    let text = manifest(&p);
    assert!(text.contains("[lint]"), "{text}");
    assert!(text.contains("fail_on = \"warning\""), "{text}");
    assert!(text.contains("[lint.severity]"), "{text}");
    assert!(text.contains("PG005 = \"off\""), "{text}");
    assert!(text.contains("[[lint.suppress]]"), "{text}");
    assert!(text.contains("reason = \"legacy audit table\""), "{text}");
    let back = from_files(&to_files(&p).unwrap()).unwrap();
    assert!(back.diagnostics.is_empty());
    assert_eq!(back.project.lint, p.lint);
    assert_eq!(back.project, p);
}

#[test]
fn invalid_lint_config_is_a_manifest_error() {
    let mut files = to_files(&configured()).unwrap();
    files.insert(
        RelativePath::new(MANIFEST_PATH),
        "format_version = 1\nname = \"x\"\n[lint.severity]\nPG005 = \"loud\"\n".into(),
    );
    let diags = from_files(&files).unwrap_err();
    assert_eq!(diags[0].rule_id, "DB-FMT-004");
    assert_eq!(diags[0].file.as_deref(), Some(MANIFEST_PATH));
}

#[test]
fn merge_keeps_unchanged_manifest_byte_identical() {
    let existing =
        "# my project\nformat_version = 1\nname = \"orders\"  # the name\nowner = \"team-a\"\n";
    let rendered = manifest(&project().0);
    assert_eq!(merge_manifest(existing, &rendered).unwrap(), existing);
}

#[test]
fn merge_updates_changed_keys_and_keeps_comments_and_unknown_keys() {
    let existing = "# my project\nformat_version = 1\nname = \"orders\"\nowner = \"team-a\"\n\n[lint]\n# be strict\nfail_on = \"error\"\n";
    let rendered = manifest(&configured());
    let merged = merge_manifest(existing, &rendered).unwrap();
    assert!(merged.starts_with("# my project\n"), "{merged}");
    assert!(merged.contains("owner = \"team-a\""), "{merged}");
    assert!(merged.contains("PG005 = \"off\""), "{merged}");
    let back = from_files(&{
        let mut f = to_files(&configured()).unwrap();
        f.insert(RelativePath::new(MANIFEST_PATH), merged);
        f
    })
    .unwrap();
    assert_eq!(back.project.lint, configured().lint);

    // removing the config drops only the lint table
    let cleared = manifest(&project().0);
    let merged = merge_manifest(&merged_text(existing, &rendered), &cleared).unwrap();
    assert!(!merged.contains("[lint"), "{merged}");
    assert!(merged.contains("owner = \"team-a\""), "{merged}");
}

fn merged_text(existing: &str, rendered: &str) -> String {
    merge_manifest(existing, rendered).unwrap()
}

#[test]
fn unparsable_existing_manifest_cannot_be_merged() {
    assert!(merge_manifest("name = [", &manifest(&project().0)).is_none());
}
