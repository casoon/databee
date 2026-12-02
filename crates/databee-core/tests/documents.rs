//! Documents and rows: a pulled MongoDB `shop` transformed to PostgreSQL and loaded through the
//! data rules, and a PostgreSQL design transformed to MongoDB, created from the generated
//! script and filled with assembled documents (needs `DATABEE_TEST_MONGODB_URL`; the first test
//! also a PostgreSQL server, `DATABEE_TEST_CROSS_PG_URL` or `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/mongo.rs"]
mod mongo;
#[path = "../../../tests/common/mongo_apply.rs"]
mod mongo_apply;
#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_core::{
    PullRequest, SampleMode, Sampling, analyze_fit, emit_ddl, generate_ddl, generate_ddl_for, init,
    pull_sampled, transform_project,
};
use databee_model::{Dialect, Files, Project, RelativePath, from_files};
use databee_transform::docdata::{Row, Rows, assemble, explode};
use databee_transform::{Status, transform};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, Executor};

const NORMALIZE: &str =
    include_str!("../../../tests/fixtures/mappings/shop_mongodb_to_postgres_normalize.toml");
const EMBED: &str =
    include_str!("../../../tests/fixtures/mappings/orders_pg_to_mongodb_embed.toml");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn load(name: &str) -> Project {
    fn read(root: &Path, dir: &Path, files: &mut Files) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                read(root, &path, files);
            } else if path.extension().is_some_and(|e| e == "json") {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(
                    RelativePath::new(rel),
                    std::fs::read_to_string(&path).unwrap(),
                );
            }
        }
    }
    let root = fixture(name);
    let mut files = Files::new();
    files.insert(
        RelativePath::new("project.toml"),
        std::fs::read_to_string(root.join("project.toml")).unwrap(),
    );
    read(&root, &root.join("schema"), &mut files);
    from_files(&files).unwrap().project
}

/// The script as text with the database name replaced.
fn script_text(p: &Project, database: &str) -> String {
    emit_ddl(p, None)
        .unwrap()
        .to_sql()
        .replace(&format!("\"{database}\""), "\"db\"")
}

/// Pulls the shop into a project in `dir`.
async fn pull_shop(db: &mongo::TestDb, dir: &Path, config: &Path) {
    init(dir, Some("shop")).unwrap();
    pull_sampled(
        PullRequest {
            project_dir: dir,
            config_dir: config,
            connection: None,
            url: Some(&db.url),
            schemas: &[],
        },
        Some(Sampling {
            size: 1000,
            mode: SampleMode::First,
        }),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_collection_has_a_script_and_transforms_to_postgres() {
    let Some(server) = mongo::server() else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    pull_shop(&db, &dir, &tmp.path().join("config")).await;

    let own = generate_ddl(&dir).unwrap();
    assert!(
        !own.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        own.diagnostics
    );
    assert!(own.sql.contains("db.createCollection(\"customers\""));
    assert!(own.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-014"));
    // Relational DDL of a collection and a script of a relational model are refused.
    let pg = generate_ddl_for(&dir, Some(Dialect::Postgres)).unwrap();
    assert!(pg.sql.is_empty() && pg.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-010"));

    let into = tmp.path().join("pg");
    let report = transform_project(&dir, "postgres", &into, None).unwrap();
    assert_eq!(report.status, Status::Incomplete);
    assert!(report.unresolved().count() > 10);
    let rules: Value = serde_json::from_str(
        &std::fs::read_to_string(into.join("transform/data-rules.json")).unwrap(),
    )
    .unwrap();
    assert!(rules["documents"]["to_rows"].as_array().unwrap().len() >= 5);
    let err = transform_project(&dir, "mysql", &tmp.path().join("my"), None).unwrap_err();
    assert!(err.to_string().contains("PostgreSQL only"), "{err}");

    // The fit scores the collections for all four databases.
    let fit = analyze_fit(&dir).unwrap();
    assert_eq!(fit.model_dialect, Dialect::Mongodb);
    assert_eq!(fit.targets.len(), 5);
    assert_eq!(fit.recommendation, Dialect::Mongodb);
}

/// Rows in the order the foreign keys need.
fn load_order(p: &Project) -> Vec<String> {
    let mut left: Vec<&databee_model::Entity> = p.entities.iter().collect();
    let mut done: Vec<databee_model::Id> = Vec::new();
    let mut out = Vec::new();
    while !left.is_empty() {
        let (ready, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|e| {
            e.foreign_keys
                .iter()
                .all(|k| k.target_entity == e.id || done.contains(&k.target_entity))
        });
        assert!(!ready.is_empty(), "a cycle of foreign keys");
        for e in ready {
            done.push(e.id);
            out.push(e.name.clone());
        }
        left = rest;
    }
    out
}

#[tokio::test]
async fn the_documents_of_the_shop_load_into_the_normalized_tables() {
    let Some(server) = mongo::server() else {
        return;
    };
    let Some(pg_db) = pg::TestDb::create_for_cross("the_documents_of_the_shop_load").await else {
        return;
    };
    let db = mongo::TestDb::create(&server).await;
    db.load_shop().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    pull_shop(&db, &dir, &tmp.path().join("config")).await;

    // The decisions of the fixture mapping, for the database of this test; a customer refers
    // to another customer, which a load in document order could break.
    let mapping = format!(
        "{}\n[columns.\"shop.customers.referred_by\"]\nreference_fk = false\n",
        NORMALIZE
    )
    .replace("shop.", &format!("{}.", db.name));
    let file = tmp.path().join("mapping.toml");
    std::fs::write(&file, mapping).unwrap();
    let into = tmp.path().join("pg");
    let report = transform_project(&dir, "postgres", &into, Some(&file)).unwrap();
    assert_eq!(report.status, Status::Complete, "{:?}", report.diagnostics);

    let ddl = generate_ddl(&into).unwrap();
    assert!(
        !ddl.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        ddl.diagnostics
    );
    let mut conn = sqlx::PgConnection::connect(&pg_db.url).await.unwrap();
    for statement in ddl
        .sql
        .split(";\n\n")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conn.execute(AssertSqlSafe(statement.to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{e}\n{statement}"));
    }

    // Cut every document into rows by the data rules and load them.
    let target = load_target(&into);
    let plan: databee_transform::docdata::DocumentPlan =
        serde_json::from_value(rules_of(&into)["documents"].clone()).unwrap();
    let mut all: Rows = BTreeMap::new();
    for (collection, ndjson) in [
        ("customers", mongo::CUSTOMERS),
        ("orders", mongo::ORDERS),
        ("products", mongo::PRODUCTS),
        ("sessions", mongo::SESSIONS),
    ] {
        for line in ndjson.lines().filter(|l| !l.is_empty()) {
            let doc: Value = serde_json::from_str(line).unwrap();
            let rows = explode(&doc, &format!("{}.{collection}", db.name), &plan).unwrap();
            for (table, mut list) in rows {
                all.entry(table).or_default().append(&mut list);
            }
        }
    }
    for name in load_order(&target) {
        let table = format!("{}.{name}", db.name);
        for row in all.get(&table).into_iter().flatten() {
            let text = serde_json::to_string(row).unwrap();
            let sql = format!(
                "INSERT INTO \"{}\".\"{name}\" SELECT * FROM jsonb_populate_record(NULL::\"{}\".\"{name}\", $1::jsonb)",
                db.name, db.name
            );
            sqlx::query(AssertSqlSafe(sql.clone()))
                .bind(text.clone())
                .execute(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("{e}\n{text}"));
        }
    }
    let count = |t: &str| {
        let table = format!("{}.{t}", db.name);
        all.get(&table).map_or(0, Vec::len)
    };
    for name in [
        "customers",
        "orders",
        "orders_items",
        "customers_addresses",
        "products",
        "sessions",
    ] {
        let sql = format!("SELECT count(*) FROM \"{}\".\"{name}\"", db.name);
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(n as usize, count(name), "{name}");
    }
    assert_eq!(count("customers"), 12);
    assert_eq!(count("orders"), 6);
    // A polymorphic value kept as text, a decimal as numeric, a nested object as columns.
    let zip: String = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT address_zip FROM \"{}\".\"customers\" WHERE name = 'Alan Turing'",
        db.name
    )))
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(zip, "12345");
    let total: String = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT total::text FROM \"{}\".\"orders\" ORDER BY _id LIMIT 1",
        db.name
    )))
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(total, "148.90");
}

fn rules_of(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("transform/data-rules.json")).unwrap())
        .unwrap()
}

fn load_target(dir: &Path) -> Project {
    fn read(root: &Path, dir: &Path, files: &mut Files) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                read(root, &path, files);
            } else if path.extension().is_some_and(|e| e == "json") {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(
                    RelativePath::new(rel),
                    std::fs::read_to_string(&path).unwrap(),
                );
            }
        }
    }
    let mut files = Files::new();
    files.insert(
        RelativePath::new("project.toml"),
        std::fs::read_to_string(dir.join("project.toml")).unwrap(),
    );
    read(dir, &dir.join("schema"), &mut files);
    from_files(&files).unwrap().project
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

#[tokio::test]
async fn the_embedded_design_runs_on_mongodb_and_takes_the_assembled_documents() {
    let Some(server) = mongo::server() else {
        return;
    };
    let source = load("orders_pg_model");
    let mapping = databee_model::Mapping::from_toml(EMBED).unwrap();
    let t = transform(&source, Dialect::Mongodb, &mapping);
    assert_eq!(t.report.counts.manual, 0);

    // Create the collections from the script, in a database of the test.
    let db = mongo::TestDb::create(&server).await;
    let (spaces, _) = databee_mongodb::script_plan(&t.project).unwrap();
    mongo_apply::apply(&db, &databee_mongodb::script_commands(&spaces)).await;

    // Pulling the new database back gives the same script.
    let back = {
        use databee_adapter::{IntrospectOptions, SchemaIntrospector};
        databee_mongodb::MongodbIntrospector::connect(&db.url, None)
            .await
            .unwrap()
            .introspect(&IntrospectOptions::default())
            .await
            .unwrap()
            .project
    };
    assert_eq!(
        script_text(&back, &db.name),
        script_text(&t.project, "shop")
    );

    // Documents put together from rows are accepted by the validators.
    let mut rows: Rows = BTreeMap::new();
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
        vec![row(&[
            ("id", json!(10)),
            ("customer_id", json!(1)),
            ("placed_at", json!("2024-03-01T12:00:00Z")),
            ("status", json!("paid")),
            ("total", json!("5.50")),
        ])],
    );
    rows.insert(
        "shop.order_items".into(),
        vec![row(&[
            ("order_id", json!(10)),
            ("line_no", json!(1)),
            ("product_id", json!(7)),
            ("qty", json!(3)),
            ("unit_price", json!("1.17")),
        ])],
    );
    rows.insert(
        "shop.products".into(),
        vec![row(&[
            ("id", json!(7)),
            ("sku", json!("K-1")),
            ("name", json!("Keyboard")),
            ("price", json!("1.17")),
        ])],
    );
    rows.insert(
        "shop.product_tags".into(),
        vec![row(&[("product_id", json!(7)), ("tag_id", json!(2))])],
    );
    for plan in &t.data.documents.to_documents {
        let collection = plan.collection.rsplit('.').next().unwrap().to_owned();
        for doc in assemble(&rows, plan).unwrap() {
            let document: mongodb::bson::Document =
                serde_json::from_value(doc.clone()).unwrap_or_else(|e| panic!("{e}: {doc}"));
            db.db()
                .collection::<mongodb::bson::Document>(&collection)
                .insert_one(document)
                .await
                .unwrap_or_else(|e| panic!("{collection}: {e}\n{doc}"));
        }
    }
    // A document that breaks the validator is refused (the order needs its items array).
    let bad = mongodb::bson::doc! {"_id": 2_i64, "name": "Bob", "email": "bob@example.com"};
    assert!(
        db.db()
            .collection::<mongodb::bson::Document>("customers")
            .insert_one(bad)
            .await
            .is_err()
    );
}
