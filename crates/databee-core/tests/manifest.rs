#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::fs;

use databee_core::project::{open, save};
use databee_model::*;
use fixture::*;

#[test]
fn save_keeps_comments_and_unknown_keys_of_project_toml() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, _) = project();
    save(dir.path(), &p).unwrap();
    let manifest = dir.path().join("project.toml");
    fs::write(
        &manifest,
        "# hand written\nformat_version = 1\nname = \"orders\"\nowner = \"team-a\"\n",
    )
    .unwrap();

    // unchanged model: the file stays byte-identical
    save(dir.path(), &p).unwrap();
    assert!(
        fs::read_to_string(&manifest)
            .unwrap()
            .starts_with("# hand written\n")
    );

    // lint config change is merged in
    p.lint.fail_on = Some(Severity::Warning);
    save(dir.path(), &p).unwrap();
    let text = fs::read_to_string(&manifest).unwrap();
    assert!(text.starts_with("# hand written\n"), "{text}");
    assert!(text.contains("owner = \"team-a\""), "{text}");
    assert!(text.contains("fail_on = \"warning\""), "{text}");
    let loaded = open(dir.path()).unwrap();
    assert_eq!(loaded.project.lint.fail_on, Some(Severity::Warning));
    assert!(loaded.diagnostics.is_empty());
}
