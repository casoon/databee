//! Writes the models that `scripts/codegen-check.sh` generates code for as databee projects:
//! `cargo run -p databee-codegen --example check_models -- <dir>` creates `<dir>/shop` and
//! `<dir>/zoo`.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
#[path = "../tests/common/shop.rs"]
mod shop;
#[path = "../tests/common/zoo.rs"]
mod zoo;

use std::path::Path;

use databee_model::{Project, to_files};

fn write(root: &Path, name: &str, project: &Project) {
    let dir = root.join(name);
    let files = to_files(project).expect("the model serializes");
    for (path, content) in files {
        let target = dir.join(path.as_str());
        std::fs::create_dir_all(target.parent().expect("a parent")).expect("create directory");
        std::fs::write(target, content).expect("write file");
    }
}

fn main() {
    let root = std::env::args().nth(1).expect("usage: check_models <dir>");
    let root = Path::new(&root);
    write(root, "shop", &shop::shop());
    write(root, "zoo", &zoo::zoo());
}
