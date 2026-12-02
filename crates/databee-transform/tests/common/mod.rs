#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use databee_model::{Files, Mapping, Project, RelativePath, from_files};

pub fn fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn read_dir(root: &Path, dir: &Path, files: &mut Files) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            read_dir(root, &path, files);
        } else if path.extension().is_some_and(|e| e == "json") {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            files.insert(RelativePath::new(rel), fs::read_to_string(&path).unwrap());
        }
    }
}

/// Loads a fixture project directory (`project.toml` and `schema/`).
pub fn load(name: &str) -> Project {
    let root = fixture_dir(name);
    let mut files = Files::new();
    files.insert(
        RelativePath::new("project.toml"),
        fs::read_to_string(root.join("project.toml")).unwrap(),
    );
    read_dir(&root, &root.join("schema"), &mut files);
    let loaded = from_files(&files).expect("fixture loads");
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    loaded.project
}

pub fn mapping(text: &str) -> Mapping {
    Mapping::from_toml(text).unwrap()
}
