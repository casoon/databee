//! Document to relational and relational to document transformations: golden designs and
//! reports, the explicit decisions and the data rules.

mod common;

use common::*;
use databee_model::{Dialect, Field, LogicalType, Project};
use databee_transform::docdata::{assemble, explode};
use databee_transform::{Class, Transformed, transform};
use serde_json::{Value, json};

const SHOP_MONGODB: &str = "shop_mongodb_model";
const ORDERS_PG: &str = "orders_pg_model";

const NORMALIZE: &str =
    include_str!("../../../tests/fixtures/mappings/shop_mongodb_to_postgres_normalize.toml");

const JSONB: &str =
    include_str!("../../../tests/fixtures/mappings/shop_mongodb_to_postgres_jsonb.toml");

const EMBED: &str =
    include_str!("../../../tests/fixtures/mappings/orders_pg_to_mongodb_embed.toml");

const REFERENCE: &str =
    include_str!("../../../tests/fixtures/mappings/orders_pg_to_mongodb_reference.toml");

fn run(p: &Project, to: Dialect, m: &str) -> Transformed {
    transform(p, to, &mapping(m))
}

fn type_text(f: &Field) -> String {
    let bson = f
        .extensions
        .0
        .get("mongodb")
        .and_then(|e| e.data.get("bson_type"))
        .and_then(Value::as_str)
        .map(|b| format!("<{b}>"))
        .unwrap_or_default();
    let base = match &f.ty {
        LogicalType::Array { item } => format!("array of {item:?}"),
        other => format!("{other:?}"),
    };
    format!("{base}{bson}")
}

fn tree(fields: &[Field], indent: usize, out: &mut String) {
    for f in fields {
        out.push_str(&format!(
            "{}{} {}{}{}\n",
            " ".repeat(indent),
            f.name,
            type_text(f),
            if f.nullable { " null" } else { "" },
            if f.optional { " optional" } else { "" },
        ));
        tree(&f.children, indent + 2, out);
    }
}

/// The target design as text: collections with nested fields, keys and indexes.
fn design(p: &Project) -> String {
    let mut out = String::new();
    for e in &p.entities {
        out.push_str(&format!("{} {:?}\n", e.name, e.kind));
        tree(&e.fields, 2, &mut out);
        let names = |ids: &[databee_model::Id]| {
            ids.iter()
                .map(|id| find(&e.fields, *id).unwrap_or("?".into()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if let Some(pk) = &e.primary_key {
            out.push_str(&format!("  primary key ({})\n", names(&pk.fields)));
        }
        for i in &e.indexes {
            out.push_str(&format!(
                "  index {}{} ({}){}\n",
                i.name,
                if i.unique { " unique" } else { "" },
                i.parts
                    .iter()
                    .map(|p| match p {
                        databee_model::IndexPart::Field(id) =>
                            find(&e.fields, *id).unwrap_or("?".into()),
                        databee_model::IndexPart::Expr(x) => x.source.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                i.predicate
                    .as_ref()
                    .map(|x| format!(" where {}", x.source))
                    .unwrap_or_default()
            ));
        }
        for k in &e.foreign_keys {
            let target = p
                .entities
                .iter()
                .find(|t| t.id == k.target_entity)
                .map_or("?", |t| t.name.as_str());
            out.push_str(&format!(
                "  reference {} ({}) -> {target} [{:?}]\n",
                k.name,
                names(&k.fields),
                k.meta.origin
            ));
        }
    }
    out
}

fn find(fields: &[Field], id: databee_model::Id) -> Option<String> {
    for f in fields {
        if f.id == id {
            return Some(f.name.clone());
        }
        if let Some(n) = find(&f.children, id) {
            return Some(format!("{}.{n}", f.name));
        }
    }
    None
}

fn script(p: &Project) -> String {
    databee_mongodb::emit_script(p)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .to_sql()
}

fn pg_ddl(p: &Project) -> String {
    let artifact = databee_postgres::emit_ddl(p).unwrap_or_else(|e| panic!("{e:?}"));
    artifact
        .statements
        .iter()
        .map(|s| format!("{};\n", s.sql))
        .collect()
}

fn check_valid(t: &Transformed) {
    let found: Vec<String> = databee_validate::validate(&t.project)
        .iter()
        .filter(|d| d.is_error())
        .map(ToString::to_string)
        .collect();
    assert!(found.is_empty(), "{found:#?}");
}

fn open_decisions(t: &Transformed) -> Vec<(&'static str, String)> {
    t.report
        .unresolved()
        .map(|c| (c.decision.unwrap_or("-"), c.object.clone()))
        .collect()
}

// ---------------------------------------------------------------------------------------
// PostgreSQL to MongoDB
// ---------------------------------------------------------------------------------------

#[test]
fn every_relationship_is_an_open_decision_with_a_recommendation() {
    let p = load(ORDERS_PG);
    let t = run(&p, Dialect::Mongodb, "");
    check_valid(&t);
    let open = open_decisions(&t);
    let relationships: Vec<_> = open.iter().filter(|(d, _)| *d == "relationship").collect();
    assert_eq!(relationships.len(), 6, "{open:#?}");
    // The one other open entry is the partial filter of an index.
    assert_eq!(open.len(), 7);
    for c in t
        .report
        .unresolved()
        .filter(|c| c.decision == Some("relationship"))
    {
        assert_eq!(c.options, ["embed", "reference"]);
        let r = c.recommendation.as_deref().expect("a recommendation");
        assert!(
            r.starts_with("embed (") || r.starts_with("reference ("),
            "{r}"
        );
    }
    // Until decided every child stays a collection.
    assert_eq!(t.project.entities.len(), 7);
    insta::assert_snapshot!("pg_orders_open_report", t.report.render_text(true));
}

#[test]
fn recommendations_follow_the_access_patterns_of_the_domains() {
    let mut p = load(ORDERS_PG);
    let report = |p: &Project| {
        let t = run(p, Dialect::Mongodb, "");
        t.report
            .unresolved()
            .map(|c| {
                (
                    c.object.clone(),
                    c.recommendation.clone().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>()
    };
    let pick = |rows: &[(String, String)], needle: &str| {
        rows.iter()
            .find(|(o, _)| o.starts_with(needle))
            .map(|(_, r)| r.clone())
            .unwrap()
    };
    let read_heavy = report(&p);
    assert!(
        pick(&read_heavy, "shop.customer_profiles.customer_id").starts_with("embed (read-heavy")
    );
    // The order items belong to their order (their key contains it), not to the product.
    assert!(pick(&read_heavy, "shop.order_items.order_id").starts_with("embed ("));
    assert!(pick(&read_heavy, "shop.order_items.product_id").starts_with("reference ("));
    // Orders are referred to by other tables.
    assert!(pick(&read_heavy, "shop.orders.customer_id").starts_with("reference ("));

    for d in &mut p.domains.as_mut().unwrap().domains {
        d.description = Some("Orders.\naccess: write-heavy, analytics".into());
    }
    let write_heavy = report(&p);
    assert!(pick(&write_heavy, "shop.customer_profiles.customer_id").starts_with("reference ("));
    assert!(pick(&write_heavy, "shop.customer_profiles.customer_id").contains("write-heavy"));

    p.domains = None;
    let none = report(&p);
    let profile = pick(&none, "shop.customer_profiles.customer_id");
    assert!(
        profile.contains("1:1") && !profile.contains("read-heavy"),
        "{profile}"
    );
}

#[test]
fn embed_design_report_and_script() {
    let p = load(ORDERS_PG);
    let t = run(&p, Dialect::Mongodb, EMBED);
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    insta::assert_snapshot!("pg_orders_embed_design", design(&t.project));
    insta::assert_snapshot!("pg_orders_embed_report", t.report.render_text(false));
    insta::assert_snapshot!("pg_orders_embed_script", script(&t.project));
    insta::assert_snapshot!(
        "pg_orders_embed_data_rules",
        serde_json::to_string_pretty(&t.data.documents).unwrap()
    );
}

#[test]
fn reference_design_report_and_script() {
    let p = load(ORDERS_PG);
    let t = run(&p, Dialect::Mongodb, REFERENCE);
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    // Seven tables stay seven collections.
    assert_eq!(t.project.entities.len(), 7);
    insta::assert_snapshot!("pg_orders_reference_design", design(&t.project));
    insta::assert_snapshot!("pg_orders_reference_report", t.report.render_text(false));
    insta::assert_snapshot!("pg_orders_reference_script", script(&t.project));
}

#[test]
fn the_report_explains_the_treatment_of_every_relationship() {
    let p = load(ORDERS_PG);
    for (m, expect_embedded) in [(EMBED, 4usize), (REFERENCE, 0)] {
        let t = run(&p, Dialect::Mongodb, m);
        let rels: Vec<_> = t
            .report
            .conversions
            .iter()
            .filter(|c| c.code == "DB-TRF-032")
            .collect();
        let fks: usize = p.entities.iter().map(|e| e.foreign_keys.len()).sum();
        assert_eq!(rels.len(), fks, "one entry per foreign key");
        let embedded = rels
            .iter()
            .filter(|c| c.message.contains("is embedded in") || c.message.contains("collapses"))
            .count();
        assert_eq!(embedded, expect_embedded);
        for c in rels {
            assert!(c.recommendation.is_some(), "{}", c.object);
            assert!(c.decision == Some("relationship"));
            if c.message.contains("is embedded in") {
                assert!(c.message.contains("Document size"), "{}", c.message);
                assert!(c.message.contains("Write paths"), "{}", c.message);
                assert_eq!(c.class, Class::Equivalent);
            } else if c.message.contains("as a reference to") {
                assert_eq!(c.class, Class::Lossy);
                assert!(c.message.contains("enforces no foreign keys"));
            }
        }
    }
}

#[test]
fn an_embedding_that_cannot_be_carried_out_is_an_open_decision() {
    let p = load(ORDERS_PG);
    // The order items cannot live in the order and in the product.
    let both = r#"
[columns."shop.order_items.order_id"]
relationship = "embed"
[columns."shop.order_items.product_id"]
relationship = "embed"
[defaults]
relationship = "reference"
"#;
    let t = run(&p, Dialect::Mongodb, both);
    let open: Vec<_> = open_decisions(&t)
        .into_iter()
        .filter(|(d, _)| *d == "relationship")
        .collect();
    assert_eq!(open.len(), 1, "{open:#?}");
    assert!(open[0].1.starts_with("shop.order_items.product_id"));
    let c = t
        .report
        .unresolved()
        .find(|c| c.decision == Some("relationship"))
        .unwrap();
    assert!(
        c.message.contains("already embedded in orders"),
        "{}",
        c.message
    );
    assert_eq!(c.options, ["reference"]);
    check_valid(&t);
}

#[test]
fn the_ids_of_the_source_stay_in_the_target() {
    let p = load(ORDERS_PG);
    let t = run(&p, Dialect::Mongodb, EMBED);
    let ids: std::collections::BTreeSet<_> = {
        fn walk(fs: &[Field], out: &mut std::collections::BTreeSet<databee_model::Id>) {
            for f in fs {
                out.insert(f.id);
                walk(&f.children, out);
            }
        }
        let mut out = std::collections::BTreeSet::new();
        for e in &t.project.entities {
            walk(&e.fields, &mut out);
        }
        out
    };
    let customers = p.entities.iter().find(|e| e.name == "customers").unwrap();
    // The primary key column is the field `_id`.
    assert_eq!(
        t.project
            .entities
            .iter()
            .find(|e| e.name == "customers")
            .unwrap()
            .fields[0]
            .id,
        customers.fields[0].id
    );
    for name in ["orders", "order_items"] {
        let src = p.entities.iter().find(|e| e.name == name).unwrap();
        for f in &src.fields {
            let key_column = ["customer_id", "order_id"].contains(&f.name.as_str());
            assert_eq!(ids.contains(&f.id), !key_column, "{name}.{}", f.name);
        }
    }
    // A mapping entry that matches nothing is reported.
    let typo = run(
        &p,
        Dialect::Mongodb,
        "[columns.\"shop.orders.nothing\"]\nrelationship = \"embed\"\n",
    );
    assert!(
        typo.report
            .conversions
            .iter()
            .any(|c| c.code == "DB-TRF-026")
    );
}

#[test]
fn rows_become_documents_by_the_data_rules() {
    let p = load(ORDERS_PG);
    let t = run(&p, Dialect::Mongodb, EMBED);
    let plan = |name: &str| {
        t.data
            .documents
            .to_documents
            .iter()
            .find(|d| d.collection == format!("shop.{name}"))
            .unwrap()
    };
    assert_eq!(
        t.data.documents.to_documents.len(),
        3,
        "customers, products and tags are the roots"
    );
    let row = |pairs: &[(&str, Value)]| {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect::<databee_transform::docdata::Row>()
    };
    let mut rows = databee_transform::docdata::Rows::new();
    rows.insert(
        "shop.customers".into(),
        vec![row(&[
            ("id", json!(1)),
            ("name", json!("Ada")),
            ("email", json!("ada@example.com")),
            ("created_at", json!("2024-01-01T10:00:00Z")),
        ])],
    );
    rows.insert(
        "shop.customer_profiles".into(),
        vec![row(&[
            ("customer_id", json!(1)),
            ("bio", json!("hi")),
            ("website", Value::Null),
        ])],
    );
    rows.insert(
        "shop.orders".into(),
        vec![
            row(&[
                ("id", json!(11)),
                ("customer_id", json!(1)),
                ("placed_at", json!("2024-03-02T12:00:00Z")),
                ("status", json!("paid")),
                ("total", json!("20.00")),
            ]),
            row(&[
                ("id", json!(10)),
                ("customer_id", json!(1)),
                ("placed_at", json!("2024-03-01T12:00:00Z")),
                ("status", json!("new")),
                ("total", json!("5.50")),
            ]),
        ],
    );
    rows.insert(
        "shop.order_items".into(),
        vec![
            row(&[
                ("order_id", json!(10)),
                ("line_no", json!(2)),
                ("product_id", json!(7)),
                ("qty", json!(1)),
                ("unit_price", json!("2.00")),
            ]),
            row(&[
                ("order_id", json!(10)),
                ("line_no", json!(1)),
                ("product_id", json!(8)),
                ("qty", json!(3)),
                ("unit_price", json!("1.17")),
            ]),
        ],
    );
    let docs = assemble(&rows, plan("customers")).unwrap();
    assert_eq!(docs.len(), 1);
    let d = &docs[0];
    assert_eq!(d["_id"], json!({"$numberLong": "1"}));
    assert_eq!(d["created_at"], json!({"$date": "2024-01-01T10:00:00Z"}));
    assert_eq!(d["customer_profiles"]["bio"], "hi");
    let orders = d["orders"].as_array().unwrap();
    assert_eq!(
        orders.iter().map(|o| o["id"].clone()).collect::<Vec<_>>(),
        [json!({"$numberLong": "10"}), json!({"$numberLong": "11"})]
    );
    assert_eq!(orders[0]["total"], json!({"$numberDecimal": "5.50"}));
    let items = orders[0]["order_items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["line_no"], 1, "ordered by the rest of the key");
    assert_eq!(items[0]["product_id"], json!({"$numberLong": "8"}));
    assert!(
        items[0].get("order_id").is_none(),
        "the key of the parent falls away"
    );
    assert!(
        orders[1]
            .get("order_items")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_reference_design_goes_back_to_postgres_without_any_decision() {
    let p = load(ORDERS_PG);
    let docs = run(&p, Dialect::Mongodb, REFERENCE);
    // The declared references become foreign keys again; nothing nested, nothing to decide.
    let back = run(
        &docs.project,
        Dialect::Postgres,
        "[defaults]\nobject_id = \"char24\"\n[expressions.\"shop.orders.orders_paid_idx#predicate\"]\ndrop = true\n",
    );
    assert_eq!(
        back.report.counts.manual,
        0,
        "{}",
        back.report.render_text(true)
    );
    let fks: usize = back
        .project
        .entities
        .iter()
        .map(|e| e.foreign_keys.len())
        .sum();
    assert_eq!(fks, 6);
}

// ---------------------------------------------------------------------------------------
// MongoDB to PostgreSQL
// ---------------------------------------------------------------------------------------

#[test]
fn the_shop_collections_need_a_decision_for_every_nested_or_ambiguous_part() {
    let p = load(SHOP_MONGODB);
    let t = run(&p, Dialect::Postgres, "");
    check_valid(&t);
    let open = open_decisions(&t);
    let by = |d: &str| open.iter().filter(|(k, _)| *k == d).count();
    assert_eq!(by("object_id"), 8, "{open:#?}");
    assert_eq!(by("union"), 3);
    assert_eq!(by("embedded"), 7);
    assert_eq!(by("reference_fk"), 4);
    assert_eq!(by("expressions"), 1);
    assert_eq!(by("fulltext"), 1);
    // The placeholders keep the model valid and emit as DDL.
    pg_ddl(&t.project);
    insta::assert_snapshot!("mongo_shop_open_report", t.report.render_text(true));
}

#[test]
fn nothing_inferred_is_enforced_without_a_decision() {
    let p = load(SHOP_MONGODB);
    let t = run(&p, Dialect::Postgres, "");
    assert!(t.project.entities.iter().all(|e| e.foreign_keys.is_empty()));
    assert!(!pg_ddl(&t.project).contains("FOREIGN KEY"));
    // With the decision: the three references that are columns; the fourth is inside `items`.
    let with_fk = run(
        &p,
        Dialect::Postgres,
        "[defaults]\nreference_fk = true\nobject_id = \"char24\"\n",
    );
    assert_eq!(pg_ddl(&with_fk.project).matches("FOREIGN KEY").count(), 3);
    assert!(
        with_fk
            .report
            .conversions
            .iter()
            .any(|c| c.code == "DB-TRF-030"
                && c.class == Class::Lossy
                && c.message.contains("inside a jsonb column"))
    );
}

#[test]
fn normalize_design_report_ddl_and_data_rules() {
    let p = load(SHOP_MONGODB);
    let t = run(&p, Dialect::Postgres, NORMALIZE);
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    insta::assert_snapshot!("mongo_shop_normalize_report", t.report.render_text(true));
    insta::assert_snapshot!("mongo_shop_normalize_ddl", pg_ddl(&t.project));
    insta::assert_snapshot!(
        "mongo_shop_normalize_data_rules",
        serde_json::to_string_pretty(&t.data.documents).unwrap()
    );
}

#[test]
fn jsonb_design_report_and_ddl() {
    let p = load(SHOP_MONGODB);
    let t = run(&p, Dialect::Postgres, JSONB);
    check_valid(&t);
    assert_eq!(t.report.counts.manual, 0, "{}", t.report.render_text(true));
    insta::assert_snapshot!("mongo_shop_jsonb_report", t.report.render_text(true));
    insta::assert_snapshot!("mongo_shop_jsonb_ddl", pg_ddl(&t.project));
}

#[test]
fn not_null_only_for_required_fields_that_cannot_be_null() {
    let p = load(SHOP_MONGODB);
    let t = run(&p, Dialect::Postgres, NORMALIZE);
    let customers = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "customers")
        .unwrap();
    let col = |n: &str| customers.fields.iter().find(|f| f.name == n).unwrap();
    // Required in every sampled document (inferred): NOT NULL.
    assert!(!col("name").nullable && !col("created_at").nullable);
    // Optional, null or both: nullable.
    assert!(col("phone").nullable);
    assert!(col("birthday").nullable);
    assert!(col("loyalty_points").nullable);
    // A required field of an object that may be absent is nullable once flattened.
    assert!(col("address_street").nullable);
    // Declared required by the validator: NOT NULL, whatever the sample says.
    let products = t
        .project
        .entities
        .iter()
        .find(|e| e.name == "products")
        .unwrap();
    assert!(
        !products
            .fields
            .iter()
            .find(|f| f.name == "sku")
            .unwrap()
            .nullable
    );
    assert!(
        products
            .fields
            .iter()
            .find(|f| f.name == "description")
            .unwrap()
            .nullable
    );
    // Absent and null at once is reported.
    let lossy: Vec<&str> = t
        .report
        .conversions
        .iter()
        .filter(|c| c.code == "DB-TRF-031")
        .map(|c| c.object.as_str())
        .collect();
    assert_eq!(
        lossy,
        [
            "shop.customers.phone",
            "shop.customers.birthday",
            "shop.orders.coupon"
        ]
    );
}

#[test]
fn object_ids_become_the_chosen_type_everywhere() {
    let p = load(SHOP_MONGODB);
    for (choice, ddl_type) in [
        ("char24", "character(24)"),
        ("text", "text"),
        ("bytea", "bytea"),
    ] {
        let t = run(
            &p,
            Dialect::Postgres,
            &format!("[defaults]\nobject_id = \"{choice}\"\nreference_fk = true\n"),
        );
        let ddl = pg_ddl(&t.project);
        assert!(
            ddl.contains(&format!("\"_id\" {ddl_type} NOT NULL")),
            "{choice}\n{ddl}"
        );
        // The foreign keys have the type of the key they refer to.
        assert!(
            !t.report.conversions.iter().any(|c| c.code == "DB-TRF-020"),
            "{choice}"
        );
    }
    // Different decisions for both ends of a reference are an open decision.
    let t = run(
        &p,
        Dialect::Postgres,
        "[defaults]\nobject_id = \"char24\"\nreference_fk = true\n[columns.\"shop.orders.customer_id\"]\nobject_id = \"text\"\n",
    );
    assert!(
        t.report
            .unresolved()
            .any(|c| c.code == "DB-TRF-020" && c.message.contains("different types"))
    );
}

#[test]
fn a_reference_is_a_foreign_key_only_on_decision() {
    let p = load(SHOP_MONGODB);
    let base = "[defaults]\nobject_id = \"char24\"\n";
    let of = |t: &Transformed| -> Vec<(Class, String)> {
        t.report
            .conversions
            .iter()
            .filter(|c| c.code == "DB-TRF-030" && c.object.starts_with("shop.sessions"))
            .map(|c| (c.class, c.message.clone()))
            .collect()
    };
    let open = run(&p, Dialect::Postgres, base);
    assert_eq!(of(&open)[0].0, Class::Manual);
    assert!(open.report.unresolved().any(|c| {
        c.recommendation
            .as_deref()
            .is_some_and(|r| r.starts_with("true"))
    }));
    let yes = run(
        &p,
        Dialect::Postgres,
        &format!("{base}reference_fk = true\n"),
    );
    assert_eq!(of(&yes)[0].0, Class::Equivalent);
    let sessions = yes
        .project
        .entities
        .iter()
        .find(|e| e.name == "sessions")
        .unwrap();
    assert_eq!(sessions.foreign_keys.len(), 1);
    let no = run(
        &p,
        Dialect::Postgres,
        &format!("{base}reference_fk = false\n"),
    );
    assert!(of(&no)[0].1.contains("stays a plain column"));
    let sessions = no
        .project
        .entities
        .iter()
        .find(|e| e.name == "sessions")
        .unwrap();
    assert!(sessions.foreign_keys.is_empty());
    // A hit ratio below 1 is said to fail the key.
    let mut weak = p.clone();
    for e in &mut weak.entities {
        for k in &mut e.foreign_keys {
            k.meta.confidence = Some(0.85);
        }
    }
    let t = run(
        &weak,
        Dialect::Postgres,
        &format!("{base}reference_fk = true\n"),
    );
    assert!(of(&t)[0].0 == Class::Lossy && of(&t)[0].1.contains("85.0 %"));
}

#[test]
fn unions_and_embedded_objects_are_decisions_with_reasons() {
    let p = load(SHOP_MONGODB);
    let t = run(
        &p,
        Dialect::Postgres,
        "[defaults]\nobject_id = \"char24\"\n",
    );
    let price = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.products.price")
        .unwrap();
    assert_eq!(price.class, Class::Manual);
    assert_eq!(price.options, ["jsonb", "text", "target_type"]);
    assert!(
        price.message.contains("decimal 3, double 1, int 1"),
        "{}",
        price.message
    );
    let attrs = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.products.attrs")
        .unwrap();
    assert!(
        attrs
            .recommendation
            .as_deref()
            .unwrap()
            .starts_with("flatten (")
    );
    let items = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.orders.items")
        .unwrap();
    assert!(
        items
            .recommendation
            .as_deref()
            .unwrap()
            .starts_with("normalize (")
    );
    // `target_type` as the union decision needs the type.
    let t = run(
        &p,
        Dialect::Postgres,
        "[columns.\"shop.products.price\"]\nunion = \"target_type\"\n",
    );
    let c = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.products.price")
        .unwrap();
    assert_eq!(c.class, Class::Manual);
    assert_eq!(c.decision, Some("target_type"));
    // `array` is for arrays of simple values.
    let t = run(
        &p,
        Dialect::Postgres,
        "[columns.\"shop.orders.items\"]\nembedded = \"array\"\n",
    );
    let c = t
        .report
        .conversions
        .iter()
        .find(|c| c.object == "shop.orders.items")
        .unwrap();
    assert_eq!(c.class, Class::Manual);
    assert!(c.message.contains("does not apply"));
}

#[test]
fn documents_are_cut_into_rows_by_the_data_rules() {
    let p = load(SHOP_MONGODB);
    let t = run(&p, Dialect::Postgres, NORMALIZE);
    let order: Value = serde_json::from_str(
        include_str!("../../../tests/fixtures/shop_mongodb/orders.ndjson")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let rows = explode(&order, "shop.orders", &t.data.documents).unwrap();
    assert_eq!(rows["shop.orders"].len(), 1);
    let head = &rows["shop.orders"][0];
    assert_eq!(head["_id"], "d00000000000000000000001");
    assert_eq!(head["customer_id"], "c00000000000000000000001");
    assert_eq!(head["total"], "148.90");
    assert_eq!(head["shipping_method"], "express");
    assert_eq!(head["shipping_address_city"], "London");
    assert_eq!(head["coupon"], Value::Null);
    let items = &rows["shop.orders_items"];
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["orders_id"], "d00000000000000000000001");
    assert_eq!(
        [items[0]["ordinal"].clone(), items[1]["ordinal"].clone()],
        [json!(0), json!(1)]
    );
    assert_eq!(items[1]["product_id"], "e00000000000000000000002");
    assert_eq!(items[1]["unit_price"], json!(9.5));
    // The rows have exactly the columns of the tables.
    for (table, list) in &rows {
        let entity = t
            .project
            .entities
            .iter()
            .find(|e| format!("shop.{}", e.name) == *table)
            .unwrap();
        let columns: std::collections::BTreeSet<_> =
            entity.fields.iter().map(|f| f.name.as_str()).collect();
        for r in list {
            let keys: std::collections::BTreeSet<_> = r.keys().map(String::as_str).collect();
            assert_eq!(keys, columns, "{table}");
        }
    }
    // A customer with a polymorphic zip and an array of addresses.
    let customers: Vec<Value> =
        include_str!("../../../tests/fixtures/shop_mongodb/customers.ndjson")
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    let all: usize = customers
        .iter()
        .map(|c| {
            explode(c, "shop.customers", &t.data.documents)
                .unwrap()
                .get("shop.customers_addresses")
                .map_or(0, Vec::len)
        })
        .sum();
    assert_eq!(
        all,
        customers
            .iter()
            .map(|c| c
                .get("addresses")
                .and_then(Value::as_array)
                .map_or(0, Vec::len))
            .sum::<usize>()
    );
    let alan = explode(&customers[2], "shop.customers", &t.data.documents).unwrap();
    assert_eq!(
        alan["shop.customers"][0]["address_zip"], "12345",
        "a number becomes text"
    );
    assert_eq!(alan["shop.customers"][0]["loyalty_points"], "n/a");
}

// ---------------------------------------------------------------------------------------
// Target fit
// ---------------------------------------------------------------------------------------

#[test]
fn golden_fit_of_the_mongodb_shop() {
    let p = load(SHOP_MONGODB);
    let fit = databee_transform::fit::fit(&p);
    assert_eq!(fit.model_dialect, Dialect::Mongodb);
    let mongo = fit
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Mongodb)
        .unwrap();
    assert!(mongo.conversion.is_none());
    // The only thing a document model loses in MongoDB are the comments of collections.
    let lost: Vec<_> = mongo
        .deductions
        .iter()
        .filter(|d| d.points > 0)
        .map(|d| d.feature.as_str())
        .collect();
    assert_eq!(lost, ["comments"]);
    assert!(mongo.score >= 95);
    for f in [
        "nested fields",
        "union fields",
        "arrays of objects",
        "optional fields",
    ] {
        assert!(fit.features.iter().any(|u| u.feature == f), "{f}");
    }
    // An inferred reference is no foreign key.
    assert!(!fit.features.iter().any(|u| u.feature == "foreign keys"));
    assert_eq!(fit.recommendation, Dialect::Mongodb);
    insta::assert_snapshot!("golden_fit_of_the_mongodb_shop", fit.render_text());
}

#[test]
fn document_access_patterns_move_the_fit() {
    let mut p = load(ORDERS_PG);
    let before = databee_transform::fit::fit(&p);
    for d in &mut p.domains.as_mut().unwrap().domains {
        d.description = Some("Orders.\naccess: document, analytics".into());
    }
    let after = databee_transform::fit::fit(&p);
    let score = |f: &databee_transform::fit::FitReport, d: Dialect| {
        f.targets.iter().find(|t| t.dialect == d).unwrap().score
    };
    assert!(score(&after, Dialect::Mongodb) >= score(&before, Dialect::Mongodb) - 8);
    let analytics = after
        .targets
        .iter()
        .find(|t| t.dialect == Dialect::Mongodb)
        .unwrap()
        .deductions
        .iter()
        .any(|d| d.reason.contains("access pattern") && d.reason.contains("analytics"));
    assert!(analytics);
}
