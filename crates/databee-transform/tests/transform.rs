//! Golden reports and acceptance tests of the transformation.

mod common;

use std::collections::BTreeSet;

use common::*;
use databee_model::{Diagnostic, Dialect, Expr, Id, IndexPart, Mapping, Project};
use databee_transform::{Class, Transformed, transform};

const SHOP_MYSQL: &str = "shop_mysql_model";
const SHOP_SQLITE: &str = "shop_sqlite_model";

/// Every decision, set globally; none needs a PostgreSQL extension.
const COMPLETE_MYSQL: &str = r#"
[defaults]
tinyint1 = "bool"
enum_strategy = "pg_enum"
set_strategy = "text_array"
bigint_unsigned = "bigint"
zero_date = "null"
datetime = "timestamp"
case_insensitive_unique = "lower_index"
prefix_index = "full"
fulltext = "tsvector"
spatial = "text"
identity = "by_default"
"#;

const COMPLETE_SQLITE: &str = r#"
[defaults]
case_insensitive_unique = "lower_index"
target_type = "text"
"#;

fn errors(diags: &[Diagnostic]) -> Vec<String> {
    diags
        .iter()
        .filter(|d| d.is_error())
        .map(ToString::to_string)
        .collect()
}

fn ddl(p: &Project) -> String {
    let artifact = match p.dialect {
        Dialect::Postgres => databee_postgres::emit_ddl(p),
        Dialect::Mysql => databee_mysql::emit_ddl(p),
        Dialect::Sqlite => databee_sqlite::emit_ddl(p),
        Dialect::Mongodb => unreachable!("no DDL for collections"),
        Dialect::Mssql => databee_mssql::emit_ddl(p),
    }
    .unwrap_or_else(|e| panic!("{e:?}"));
    let mut out = String::new();
    for s in &artifact.statements {
        out.push_str(&s.sql);
        out.push_str(";\n");
    }
    out
}

fn check_valid(t: &Transformed) {
    let found = errors(&databee_validate::validate(&t.project));
    assert!(found.is_empty(), "{found:#?}");
}

fn object_ids(p: &Project) -> BTreeSet<Id> {
    let mut ids = BTreeSet::new();
    ids.extend(p.namespaces.iter().map(|n| n.id));
    ids.extend(p.types.iter().map(|t| t.id));
    for e in &p.entities {
        ids.insert(e.id);
        ids.extend(e.fields.iter().map(|f| f.id));
        ids.extend(e.primary_key.iter().map(|k| k.id));
        ids.extend(e.unique_keys.iter().map(|k| k.id));
        ids.extend(e.foreign_keys.iter().map(|k| k.id));
        ids.extend(e.checks.iter().map(|k| k.id));
        ids.extend(e.indexes.iter().map(|k| k.id));
    }
    ids
}

#[test]
fn golden_mysql_shop_to_postgres_without_decisions() {
    let p = load(SHOP_MYSQL);
    let t = transform(&p, Dialect::Postgres, &Mapping::default());
    check_valid(&t);
    insta::assert_snapshot!(t.report.render_text(false));
}

#[test]
fn golden_mysql_shop_to_postgres_with_a_complete_mapping() {
    let p = load(SHOP_MYSQL);
    let t = transform(&p, Dialect::Postgres, &mapping(COMPLETE_MYSQL));
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    insta::assert_snapshot!("mysql_shop_complete_report", t.report.render_text(true));
    insta::assert_snapshot!("mysql_shop_complete_ddl", ddl(&t.project));
    insta::assert_json_snapshot!("mysql_shop_complete_data_rules", t.data.columns);
}

#[test]
fn golden_sqlite_shop_to_postgres() {
    let p = load(SHOP_SQLITE);
    let open = transform(&p, Dialect::Postgres, &Mapping::default());
    check_valid(&open);
    insta::assert_snapshot!("sqlite_shop_open_report", open.report.render_text(false));

    // The `loose` and `tag` tables have types SQLite does not name: `target_type` decides them.
    let t = transform(&p, Dialect::Postgres, &mapping(COMPLETE_SQLITE));
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    check_valid(&t);
    insta::assert_snapshot!("sqlite_shop_decided_report", t.report.render_text(true));
    insta::assert_snapshot!("sqlite_shop_decided_ddl", ddl(&t.project));
}

#[test]
fn unresolved_mapping_is_listed_and_still_writes_a_valid_model() {
    let p = load(SHOP_MYSQL);
    let t = transform(&p, Dialect::Postgres, &Mapping::default());
    assert_eq!(t.report.status, databee_transform::Status::Incomplete);
    let open: Vec<(&str, &str)> = t
        .report
        .unresolved()
        .map(|c| (c.code, c.object.as_str()))
        .collect();
    for (code, object) in [
        ("DB-TRF-006", "shop.customer.status"),
        ("DB-TRF-007", "shop.customer.tags"),
        ("DB-TRF-008", "shop.customer.is_active"),
        ("DB-TRF-009", "shop.customer.id"),
        ("DB-TRF-010", "shop.legacy_event.happened#default"),
        ("DB-TRF-012", "shop.customer.uq_customer_email"),
        ("DB-TRF-013", "shop.customer.idx_customer_name"),
        ("DB-TRF-014", "shop.customer.ft_customer_bio"),
        ("DB-TRF-015", "shop.product.location"),
    ] {
        assert!(
            open.contains(&(code, object)),
            "{code} {object} not in {open:#?}"
        );
    }
    // Every open entry says which decision resolves it, and with which values.
    for c in t.report.unresolved() {
        assert!(c.decision.is_some(), "{}", c.object);
    }
    let diags = t.report.diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.is_error() && d.rule_id == "DB-TRF-006")
    );
    check_valid(&t);
}

#[test]
fn a_unique_key_over_a_case_insensitive_collation_is_a_conflict_until_decided() {
    let p = load(SHOP_MYSQL);
    let t = transform(&p, Dialect::Postgres, &Mapping::default());
    let c = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.customer.uq_customer_email")
        .expect("reported");
    assert_eq!(c.class, Class::Manual);
    assert_eq!(c.code, "DB-TRF-012");
    assert!(c.message.contains("utf8mb4_general_ci"));
    assert!(c.message.contains("conflict"));
    assert_eq!(
        c.options,
        ["citext", "lower_index", "icu_collation", "ignore"]
    );
    assert_eq!(c.file.as_deref(), Some("schema/shop/customer.json"));
    assert_eq!(c.json_path.as_deref(), Some("/unique_keys/0"));

    let decide = |choice: &str| {
        let m = mapping(&format!(
            "[columns.\"shop.customer.email\"]\ncase_insensitive_unique = \"{choice}\"\n"
        ));
        transform(&p, Dialect::Postgres, &m)
    };
    let find = |t: &Transformed| {
        t.report
            .conversions
            .iter()
            .find(|c| c.object == "shop.customer.uq_customer_email" && c.code == "DB-TRF-012")
            .cloned()
            .unwrap()
    };

    let t = decide("citext");
    assert_eq!(find(&t).class, Class::Equivalent);
    assert!(ddl(&t.project).contains("CREATE EXTENSION IF NOT EXISTS \"citext\""));
    assert!(ddl(&t.project).contains("\"email\" citext NOT NULL"));
    assert!(
        t.project
            .entities
            .iter()
            .find(|e| e.name == "customer")
            .unwrap()
            .unique_keys
            .len()
            == 1
    );

    let t = decide("lower_index");
    assert_eq!(find(&t).class, Class::Equivalent);
    let customer = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "customer")
        .unwrap();
    assert!(customer.unique_keys.is_empty());
    let ix = customer
        .indexes
        .iter()
        .find(|i| i.name == "uq_customer_email")
        .unwrap();
    assert!(ix.unique);
    assert!(
        matches!(&ix.parts[0], IndexPart::Expr(Expr { source, .. }) if source == "lower(email)")
    );
    assert!(ddl(&t.project).contains("CREATE UNIQUE INDEX \"uq_customer_email\""));

    let t = decide("icu_collation");
    assert_eq!(find(&t).class, Class::Equivalent);
    let sql = ddl(&t.project);
    assert!(sql.contains("CREATE COLLATION IF NOT EXISTS \"databee_ci\""));
    assert!(sql.contains("COLLATE \"databee_ci\""));

    let t = decide("ignore");
    assert_eq!(find(&t).class, Class::Lossy);
    assert!(find(&t).message.contains("case-sensitive"));
}

#[test]
fn sqlite_nocase_unique_is_the_same_conflict() {
    let p = load(SHOP_SQLITE);
    let t = transform(&p, Dialect::Postgres, &Mapping::default());
    let c = t
        .report
        .unresolved()
        .find(|c| c.code == "DB-TRF-012")
        .expect("the unique key over email COLLATE NOCASE");
    assert!(c.object.starts_with("main.customer."), "{}", c.object);
}

#[test]
fn per_column_decisions_beat_the_defaults_and_typos_are_reported() {
    let p = load(SHOP_MYSQL);
    let m = mapping(
        r#"
[defaults]
tinyint1 = "bool"
[columns."shop.customer.is_active"]
tinyint1 = "smallint"
[columns."shop.customer.nope"]
tinyint1 = "bool"
[expressions."shop.nothing#default"]
drop = true
"#,
    );
    let t = transform(&p, Dialect::Postgres, &m);
    let c = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.customer.is_active" && c.code == "DB-TRF-008")
        .unwrap();
    assert!(c.message.contains("smallint"));
    assert!(
        !t.data.columns.iter().any(|r| r.column == "is_active"),
        "no bool rule for a smallint column"
    );
    let unused: Vec<&str> = t
        .report
        .conversions
        .iter()
        .filter(|c| c.code == "DB-TRF-026")
        .map(|c| c.object.as_str())
        .collect();
    assert_eq!(
        unused,
        [
            "mappings: columns.shop.customer.nope",
            "mappings: expressions.shop.nothing#default"
        ]
    );
}

#[test]
fn untranslatable_expressions_are_manual_with_the_original_and_a_mapping_resolves_them() {
    let mut p = load(SHOP_MYSQL);
    let product = p.entities.iter_mut().find(|e| e.name == "product").unwrap();
    product.checks[0].expr = Expr::new("json_valid(`title`)");
    let check_name = product.checks[0].name.clone();
    let t = transform(&p, Dialect::Postgres, &Mapping::default());
    let c = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == format!("shop.product.{check_name}"))
        .unwrap();
    assert_eq!(c.class, Class::Manual);
    assert_eq!(c.original.as_deref(), Some("json_valid(`title`)"));
    let product = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "product")
        .unwrap();
    assert!(
        !product.checks.iter().any(|k| k.name == check_name),
        "left out until decided"
    );

    let m = mapping(&format!(
        "[expressions.\"shop.product.{check_name}\"]\ntranslate = \"length(title) > 0\"\n"
    ));
    let t = transform(&p, Dialect::Postgres, &m);
    assert!(
        !t.report
            .unresolved()
            .any(|c| c.object == format!("shop.product.{check_name}")),
        "{}",
        t.report.render_text(true)
    );
    let product = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "product")
        .unwrap();
    let k = product
        .checks
        .iter()
        .find(|k| k.name == check_name)
        .unwrap();
    assert_eq!(k.expr.source, "length(title) > 0");
}

#[test]
fn ids_are_kept_and_the_mapping_records_the_rest() {
    let p = load(SHOP_MYSQL);
    let t = transform(&p, Dialect::Postgres, &mapping(COMPLETE_MYSQL));
    let source = object_ids(&p);
    let target = object_ids(&t.project);
    let derived: Vec<_> = target.difference(&source).collect();
    // The enum types of the two ENUM columns and the checks of the two SET columns are new
    // objects with derived IDs.
    assert_eq!(t.project.types.len(), 2);
    assert_eq!(derived.len(), 4);
    for e in &p.entities {
        let te = t
            .project
            .entities
            .iter()
            .find(|x| x.id == e.id)
            .expect("entity kept");
        for f in &e.fields {
            assert!(te.fields.iter().any(|x| x.id == f.id), "{}", f.name);
        }
    }
    // The map lists every source object, dropped ones without a target.
    for id in &source {
        assert!(t.data.id_map.iter().any(|m| m.source == Some(*id)));
    }
    assert!(
        t.data
            .id_map
            .iter()
            .all(|m| m.source != m.target || m.source.is_some())
    );
    // Derived IDs are stable.
    let again = transform(&p, Dialect::Postgres, &mapping(COMPLETE_MYSQL));
    assert_eq!(object_ids(&again.project), target);
}

#[test]
fn identity_columns_get_a_sequence_step_and_no_extension_leaks() {
    let p = load(SHOP_MYSQL);
    let t = transform(&p, Dialect::Postgres, &mapping(COMPLETE_MYSQL));
    let tables: Vec<&str> = t.data.sequences.iter().map(|s| s.table.as_str()).collect();
    for table in [
        "shop.category",
        "shop.customer",
        "shop.orders",
        "shop.product",
        "shop.legacy_event",
        "shop.audit_entry",
    ] {
        assert!(tables.contains(&table), "{table} in {tables:?}");
    }
    // Only PostgreSQL extensions are left in the target.
    let json = serde_json::to_string(
        &t.project
            .entities
            .iter()
            .map(|e| &e.extensions)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!json.contains("mysql"));
    for e in &t.project.entities {
        for f in &e.fields {
            assert!(f.extensions.0.keys().all(|k| k == "postgres"), "{}", f.name);
        }
    }
    assert!(t.project.extensions.is_empty());
    assert_eq!(t.project.dialect, Dialect::Postgres);
}

#[test]
fn datetime_with_a_time_zone_needs_one() {
    let p = load(SHOP_MYSQL);
    // The fixture's time_zone is SYSTEM: no zone is known.
    let m = mapping("[defaults]\ndatetime = \"timestamptz\"\n");
    let t = transform(&p, Dialect::Postgres, &m);
    assert!(
        t.report
            .unresolved()
            .any(|c| c.code == "DB-TRF-011" && c.decision == Some("source_time_zone"))
    );
    let m =
        mapping("[defaults]\ndatetime = \"timestamptz\"\nsource_time_zone = \"Europe/Berlin\"\n");
    let t = transform(&p, Dialect::Postgres, &m);
    assert!(!t.report.unresolved().any(|c| c.code == "DB-TRF-011"));
    let rule = t
        .data
        .columns
        .iter()
        .find(|c| c.column == "placed_at")
        .expect("orders.placed_at is a DATETIME");
    assert_eq!(rule.rules[0].session_time_zone(), Some("Europe/Berlin"));
}

#[test]
fn zero_date_decisions() {
    let p = load(SHOP_MYSQL);
    for (decision, class) in [
        ("null", Class::Lossy),
        ("error", Class::Lossy),
        ("replace", Class::Manual),
    ] {
        let m = mapping(&format!(
            "[columns.\"shop.legacy_event.happened\"]\nzero_date = \"{decision}\"\n"
        ));
        let t = transform(&p, Dialect::Postgres, &m);
        let c = t
            .report
            .conversions
            .iter()
            .find(|c| c.code == "DB-TRF-010")
            .unwrap();
        assert_eq!(c.class, class, "{decision}");
    }
    let m = mapping(
        "[columns.\"shop.legacy_event.happened\"]\nzero_date = \"replace\"\nzero_date_replacement = \"1970-01-01 00:00:00\"\n",
    );
    let t = transform(&p, Dialect::Postgres, &m);
    let e = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "legacy_event")
        .unwrap();
    let f = e.fields.iter().find(|f| f.name == "happened").unwrap();
    assert_eq!(f.default.as_ref().unwrap().source, "'1970-01-01 00:00:00'");
    assert!(!f.nullable);
}

#[test]
fn postgres_to_mysql_and_sqlite_are_best_effort_and_valid() {
    let p = load("neutral_model");
    for target in [Dialect::Mysql, Dialect::Sqlite] {
        let t = transform(&p, target, &Mapping::default());
        check_valid(&t);
        insta::assert_snapshot!(
            format!("neutral_to_{target}_report"),
            t.report.render_text(true)
        );
        let sql = ddl(&t.project);
        insta::assert_snapshot!(format!("neutral_to_{target}_ddl"), sql);
    }
}

#[test]
fn same_dialect_is_reported_not_converted() {
    let p = load("neutral_model");
    let t = transform(&p, Dialect::Postgres, &Mapping::default());
    assert_eq!(t.report.conversions[0].code, "DB-TRF-025");
}

#[test]
fn transformation_is_deterministic() {
    let p = load(SHOP_MYSQL);
    let a = transform(&p, Dialect::Postgres, &mapping(COMPLETE_MYSQL));
    let b = transform(&p, Dialect::Postgres, &mapping(COMPLETE_MYSQL));
    assert_eq!(a.project, b.project);
    assert_eq!(a.report, b.report);
    assert_eq!(a.data, b.data);
}

// Fit.

#[test]
fn golden_fit_of_the_neutral_model() {
    let p = load("neutral_model");
    let fit = databee_transform::fit::fit(&p);
    insta::assert_snapshot!(fit.render_text());
    insta::assert_json_snapshot!(
        "neutral_fit_scores",
        fit.targets
            .iter()
            .map(|t| (t.dialect, t.score, t.rating))
            .collect::<Vec<_>>()
    );
    assert_eq!(fit, databee_transform::fit::fit(&p), "deterministic");
    // PostgreSQL has every feature of the model; the others lose points, and each deduction is explained.
    assert_eq!(fit.targets[0].dialect, Dialect::Postgres);
    assert_eq!(fit.recommendation, Dialect::Postgres);
    for t in &fit.targets {
        let total: u32 = t.deductions.iter().map(|d| d.points).sum();
        assert_eq!(t.score, 100u32.saturating_sub(total));
        for d in t.deductions.iter().filter(|d| d.points > 0) {
            assert!(
                d.reason.ends_with(&format!("-{}", d.points)),
                "{}",
                d.reason
            );
        }
    }
}

#[test]
fn access_patterns_change_the_fit() {
    let mut p = load("neutral_model");
    let base = databee_transform::fit::fit(&p);
    let sqlite = |f: &databee_transform::fit::FitReport| {
        f.targets
            .iter()
            .find(|t| t.dialect == Dialect::Sqlite)
            .unwrap()
            .score
    };
    p.domains.as_mut().unwrap().domains[0].description =
        Some("Orders\naccess: high-concurrency, write-heavy".into());
    let busy = databee_transform::fit::fit(&p);
    assert!(
        sqlite(&busy) < sqlite(&base) - 10,
        "{} {}",
        sqlite(&busy),
        sqlite(&base)
    );
    assert_eq!(
        busy.access_patterns,
        ["Sales: high-concurrency", "Sales: write-heavy"]
    );
    p.domains = None;
    assert!(databee_transform::fit::fit(&p).access_patterns.is_empty());
}

#[test]
fn fit_of_a_mysql_model_names_the_alternatives() {
    let p = load(SHOP_MYSQL);
    let fit = databee_transform::fit::fit(&p);
    let pg = fit
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Postgres)
        .unwrap();
    let ft = pg
        .deductions
        .iter()
        .find(|d| d.feature == "full-text indexes")
        .unwrap();
    assert_eq!(ft.support, "partial");
    assert!(ft.reason.contains("tsvector"));
    let my = fit
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Mysql)
        .unwrap();
    assert!(my.conversion.is_none());
    assert!(pg.conversion.as_ref().unwrap().manual > 0);
}
