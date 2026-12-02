//! Run with: cargo test -p databee-core --release --test bench -- --ignored --nocapture
#[path = "common/generator.rs"]
mod generator;

use std::time::{Duration, Instant};

use databee_lint::lint;
use databee_model::{from_files, to_files};
use databee_validate::validate;

fn timed<T>(label: &str, f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = f();
    let elapsed = start.elapsed();
    println!("{label:>10}: {:>8.1} ms", elapsed.as_secs_f64() * 1000.0);
    (out, elapsed)
}

#[test]
fn generated_project_is_clean() {
    let project = generator::generate(50);
    assert_eq!(project.entities.len(), 50);
    assert!(project.entities.iter().all(|e| e.fields.len() == 8));
    assert_eq!(validate(&project), vec![]);
    let diags = lint(&project, &project.lint);
    assert!(
        diags
            .iter()
            .all(|d| d.severity == databee_model::Severity::Info),
        "{diags:?}"
    );
}

#[test]
#[ignore = "benchmark; run in release mode"]
fn ten_thousand_tables() {
    let (project, _) = timed("generate", || generator::generate(10_000));
    let (files, _) = timed("to_files", || to_files(&project).unwrap());
    let (loaded, load) = timed("from_files", || from_files(&files).unwrap());
    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.project.entities.len(), 10_000);
    let (diags, validation) = timed("validate", || validate(&loaded.project));
    assert!(diags.is_empty());
    let (lints, linting) = timed("lint", || lint(&loaded.project, &loaded.project.lint));
    println!(
        "validate + lint: {:.1} ms ({} lint findings), load: {:.1} ms",
        (validation + linting).as_secs_f64() * 1000.0,
        lints.len(),
        load.as_secs_f64() * 1000.0
    );
    if !cfg!(debug_assertions) {
        assert!(validation + linting < Duration::from_secs(1));
        assert!(load < Duration::from_secs(3));
    }
}
