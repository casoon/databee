//! Golden files per language for the order fixture, the order management design and a
//! model with every type and everything the generators cannot carry.

#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
#[path = "common/shop.rs"]
mod shop;
#[path = "common/zoo.rs"]
mod zoo;

use databee_codegen::{Generated, Lang, RULES, generate};
use databee_model::{Diagnostic, Project, Severity};

fn files(g: &Generated) -> String {
    g.files
        .iter()
        .map(|f| format!("=== {} ===\n{}", f.path, f.content))
        .collect::<Vec<_>>()
        .join("\n")
}

fn diagnostics(g: &Generated) -> String {
    let mut out = String::new();
    for d in &g.diagnostics {
        out.push_str(&format!("{:?} {d}\n", d.severity));
    }
    out
}

macro_rules! golden {
    ($test:ident, $model:expr, $lang:expr, $name:literal) => {
        #[test]
        fn $test() {
            let g = generate(&$model, $lang);
            insta::assert_snapshot!($name, files(&g));
        }
    };
}

fn orders() -> Project {
    fixture::project().0
}

golden!(orders_rust, orders(), Lang::Rust, "orders_rust");
golden!(
    orders_typescript,
    orders(),
    Lang::TypeScript,
    "orders_typescript"
);
golden!(orders_python, orders(), Lang::Python, "orders_python");
golden!(orders_csharp, orders(), Lang::CSharp, "orders_csharp");
golden!(shop_rust, shop::shop(), Lang::Rust, "shop_rust");
golden!(
    shop_typescript,
    shop::shop(),
    Lang::TypeScript,
    "shop_typescript"
);
golden!(shop_python, shop::shop(), Lang::Python, "shop_python");
golden!(shop_csharp, shop::shop(), Lang::CSharp, "shop_csharp");
golden!(zoo_rust, zoo::zoo(), Lang::Rust, "zoo_rust");
golden!(
    zoo_typescript,
    zoo::zoo(),
    Lang::TypeScript,
    "zoo_typescript"
);
golden!(zoo_python, zoo::zoo(), Lang::Python, "zoo_python");
golden!(zoo_csharp, zoo::zoo(), Lang::CSharp, "zoo_csharp");

macro_rules! losses {
    ($test:ident, $lang:expr, $name:literal) => {
        #[test]
        fn $test() {
            let g = generate(&zoo::zoo(), $lang);
            insta::assert_snapshot!($name, diagnostics(&g));
        }
    };
}

losses!(zoo_diagnostics_rust, Lang::Rust, "zoo_diagnostics_rust");
losses!(
    zoo_diagnostics_typescript,
    Lang::TypeScript,
    "zoo_diagnostics_typescript"
);
losses!(
    zoo_diagnostics_python,
    Lang::Python,
    "zoo_diagnostics_python"
);
losses!(
    zoo_diagnostics_csharp,
    Lang::CSharp,
    "zoo_diagnostics_csharp"
);

#[test]
fn the_models_are_valid() {
    for (name, p) in [
        ("orders", orders()),
        ("shop", shop::shop()),
        ("zoo", zoo::zoo()),
    ] {
        let errors: Vec<_> = databee_validate::validate(&p)
            .into_iter()
            .filter(Diagnostic::is_error)
            .collect();
        assert!(errors.is_empty(), "{name}: {errors:?}");
    }
}

#[test]
fn output_is_deterministic() {
    for lang in Lang::ALL {
        let a = generate(&zoo::zoo(), lang);
        let b = generate(&zoo::zoo(), lang);
        assert_eq!(a, b, "{lang:?}");
        assert!(
            a.files.windows(2).all(|w| w[0].path < w[1].path),
            "{lang:?} sorted"
        );
    }
}

#[test]
fn losses_are_reported_on_the_object_with_file_and_path() {
    let p = zoo::zoo();
    for lang in Lang::ALL {
        let g = generate(&p, lang);
        assert!(!g.diagnostics.is_empty(), "{lang:?}");
        for d in &g.diagnostics {
            assert!(RULES.iter().any(|(id, _)| *id == d.rule_id), "{d}");
            assert!(d.target.is_some(), "{lang:?} {d}");
            let file = d.file.as_deref().unwrap_or_default();
            assert!(file.starts_with("schema/"), "{lang:?} {d}");
            assert!(
                d.json_path.as_deref().is_some_and(|p| p.starts_with('$')),
                "{lang:?} {d}"
            );
        }
    }
}

fn rules(lang: Lang, model: &Project) -> Vec<String> {
    let mut v: Vec<String> = generate(model, lang)
        .diagnostics
        .into_iter()
        .map(|d| d.rule_id)
        .collect();
    v.sort();
    v.dedup();
    v
}

#[test]
fn which_languages_report_which_rules() {
    let zoo = zoo::zoo();
    assert_eq!(
        rules(Lang::Rust, &zoo),
        ["DB-GEN-001", "DB-GEN-005", "DB-GEN-006", "DB-GEN-007"]
    );
    let all = [
        "DB-GEN-001",
        "DB-GEN-002",
        "DB-GEN-003",
        "DB-GEN-004",
        "DB-GEN-005",
        "DB-GEN-006",
        "DB-GEN-007",
    ];
    assert_eq!(rules(Lang::TypeScript, &zoo), all);
    assert_eq!(rules(Lang::CSharp, &zoo), all);
    // SQLAlchemy carries deferrable keys and every action; nothing is left to report.
    let python: Vec<&str> = all.into_iter().filter(|r| *r != "DB-GEN-004").collect();
    assert_eq!(rules(Lang::Python, &zoo), python);
}

#[test]
fn clean_models_only_report_the_checks_the_orm_cannot_carry() {
    for model in [orders(), shop::shop()] {
        assert!(generate(&model, Lang::Rust).diagnostics.is_empty());
        for lang in [Lang::TypeScript, Lang::Python, Lang::CSharp] {
            let g = generate(&model, lang);
            assert!(
                g.diagnostics
                    .iter()
                    .all(|d| d.rule_id == "DB-GEN-002" && d.severity == Severity::Warning),
                "{lang:?} {:?}",
                g.diagnostics
            );
        }
    }
}

#[test]
fn language_names_round_trip() {
    for lang in Lang::ALL {
        assert_eq!(Lang::parse(lang.as_str()), Some(lang));
    }
    assert_eq!(Lang::parse("go"), None);
}
