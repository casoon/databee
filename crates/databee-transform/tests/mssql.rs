//! SQL Server to PostgreSQL: golden reports, the acceptance and the decisions.

mod common;

use common::*;
use databee_model::{Dialect, Mapping, Project};
use databee_transform::{Class, Transformed, ValueRule, transform};
use serde_json::json;

const SHOP: &str = "shop_mssql_model";
const COMPLETE: &str = include_str!("../../../tests/fixtures/mappings/shop_mssql_to_postgres.toml");

fn to_pg(p: &Project, m: &Mapping) -> Transformed {
    transform(p, Dialect::Postgres, m)
}

fn ddl(p: &Project) -> String {
    let artifact = databee_postgres::emit_ddl(p).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        artifact
            .diagnostics
            .iter()
            .all(|d| d.rule_id == "DB-DDL-003"),
        "{:?}",
        artifact.diagnostics
    );
    let mut out = String::new();
    for s in &artifact.statements {
        out.push_str(&s.sql);
        out.push_str(";\n");
    }
    out
}

fn check_valid(t: &Transformed) {
    let found: Vec<String> = databee_validate::validate(&t.project)
        .iter()
        .filter(|d| d.is_error())
        .map(ToString::to_string)
        .collect();
    assert!(found.is_empty(), "{found:#?}");
}

fn entry<'a>(t: &'a Transformed, code: &str, object: &str) -> &'a databee_transform::Conversion {
    t.report
        .conversions
        .iter()
        .find(|c| c.code == code && c.object == object)
        .unwrap_or_else(|| panic!("{code} {object} in\n{}", t.report.render_text(true)))
}

/// Sets the T-SQL type of a column of the fixture.
fn set_type(p: &mut Project, table: &str, column: &str, sql: &str) {
    let e = p.entities.iter_mut().find(|e| e.name == table).unwrap();
    let f = e.fields.iter_mut().find(|f| f.name == column).unwrap();
    let mut ext = f
        .extensions
        .0
        .remove("mssql")
        .map_or_else(|| json!({}), |x| x.data);
    ext["type"] = json!(sql);
    f.extensions.0.insert(
        "mssql".into(),
        databee_model::Extension {
            version: 1,
            data: ext,
        },
    );
}

#[test]
fn golden_shop_to_postgres_without_decisions() {
    let p = load(SHOP);
    let t = to_pg(&p, &Mapping::default());
    check_valid(&t);
    assert_eq!(t.report.status, databee_transform::Status::Incomplete);
    insta::assert_snapshot!("mssql_shop_open_report", t.report.render_text(false));
}

#[test]
fn golden_shop_to_postgres_with_a_complete_mapping() {
    let p = load(SHOP);
    let t = to_pg(&p, &mapping(COMPLETE));
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    insta::assert_snapshot!("mssql_shop_complete_report", t.report.render_text(true));
    insta::assert_snapshot!("mssql_shop_complete_ddl", ddl(&t.project));
    insta::assert_json_snapshot!("mssql_shop_complete_data_rules", t.data.columns);
}

/// The acceptance: native objects that cannot be transferred are in the compatibility report,
/// with their reason.
#[test]
fn objects_without_a_counterpart_are_in_the_compatibility_report() {
    let p = load(SHOP);
    let t = to_pg(&p, &Mapping::default());
    insta::assert_snapshot!(
        "mssql_shop_compatibility_findings",
        t.report
            .conversions
            .iter()
            .filter(|c| matches!(c.class, Class::Manual | Class::Unsupported))
            .map(|c| format!(
                "{} {} {}: {}",
                c.code,
                c.class.as_str(),
                c.object,
                c.message
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
    for (object, kind) in [
        ("shop.usp_recent_orders", "procedure"),
        ("shop.order.tr_order_touch", "trigger"),
        ("shop.fn_line_total", "function"),
        ("shop.v_open_orders", "view"),
        ("shop.seq_invoice", "sequence"),
        ("shop.syn_customer", "synonym"),
        ("shop.event_log", "partitioned table"),
        ("shop.price", "system-versioned table"),
        ("shop_reader", "database role"),
    ] {
        let c = entry(&t, "DB-TRF-021", object);
        assert_eq!(c.class, Class::Unsupported);
        assert!(c.message.starts_with(kind), "{}", c.message);
        assert!(c.message.contains("not transferable"), "{}", c.message);
    }
    for (code, object) in [
        ("DB-TRF-039", "shop.all_types.c_hierarchyid"),
        ("DB-TRF-039", "shop.all_types.c_variant"),
        ("DB-TRF-039", "shop.category.node"),
        ("DB-TRF-039", "shop.setting.value"),
        ("DB-TRF-015", "shop.all_types.c_geometry"),
        ("DB-TRF-015", "shop.all_types.c_geography"),
        ("DB-TRF-036", "shop.sync_state.token"),
        ("DB-TRF-005", "shop.product.price_cents#generated"),
        ("DB-TRF-012", "shop.product.uq_product_sku"),
        ("DB-TRF-012", "shop.customer.ux_customer_display"),
        ("DB-TRF-012", "shop.setting#primary_key"),
    ] {
        assert_eq!(entry(&t, code, object).class, Class::Manual, "{object}");
    }
    let c = entry(&t, "DB-TRF-039", "shop.all_types.c_hierarchyid");
    assert_eq!(c.decision, Some("target_type"));
    assert!(c.options.contains(&"text"));
}

#[test]
fn types_and_defaults_are_converted_by_class() {
    let p = load(SHOP);
    let t = to_pg(&p, &mapping(COMPLETE));
    let class = |code: &str, object: &str| entry(&t, code, object).class;
    assert_eq!(class("DB-TRF-001", "shop.all_types.c_bigint"), Class::Exact);
    assert_eq!(
        class("DB-TRF-001", "shop.all_types.c_bit"),
        Class::Equivalent
    );
    assert_eq!(
        class("DB-TRF-035", "shop.all_types.c_tinyint"),
        Class::Equivalent
    );
    assert_eq!(
        class("DB-TRF-034", "shop.all_types.c_money"),
        Class::Equivalent
    );
    assert_eq!(
        class("DB-TRF-038", "shop.all_types.c_datetimeoffset"),
        Class::Lossy
    );
    assert_eq!(
        class("DB-TRF-001", "shop.all_types.c_uniqueidentifier"),
        Class::Equivalent
    );
    assert_eq!(
        class("DB-TRF-001", "shop.all_types.c_datetime2"),
        Class::Exact
    );
    assert_eq!(class("DB-TRF-036", "shop.sync_state.token"), Class::Lossy);
    assert_eq!(class("DB-TRF-002", "shop.customer.id"), Class::Equivalent);
    assert!(
        entry(&t, "DB-TRF-002", "shop.customer.id")
            .message
            .contains("START WITH 1000 INCREMENT BY 5")
    );
    assert_eq!(
        class("DB-TRF-003", "shop.customer.is_active#default"),
        Class::Equivalent
    );
    assert_eq!(
        class("DB-TRF-018", "shop.customer.country"),
        Class::Equivalent
    );
    assert_eq!(
        class("DB-TRF-016", "shop.customer.ix_customer_created"),
        Class::Equivalent
    );

    // The expressions of the fixture.
    let sql = ddl(&t.project);
    for part in [
        "\"is_active\" boolean DEFAULT true NOT NULL",
        "\"country\" character(2) COLLATE \"C\" DEFAULT 'DE' NOT NULL",
        "DEFAULT (CURRENT_TIMESTAMP AT TIME ZONE 'UTC')",
        "GENERATED ALWAYS AS (CAST(price * (1.19) AS numeric(10,2))) STORED",
        "CAST(trunc(price * (100)) AS integer)",
        "CHECK (length(rtrim(sku)) > (2))",
        "CHECK (status = 'shipped' or status = 'paid' or status = 'new')",
        "CREATE UNIQUE INDEX \"ux_customer_display\" ON \"shop\".\"customer\" (\"display_name\") WHERE display_name is not null",
        "INCLUDE (title, stock)",
        "WHERE status <> 'shipped'",
        "(START WITH 1000 INCREMENT BY 5)",
        "\"display_name\" citext",
    ] {
        assert!(sql.contains(part), "{part} in\n{sql}");
    }
    // Ids are kept, nothing of SQL Server is left.
    let ids = |p: &Project| {
        p.entities
            .iter()
            .flat_map(|e| e.fields.iter().map(|f| f.id))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&p), ids(&t.project));
    for e in &t.project.entities {
        for f in &e.fields {
            assert!(f.extensions.0.keys().all(|k| k == "postgres"), "{}", f.name);
        }
    }
    assert!(t.project.extensions.0.keys().all(|k| k == "postgres"));
    assert_eq!(t.project.dialect, Dialect::Postgres);
    let again = to_pg(&p, &mapping(COMPLETE));
    assert_eq!(t.project, again.project);
    assert_eq!(t.report, again.report);
    assert_eq!(t.data, again.data);
}

#[test]
fn identity_counters_set_the_sequences_after_the_transfer() {
    let p = load(SHOP);
    let t = to_pg(&p, &mapping(COMPLETE));
    let tables: Vec<&str> = t.data.sequences.iter().map(|s| s.table.as_str()).collect();
    for table in [
        "shop.category",
        "shop.customer",
        "shop.order",
        "shop.product",
    ] {
        assert!(tables.contains(&table), "{table} in {tables:?}");
    }
}

#[test]
fn tinyint_money_and_computed_columns_follow_their_decisions() {
    let p = load(SHOP);
    let m = mapping(
        r#"
[defaults]
case_insensitive_unique = "ignore"
rowversion = "bigint"
spatial = "postgis"
tinyint_range = "plain"
money = "money"
computed_column = "drop"
target_type = "text"
"#,
    );
    let t = to_pg(&p, &m);
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    let sql = ddl(&t.project);
    assert!(!sql.contains("_range"), "no check without the range");
    assert!(sql.contains("\"c_money\" money"), "{sql}");
    assert!(sql.contains("\"price_cents\" integer,"), "{sql}");
    assert!(sql.contains("\"c_geometry\" geometry"), "{sql}");
    assert!(
        sql.contains("CREATE EXTENSION IF NOT EXISTS \"postgis\""),
        "{sql}"
    );
    assert_eq!(
        entry(&t, "DB-TRF-035", "shop.all_types.c_tinyint").class,
        Class::Lossy
    );
    assert_eq!(
        entry(&t, "DB-TRF-034", "shop.all_types.c_money").class,
        Class::Lossy
    );
    assert_eq!(
        entry(&t, "DB-TRF-005", "shop.product.price_cents#generated").class,
        Class::Lossy
    );
    // The token becomes a number; its rule reads the hex text.
    let rules = t
        .data
        .columns
        .iter()
        .find(|c| c.column == "token")
        .expect("rule of the rowversion");
    assert_eq!(rules.rules, [ValueRule::HexToBigint]);
    assert!(sql.contains("\"token\" bigint NOT NULL"), "{sql}");
}

#[test]
fn a_dropped_rowversion_leaves_no_column() {
    let p = load(SHOP);
    let m = mapping(&format!(
        "{COMPLETE}\n[columns.\"shop.sync_state.token\"]\nrowversion = \"drop\"\n"
    ));
    let t = to_pg(&p, &m);
    check_valid(&t);
    let sync = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "sync_state")
        .unwrap();
    assert!(sync.fields.iter().all(|f| f.name != "token"));
    assert_eq!(
        entry(&t, "DB-TRF-036", "shop.sync_state.token").class,
        Class::Lossy
    );
    assert!(
        t.data
            .id_map
            .iter()
            .any(|e| e.name == "shop.sync_state.token" && e.target.is_none())
    );
}

#[test]
fn case_insensitive_unique_keys_have_all_four_resolutions() {
    let p = load(SHOP);
    for (choice, expect) in [
        ("citext", "citext"),
        ("icu_collation", "databee_ci"),
        ("lower_index", "lower(sku)"),
        ("ignore", "UNIQUE (\"sku\")"),
    ] {
        let m = mapping(&COMPLETE.replace("\"citext\"", &format!("\"{choice}\"")));
        let t = to_pg(&p, &m);
        check_valid(&t);
        assert_eq!(t.report.counts.manual, 0, "{choice}");
        let sql = ddl(&t.project);
        assert!(sql.contains(expect), "{choice}: {expect} in\n{sql}");
    }
}

#[test]
fn time_types_beyond_microseconds_get_a_rule_and_a_lossy_entry() {
    let mut p = load(SHOP);
    set_type(&mut p, "all_types", "c_datetime2", "datetime2(7)");
    set_type(&mut p, "all_types", "c_time", "time(7)");
    set_type(&mut p, "all_types", "c_datetimeoffset", "datetimeoffset(7)");
    let t = to_pg(&p, &mapping(COMPLETE));
    assert_eq!(
        entry(&t, "DB-TRF-037", "shop.all_types.c_datetime2").class,
        Class::Lossy
    );
    assert_eq!(
        entry(&t, "DB-TRF-037", "shop.all_types.c_time").class,
        Class::Lossy
    );
    assert_eq!(
        entry(&t, "DB-TRF-037", "shop.all_types.c_datetimeoffset").class,
        Class::Lossy
    );
    for column in ["c_datetime2", "c_time", "c_datetimeoffset"] {
        let r = t.data.columns.iter().find(|c| c.column == column).unwrap();
        assert_eq!(
            r.rules,
            [ValueRule::TruncateFraction { digits: 6 }],
            "{column}"
        );
    }
    let sql = ddl(&t.project);
    assert!(
        sql.contains("\"c_datetime2\" timestamp without time zone"),
        "{sql}"
    );
    assert!(sql.contains("\"c_time\" time without time zone"), "{sql}");
}

#[test]
fn untranslatable_expressions_are_manual_and_the_mapping_translates_them() {
    let mut p = load(SHOP);
    let e = p.entities.iter_mut().find(|e| e.name == "product").unwrap();
    e.checks[0].expr = databee_model::Expr::new("[title] LIKE N'%x%'");
    let name = e.checks[0].name.clone();
    let t = to_pg(&p, &mapping(COMPLETE));
    let object = format!("shop.product.{name}");
    let c = entry(&t, "DB-TRF-024", &object);
    assert_eq!(c.class, Class::Manual);
    assert_eq!(c.original.as_deref(), Some("[title] LIKE N'%x%'"));
    check_valid(&t);
    let m = mapping(&format!(
        "{COMPLETE}\n[expressions.\"{object}\"]\ntranslate = \"title LIKE '%x%'\"\n"
    ));
    let t = to_pg(&p, &m);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    assert!(ddl(&t.project).contains("title LIKE '%x%'"));
}

#[test]
fn mixed_case_names_and_string_concatenation_in_checks() {
    let mut p = load(SHOP);
    let e = p.entities.iter_mut().find(|e| e.name == "product").unwrap();
    e.checks[0].expr = databee_model::Expr::new("[sku]+N'-'+[title]<>N''");
    let t = to_pg(&p, &mapping(COMPLETE));
    assert!(ddl(&t.project).contains("sku || '-' || title <> ''"));
}

// Fit.

#[test]
fn golden_fit_of_the_sqlserver_shop() {
    let p = load(SHOP);
    let fit = databee_transform::fit::fit(&p);
    insta::assert_snapshot!(fit.render_text());
    assert_eq!(fit, databee_transform::fit::fit(&p), "deterministic");
    let mssql = fit
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Mssql)
        .unwrap();
    assert!(mssql.conversion.is_none());
    let pg = fit
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Postgres)
        .unwrap();
    assert!(pg.conversion.as_ref().unwrap().manual > 0);
    for t in fit.targets.iter().filter(|t| {
        matches!(
            t.dialect,
            Dialect::Mysql | Dialect::Sqlite | Dialect::Mongodb
        )
    }) {
        assert!(t.conversion.is_none(), "{}", t.dialect);
    }
    // The model has every feature of its own dialect.
    let native = mssql
        .deductions
        .iter()
        .find(|d| d.feature == "native types")
        .unwrap();
    assert_eq!(native.points, 0);
}

#[test]
fn sqlserver_in_the_fit_is_honest_about_what_it_lacks() {
    let p = load("neutral_model");
    let fit = databee_transform::fit::fit(&p);
    let mssql = fit
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Mssql)
        .unwrap();
    let by = |feature: &str| mssql.deductions.iter().find(|d| d.feature == feature);
    if let Some(d) = by("array columns") {
        assert_eq!(d.support, "none");
    }
    if let Some(d) = by("partial indexes") {
        assert_eq!(d.support, "full", "filtered indexes");
    }
    if let Some(d) = by("JSON columns") {
        assert_eq!(d.support, "partial");
        assert!(d.reason.contains("ISJSON"));
    }
    if let Some(d) = by("enum types") {
        assert_eq!(d.support, "partial");
    }
    assert!(mssql.conversion.is_none());
}
