//! Generated test data (package 13 B): rows made from the model alone load into an empty
//! database made from the project's DDL (foreign keys and checks on), on PostgreSQL,
//! MySQL/MariaDB and SQLite; runs are reproducible; profile errors name file and JSON path.

#[path = "../../../tests/common/mysql.rs"]
mod mysql;
#[path = "../../../tests/common/pg.rs"]
mod pg;
#[path = "../../../tests/common/subset_shop.rs"]
mod shop;
#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;
#[path = "../../../tests/common/export_zoo.rs"]
mod zoo;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use databee_core::{
    ExportReport, ExportRequest, GenerateRequest, PullRequest, export_check, generate_data, init,
    pull, run_export, save_export_profile,
};
use databee_model::DataFormat;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, Row};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");

// ---------------------------------------------------------------------------------------------
// Databases

enum Held {
    Pg(pg::TestDb),
    My(mysql::TestDb, mysql::Server, String),
    Lite(sqlite::TestDb),
}

struct Src {
    held: Held,
    url: String,
    ns: String,
    name: &'static str,
}

impl Src {
    async fn script(&self, sql: &str) {
        match &self.held {
            Held::Pg(d) => d.run_script(sql).await,
            Held::My(d, _, _) => d.run_script(sql).await,
            Held::Lite(d) => d.run_script(sql).await,
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        match &self.held {
            Held::Pg(d) => {
                let mut c = d.connect().await;
                sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
                    .fetch_one(&mut c)
                    .await
                    .unwrap()
            }
            Held::My(d, _, _) => {
                let mut c = d.connect().await;
                let sql = format!("SELECT CAST(({sql}) AS SIGNED)");
                sqlx::query(AssertSqlSafe(sql))
                    .fetch_one(&mut c)
                    .await
                    .unwrap()
                    .get(0)
            }
            Held::Lite(d) => {
                let opts =
                    <sqlx::sqlite::SqliteConnectOptions as std::str::FromStr>::from_str(&d.url)
                        .unwrap();
                let mut c = sqlx::sqlite::SqliteConnection::connect_with(&opts)
                    .await
                    .unwrap();
                sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
                    .fetch_one(&mut c)
                    .await
                    .unwrap()
            }
        }
    }

    /// `SELECT count(*)` of a table (`namespace.table`).
    async fn rows(&self, qualified: &str) -> i64 {
        let (ns, table) = qualified.split_once('.').unwrap();
        let from = match self.name {
            "mysql" => format!("`{table}`"),
            "postgres" => format!("\"{ns}\".\"{table}\""),
            _ => format!("\"{table}\""),
        };
        self.count(&format!("SELECT count(*) FROM {from}")).await
    }

    async fn empty(&self, test: &str) -> Src {
        match &self.held {
            Held::Pg(_) => {
                let d = pg::TestDb::create_at(std::env::var("DATABEE_TEST_PG_URL").unwrap()).await;
                Src {
                    url: d.url.clone(),
                    ns: "public".into(),
                    name: self.name,
                    held: Held::Pg(d),
                }
            }
            Held::My(_, server, server_url) => {
                let d = mysql::TestDb::create(test, *server, server_url).await;
                Src {
                    url: d.url.clone(),
                    ns: d.name.clone(),
                    name: self.name,
                    held: Held::My(d, *server, server_url.clone()),
                }
            }
            Held::Lite(_) => {
                let d = sqlite::TestDb::create(test);
                Src {
                    url: d.url.clone(),
                    ns: "main".into(),
                    name: self.name,
                    held: Held::Lite(d),
                }
            }
        }
    }
}

/// Databases with `ddl` (one script per dialect) and nothing else, for every configured server.
async fn sources(test: &str, pg_ddl: &str, mysql_ddl: &str, sqlite_ddl: &str) -> Vec<Src> {
    let mut out = Vec::new();
    if let Some(d) = pg::TestDb::create(test).await {
        d.run_script(pg_ddl).await;
        out.push(Src {
            url: d.url.clone(),
            ns: "public".into(),
            name: "postgres",
            held: Held::Pg(d),
        });
    }
    for (server, server_url) in mysql::servers() {
        let d = mysql::TestDb::create(test, server, &server_url).await;
        d.run_script(mysql_ddl).await;
        out.push(Src {
            url: d.url.clone(),
            ns: d.name.clone(),
            name: "mysql",
            held: Held::My(d, server, server_url),
        });
    }
    let d = sqlite::TestDb::create(test);
    d.run_script(sqlite_ddl).await;
    out.push(Src {
        url: d.url.clone(),
        ns: "main".into(),
        name: "sqlite",
        held: Held::Lite(d),
    });
    out
}

// ---------------------------------------------------------------------------------------------
// Projects and runs

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
}

impl Env {
    fn profile(&self, name: &str, text: &str) {
        std::fs::create_dir_all(self.dir.join("exports")).unwrap();
        std::fs::write(self.dir.join(format!("exports/{name}.toml")), text).unwrap();
    }

    fn out(&self, name: &str) -> PathBuf {
        self.dir.join("out").join(name)
    }
}

/// A project pulled from a database.
async fn project(src: &Src) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("gen")).unwrap();
    pull(PullRequest {
        project_dir: &dir,
        config_dir: &config,
        connection: None,
        url: Some(&src.url),
        schemas: &[],
    })
    .await
    .unwrap();
    Env {
        _tmp: tmp,
        dir,
        config,
    }
}

/// A project from a model fixture (no database).
fn fixture(name: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    copy_dir(&Path::new(FIXTURES).join(name), &dir);
    Env {
        config: tmp.path().join("config"),
        _tmp: tmp,
        dir,
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn run(env: &Env, profile: &str, output: &Path) -> ExportReport {
    run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile,
        connection: None,
        url: None,
        output: Some(output),
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap()
}

fn errors(report: &ExportReport) -> Vec<String> {
    report
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| format!("{} {}", d.rule_id, d.message))
        .collect()
}

fn ok(report: &ExportReport) {
    assert!(report.written, "{:?}", errors(report));
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn rows(out: &Path, ns: &str, table: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(out.join(format!("data/{ns}.{table}.ndjson"))).unwrap();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn text_of(out: &Path, path: &str) -> String {
    std::fs::read_to_string(out.join(path)).unwrap()
}

// ---------------------------------------------------------------------------------------------
// Loading

/// Loads the DDL of the project and the `sql-insert` files of the run (in load order) into an
/// empty database of the same kind, foreign keys and checks on. Returns the database.
async fn load_inserts(src: &Src, report: &ExportReport, out: &Path, test: &str) -> Src {
    let target = src.empty(test).await;
    if let Held::Pg(db) = &target.held {
        db.run_script("CREATE EXTENSION IF NOT EXISTS citext").await;
    }
    let ns = &src.ns;
    let strip = |sql: String| -> String {
        if src.name == "mysql" {
            sql.replace(&format!("`{ns}`."), "")
        } else {
            sql
        }
    };
    let mut script = String::new();
    if src.name == "mysql" {
        script.push_str(
            "SET SESSION sql_mode = 'NO_ENGINE_SUBSTITUTION'; SET SESSION time_zone = '+00:00';\n",
        );
    }
    script.push_str(&strip(text_of(out, "schema/schema.sql")));
    for entity in &report.load_order {
        let file = report
            .files
            .iter()
            .find(|f| f.entity.as_deref() == Some(entity) && f.path.ends_with("insert.sql"))
            .unwrap_or_else(|| panic!("no insert file for {entity}"));
        script.push_str(&strip(text_of(out, &file.path)));
    }
    target.script(&script).await;
    target
}

/// PostgreSQL only: the DDL, then the `sql-copy` files.
async fn load_copies(src: &Src, report: &ExportReport, out: &Path, test: &str) -> Src {
    let target = src.empty(test).await;
    let Held::Pg(db) = &target.held else {
        panic!("copy is PostgreSQL only")
    };
    db.run_script("CREATE EXTENSION IF NOT EXISTS citext").await;
    db.run_script(&text_of(out, "schema/schema.sql")).await;
    let mut conn = db.connect().await;
    for entity in &report.load_order {
        let path = &report
            .files
            .iter()
            .find(|f| f.entity.as_deref() == Some(entity) && f.path.ends_with("copy.sql"))
            .unwrap()
            .path;
        let text = text_of(out, path);
        let header_end = text.find('\n').unwrap();
        let end = text.find("\n\\.\n").expect("COPY terminator");
        let mut copy = conn
            .copy_in_raw(&text[..header_end])
            .await
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        copy.send(&text.as_bytes()[header_end + 1..end + 1])
            .await
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        copy.finish()
            .await
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        let rest = &text[end + 4..];
        if !rest.is_empty() {
            sqlx::raw_sql(AssertSqlSafe(rest.to_owned()))
                .execute(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("{path}: {e}"));
        }
    }
    drop(conn);
    target
}

/// Row counts of the files equal the rows in the loaded database.
async fn assert_counts(target: &Src, report: &ExportReport) {
    for entity in &report.load_order {
        let made = report
            .files
            .iter()
            .find(|f| f.entity.as_deref() == Some(entity))
            .and_then(|f| f.rows)
            .unwrap();
        assert_eq!(
            target.rows(entity).await,
            made as i64,
            "{}: rows of {entity}",
            target.name
        );
    }
}

fn profile(rows: u64, seed: u64, ns: &str) -> String {
    format!(
        r#"[[data]]
entities = ["{ns}.*"]
format = "sql-insert"
generate = {{ rows = {rows}, seed = {seed} }}
[[data]]
entities = ["{ns}.*"]
format = "ndjson"
generate = {{ rows = {rows}, seed = {seed} }}
[[schema]]
kind = "ddl"
"#
    )
}

// ---------------------------------------------------------------------------------------------
// The shop: customers that refer to customers, orders with items, products

const REFERENCES: [(&str, &str, &str, &str); 4] = [
    ("customers", "referred_by", "customers", "id"),
    ("orders", "customer_id", "customers", "id"),
    ("order_items", "order_id", "orders", "id"),
    ("order_items", "product_id", "products", "id"),
];

fn assert_shop_references(out: &Path, ns: &str) {
    for (child, column, parent, key) in REFERENCES {
        let keys: BTreeSet<i64> = rows(out, ns, parent)
            .iter()
            .map(|r| r[key].as_i64().unwrap())
            .collect();
        for r in rows(out, ns, child) {
            if let Some(v) = r[column].as_i64() {
                assert!(
                    keys.contains(&v),
                    "{child}.{column} = {v} has no parent row"
                );
            } else {
                assert_eq!(column, "referred_by", "{child}.{column} is required");
            }
        }
    }
    // Unique keys hold.
    for (table, columns) in [
        ("customers", vec!["id"]),
        ("customers", vec!["email"]),
        ("products", vec!["sku"]),
        ("order_items", vec!["order_id", "line_no"]),
    ] {
        let rows = rows(out, ns, table);
        let set: BTreeSet<String> = rows
            .iter()
            .map(|r| {
                columns
                    .iter()
                    .map(|c| r[*c].to_string())
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        assert_eq!(set.len(), rows.len(), "{table} {columns:?} is unique");
    }
}

#[tokio::test]
async fn shop_data_loads_into_an_empty_database_with_every_reference() {
    let shop_sources = sources("gen_shop", shop::PG_DDL, shop::MYSQL_DDL, shop::SQLITE_DDL).await;
    for src in shop_sources {
        let env = project(&src).await;
        let ns = src.ns.clone();
        let mut text = profile(25, 7, &ns);
        if src.name == "postgres" {
            text.push_str(&format!(
                "[[data]]\nentities = [\"{ns}.*\"]\nformat = \"sql-copy\"\ngenerate = {{ rows = 25, seed = 7 }}\n"
            ));
        }
        env.profile("gen", &text);
        let out = env.out("gen");
        let report = run(&env, "gen", &out).await;
        ok(&report);
        assert_eq!(report.load_order.len(), 5, "{:?}", report.load_order);
        // Parents come first.
        let at = |t: &str| {
            report
                .load_order
                .iter()
                .position(|e| e.ends_with(t))
                .unwrap()
        };
        assert!(at(".customers") < at(".orders") && at(".orders") < at(".order_items"));
        assert!(at(".products") < at(".order_items"));
        assert_shop_references(&out, &ns);

        let target = load_inserts(&src, &report, &out, "gen_shop_load").await;
        assert_counts(&target, &report).await;
        for q in [
            "SELECT count(*) FROM orders o LEFT JOIN customers c ON c.id = o.customer_id WHERE c.id IS NULL",
            "SELECT count(*) FROM order_items i LEFT JOIN orders o ON o.id = i.order_id WHERE o.id IS NULL",
        ] {
            assert_eq!(target.count(q).await, 0, "{}: {q}", src.name);
        }
        if src.name == "postgres" {
            let copied = load_copies(&src, &report, &out, "gen_shop_copy").await;
            assert_counts(&copied, &report).await;
        }
        // The same model, plan and seed give the same bytes; another seed does not.
        let again = env.out("again");
        ok(&run(&env, "gen", &again).await);
        assert_eq!(tree(&out), tree(&again), "{}: two runs", src.name);
        env.profile("other", &profile(25, 8, &ns));
        let other = env.out("other");
        ok(&run(&env, "other", &other).await);
        assert_ne!(
            text_of(&out, &format!("data/{ns}.customers.ndjson")),
            text_of(&other, &format!("data/{ns}.customers.ndjson"))
        );
    }
}

#[tokio::test]
async fn rows_per_parent_follow_the_parent_and_overrides_apply() {
    for src in sources("gen_pp", shop::PG_DDL, shop::MYSQL_DDL, shop::SQLITE_DDL).await {
        let env = project(&src).await;
        let ns = src.ns.clone();
        env.profile(
            "gen",
            &format!(
                r#"
[[data]]
entities = ["{ns}.customers", "{ns}.products"]
format = "sql-insert"
generate = {{ rows = 8, seed = 3, null_share = 0 }}
[data.columns]
country = {{ values = ["DE", "AT", "CH"] }}
phone = {{ null_share = 100 }}
note = {{ constant = "fixed" }}
[[data]]
entities = ["{ns}.orders"]
format = "sql-insert"
generate = {{ per_parent = "1..3", seed = 3 }}
[data.columns]
total = {{ min = 5, max = 6 }}
[[data]]
entities = ["{ns}.order_items"]
format = "sql-insert"
generate = {{ per_parent = "2", seed = 3 }}
[data.columns]
qty = {{ min = 1, max = 4 }}
[[data]]
entities = ["{ns}.*"]
format = "ndjson"
generate = {{ rows = 8, seed = 3 }}
[[data]]
entities = ["{ns}.country_codes"]
format = "sql-insert"
generate = {{ rows = 3 }}
[[schema]]
kind = "ddl"
"#
            ),
        );
        // The ndjson entry for orders and order_items conflicts with their own plan.
        let check = export_check(&env.dir, "gen").unwrap();
        assert!(
            check.diagnostics.iter().any(|d| d.rule_id == "DB-EXP-013"),
            "{:?}",
            check.diagnostics
        );
        env.profile(
            "gen",
            &format!(
                r#"
[[data]]
entities = ["{ns}.customers", "{ns}.products"]
format = "ndjson"
generate = {{ rows = 8, seed = 3, null_share = 0 }}
[data.columns]
country = {{ values = ["DE", "AT", "CH"] }}
phone = {{ null_share = 100 }}
note = {{ constant = "fixed" }}
[[data]]
entities = ["{ns}.orders"]
format = "ndjson"
generate = {{ per_parent = "1..3", seed = 3 }}
[data.columns]
total = {{ min = 5, max = 6 }}
[[data]]
entities = ["{ns}.order_items"]
format = "ndjson"
generate = {{ per_parent = "2", seed = 3 }}
[data.columns]
qty = {{ min = 1, max = 4 }}
[[data]]
entities = ["{ns}.country_codes"]
format = "ndjson"
generate = {{ rows = 3 }}
"#
            ),
        );
        let out = env.out("gen");
        let report = run(&env, "gen", &out).await;
        ok(&report);
        let customers = rows(&out, &ns, "customers");
        let orders = rows(&out, &ns, "orders");
        let items = rows(&out, &ns, "order_items");
        assert_eq!(customers.len(), 8);
        assert!((8..=24).contains(&orders.len()), "{}", orders.len());
        assert_eq!(items.len(), orders.len() * 2);
        assert!(
            customers
                .iter()
                .all(|c| ["DE", "AT", "CH"].contains(&c["country"].as_str().unwrap()))
        );
        assert!(
            customers
                .iter()
                .all(|c| c["phone"].is_null() && c["note"] == "fixed")
        );
        assert!(orders.iter().all(|o| {
            let t: f64 = o["total"].as_str().unwrap().parse().unwrap();
            (5.0..=6.0).contains(&t)
        }));
        assert!(
            items
                .iter()
                .all(|i| (1..=4).contains(&i["qty"].as_i64().unwrap()))
        );
        // Line numbers count up inside each order.
        let mut by_order: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for i in &items {
            by_order
                .entry(i["order_id"].as_i64().unwrap())
                .or_default()
                .push(i["line_no"].as_i64().unwrap());
        }
        assert!(by_order.values().all(|l| *l == vec![1, 2]), "{by_order:?}");
        // Orders per customer are between 1 and 3.
        let mut per_customer: BTreeMap<i64, usize> = BTreeMap::new();
        for o in &orders {
            *per_customer
                .entry(o["customer_id"].as_i64().unwrap())
                .or_default() += 1;
        }
        assert_eq!(per_customer.len(), 8);
        assert!(per_customer.values().all(|n| (1..=3).contains(n)));
        let m: Value = serde_json::from_str(&text_of(&out, "manifest.json")).unwrap();
        assert_eq!(
            m["generated"]["entities"][format!("{ns}.orders")]["per_parent"],
            "1..3"
        );
        assert_eq!(
            m["generated"]["entities"][format!("{ns}.customers")]["columns"]["phone"],
            "null_share"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Checks, enums, identity columns

const CHECKS_PG: &str = r#"
CREATE TYPE tier AS ENUM ('free', 'pro', 'team');
CREATE TABLE shops (id serial PRIMARY KEY, name varchar(40) NOT NULL UNIQUE, tier tier NOT NULL);
CREATE TABLE items (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  shop_id integer NOT NULL REFERENCES shops (id),
  code varchar(8) NOT NULL UNIQUE,
  qty integer NOT NULL CHECK (qty > 0 AND qty <= 50),
  grade varchar(10) NOT NULL CHECK (grade IN ('a', 'b', 'c')),
  score smallint CHECK (score BETWEEN 10 AND 20),
  price numeric(8,2) NOT NULL CHECK (price >= 1 AND price < 100),
  flag boolean,
  tags text[],
  born date,
  CHECK (qty < 1000 OR grade = 'a')
);
"#;

const CHECKS_MYSQL: &str = r#"
CREATE TABLE shops (id int AUTO_INCREMENT PRIMARY KEY, name varchar(40) NOT NULL UNIQUE, tier enum('free', 'pro', 'team') NOT NULL) ENGINE=InnoDB;
CREATE TABLE items (
  id bigint AUTO_INCREMENT PRIMARY KEY,
  shop_id int NOT NULL,
  code varchar(8) NOT NULL UNIQUE,
  qty int NOT NULL CHECK (qty > 0 AND qty <= 50),
  grade varchar(10) NOT NULL CHECK (grade IN ('a', 'b', 'c')),
  score smallint CHECK (score BETWEEN 10 AND 20),
  price decimal(8,2) NOT NULL CHECK (price >= 1 AND price < 100),
  flag boolean,
  born date,
  amount tinyint unsigned,
  FOREIGN KEY (shop_id) REFERENCES shops (id),
  CHECK (qty < 1000 OR grade = 'a')
) ENGINE=InnoDB;
"#;

const CHECKS_SQLITE: &str = r#"
CREATE TABLE shops (id integer PRIMARY KEY, name varchar(40) NOT NULL UNIQUE, tier varchar(10) NOT NULL CHECK (tier IN ('free', 'pro', 'team')));
CREATE TABLE items (
  id integer PRIMARY KEY,
  shop_id integer NOT NULL REFERENCES shops (id),
  code varchar(8) NOT NULL UNIQUE,
  qty integer NOT NULL CHECK (qty > 0 AND qty <= 50),
  grade varchar(10) NOT NULL CHECK (grade IN ('a', 'b', 'c')),
  score smallint CHECK (score BETWEEN 10 AND 20),
  price numeric(8,2) NOT NULL CHECK (price >= 1 AND price < 100),
  flag boolean,
  born date,
  CHECK (qty < 1000 OR grade = 'a')
);
"#;

#[tokio::test]
async fn checks_enums_and_identity_columns_load_with_the_checks_on() {
    for src in sources("gen_checks", CHECKS_PG, CHECKS_MYSQL, CHECKS_SQLITE).await {
        let env = project(&src).await;
        let ns = src.ns.clone();
        let mut text = profile(40, 1, &ns);
        if src.name == "postgres" {
            text.push_str(&format!(
                "[[data]]\nentities = [\"{ns}.*\"]\nformat = \"sql-copy\"\ngenerate = {{ rows = 40, seed = 1 }}\n"
            ));
        }
        env.profile("gen", &text);
        let out = env.out("gen");
        let report = run(&env, "gen", &out).await;
        ok(&report);
        // The check no range or list can describe is reported at the check; the rest is
        // respected.
        let unsupported: Vec<_> = report
            .diagnostics
            .iter()
            .filter(|d| d.rule_id == "DB-EXP-024")
            .collect();
        assert_eq!(
            unsupported.len(),
            1,
            "{}: {:?}",
            src.name,
            report.diagnostics
        );
        assert!(
            unsupported[0]
                .file
                .as_deref()
                .unwrap()
                .ends_with("items.json")
        );
        assert!(
            unsupported[0]
                .json_path
                .as_deref()
                .unwrap()
                .starts_with("$.checks[")
        );

        let items = rows(&out, &ns, "items");
        assert_eq!(items.len(), 40);
        for r in &items {
            assert!((1..=50).contains(&r["qty"].as_i64().unwrap()), "{r}");
            assert!(
                ["a", "b", "c"].contains(&r["grade"].as_str().unwrap()),
                "{r}"
            );
            if let Some(s) = r["score"].as_i64() {
                assert!((10..=20).contains(&s), "{r}");
            }
            let price: f64 = r["price"].as_str().unwrap().parse().unwrap();
            assert!((1.0..100.0).contains(&price), "{r}");
            assert!(r["code"].as_str().unwrap().len() <= 8);
        }
        let codes: BTreeSet<&str> = items.iter().map(|r| r["code"].as_str().unwrap()).collect();
        assert_eq!(codes.len(), 40);
        let shops = rows(&out, &ns, "shops");
        assert!(
            shops
                .iter()
                .all(|s| ["free", "pro", "team"].contains(&s["tier"].as_str().unwrap()))
        );
        if src.name == "mysql" {
            assert!(items.iter().all(
                |r| r["amount"].is_null() || (0..=255).contains(&r["amount"].as_i64().unwrap())
            ));
        }

        let target = load_inserts(&src, &report, &out, "gen_checks_load").await;
        assert_counts(&target, &report).await;
        if src.name == "postgres" {
            let copied = load_copies(&src, &report, &out, "gen_checks_copy").await;
            assert_counts(&copied, &report).await;
            // The sequences continue after the generated rows.
            let next = copied
                .count("SELECT nextval(pg_get_serial_sequence('items', 'id'))")
                .await;
            assert_eq!(next, 41);
            let next = target
                .count("SELECT nextval(pg_get_serial_sequence('shops', 'id'))")
                .await;
            assert_eq!(next, 41);
            assert!(
                report
                    .sequences
                    .iter()
                    .any(|s| s.table == "public.items" && s.last_value == 40)
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Types

#[tokio::test]
async fn every_postgres_type_the_zoo_has_loads() {
    let Some(db) = pg::TestDb::create("gen_zoo").await else {
        return;
    };
    db.run_script(zoo::ZOO_SQL).await;
    let src = Src {
        url: db.url.clone(),
        ns: "public".into(),
        name: "postgres",
        held: Held::Pg(db),
    };
    let env = project(&src).await;
    // The zoo has a table without a primary key and one with quoted names.
    let text = r#"
[[data]]
entities = ["*"]
format = "sql-insert"
generate = { rows = 30, seed = 5 }
[[data]]
entities = ["*"]
format = "sql-copy"
generate = { rows = 30, seed = 5 }
[[data]]
entities = ["*"]
format = "ndjson"
generate = { rows = 30, seed = 5 }
[[data]]
entities = ["*"]
format = "csv"
generate = { rows = 30, seed = 5 }
[[schema]]
kind = "ddl"
"#;
    env.profile("gen", text);
    let out = env.out("gen");
    let report = run(&env, "gen", &out).await;
    ok(&report);
    // Computed columns are left out of every format.
    let parent = rows(&out, "public", "a_parent");
    assert_eq!(parent.len(), 30);
    assert!(parent[0].get("len").is_none());
    let target = load_inserts(&src, &report, &out, "gen_zoo_insert").await;
    assert_counts(&target, &report).await;
    let copied = load_copies(&src, &report, &out, "gen_zoo_copy").await;
    assert_counts(&copied, &report).await;
    // Native types a generator cannot make are NULL when nullable (info), nothing else.
    assert!(report.diagnostics.iter().all(|d| !d.is_error()));
}

#[tokio::test]
async fn the_order_management_schema_loads_with_its_enum_identity_and_computed_column() {
    let Some(db) = pg::TestDb::create("gen_om").await else {
        return;
    };
    db.run_script(pg::FIXTURE).await;
    let src = Src {
        url: db.url.clone(),
        ns: "public".into(),
        name: "postgres",
        held: Held::Pg(db),
    };
    let env = project(&src).await;
    let mut text = profile(20, 2, "public");
    text.push_str(
        "[[data]]\nentities = [\"public.*\"]\nformat = \"sql-copy\"\ngenerate = { rows = 20, seed = 2 }\n",
    );
    env.profile("gen", &text);
    let out = env.out("gen");
    let report = run(&env, "gen", &out).await;
    ok(&report);
    let orders = rows(&out, "public", "order");
    assert!(orders.iter().all(|o| {
        ["pending", "paid", "shipped", "cancelled"].contains(&o["status"].as_str().unwrap())
            && o["total"].as_str().unwrap().parse::<f64>().unwrap() >= 0.0
            && o.get("total_cents").is_none()
    }));
    // `GENERATED ALWAYS AS IDENTITY` takes the values with OVERRIDING SYSTEM VALUE.
    assert!(text_of(&out, "data/public.customer.insert.sql").contains("OVERRIDING SYSTEM VALUE"));
    let target = load_inserts(&src, &report, &out, "gen_om_insert").await;
    assert_counts(&target, &report).await;
    let copied = load_copies(&src, &report, &out, "gen_om_copy").await;
    assert_counts(&copied, &report).await;
}

#[tokio::test]
async fn mysql_and_sqlite_fixtures_with_many_types_load() {
    // MySQL/MariaDB: the `shop` fixture. `all_types` has bit, year, enum, set and geometry
    // columns (all nullable); `product` has a required `point`, which is refused at the column.
    for (server, server_url) in mysql::servers() {
        let d = mysql::TestDb::create("gen_my_types", server, &server_url).await;
        d.load_fixture().await;
        let src = Src {
            url: d.url.clone(),
            ns: d.name.clone(),
            name: "mysql",
            held: Held::My(d, server, server_url),
        };
        let env = project(&src).await;
        let ns = &src.ns;
        env.profile(
            "all",
            &format!(
                "[[data]]\nentities = [\"{ns}.*\"]\nformat = \"ndjson\"\ngenerate = {{ rows = 5 }}\n"
            ),
        );
        let refused = check_errors_of(&env, "all");
        assert!(
            refused.iter().any(|(r, p, f)| r == "DB-EXP-023"
                && p.starts_with("$.fields[")
                && f.ends_with("product.json")),
            "{refused:?}"
        );
        env.profile(
            "types",
            &format!(
                "[[data]]\nentities = [\"{ns}.all_types\", \"{ns}.legacy_event\"]\nformat = \"sql-insert\"\ngenerate = {{ rows = 15, seed = 4 }}\n[[data]]\nentities = [\"{ns}.all_types\"]\nformat = \"ndjson\"\ngenerate = {{ rows = 15, seed = 4 }}\n[[schema]]\nkind = \"ddl\"\n"
            ),
        );
        let out = env.out("types");
        let report = run(&env, "types", &out).await;
        ok(&report);
        let all_types = rows(&out, ns, "all_types");
        assert!(
            all_types.iter().any(|r| r["c_enum"].is_string()
                && r["c_year"].is_string()
                && r["c_bit"].is_number())
        );
        assert!(all_types.iter().all(|r| r["c_geometry"].is_null()));
        let target = load_inserts(&src, &report, &out, "gen_my_types_load").await;
        assert_counts(&target, &report).await;
    }
    let d = sqlite::TestDb::create("gen_lite_types");
    d.load_fixture().await;
    let src = Src {
        url: d.url.clone(),
        ns: "main".into(),
        name: "sqlite",
        held: Held::Lite(d),
    };
    let env = project(&src).await;
    env.profile("gen", &profile(15, 4, "main"));
    let out = env.out("gen");
    let report = run(&env, "gen", &out).await;
    ok(&report);
    let target = load_inserts(&src, &report, &out, "gen_lite_types_load").await;
    assert_counts(&target, &report).await;
}

fn check_errors_of(env: &Env, name: &str) -> Vec<(String, String, String)> {
    let report = export_check(&env.dir, name).unwrap();
    report
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| {
            (
                d.rule_id.clone(),
                d.json_path.clone().unwrap_or_default(),
                d.file.clone().unwrap_or_default(),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Offline: the model fixture, goldens, errors

#[tokio::test]
async fn the_fixture_model_generates_the_same_bytes_every_time() {
    let env = fixture("orders_pg_model");
    env.profile(
        "gen",
        r#"
[[data]]
entities = ["shop.customers"]
format = "csv"
generate = { rows = 4, seed = 11 }
[data.columns]
name = { fake = "last_name" }
[[data]]
entities = ["shop.orders"]
format = "ndjson"
generate = { per_parent = "1..2", seed = 11 }
[data.columns]
status = { values = ["new", "paid"] }
[[data]]
entities = ["shop.customers"]
format = "sql-insert"
generate = { rows = 4, seed = 11 }
[data.columns]
name = { fake = "last_name" }
[[data]]
entities = ["shop.products", "shop.tags", "shop.order_items", "shop.product_tags", "shop.customer_profiles"]
format = "ndjson"
generate = { rows = 3, seed = 11 }
"#,
    );
    let a = env.out("a");
    let report = run(&env, "gen", &a).await;
    ok(&report);
    let b = env.out("b");
    ok(&run(&env, "gen", &b).await);
    assert_eq!(tree(&a), tree(&b));

    insta::assert_snapshot!(
        "generated_customers_csv",
        text_of(&a, "data/shop.customers.csv")
    );
    insta::assert_snapshot!(
        "generated_orders_ndjson",
        text_of(&a, "data/shop.orders.ndjson")
    );
    let manifest: Value = serde_json::from_str(&text_of(&a, "manifest.json")).unwrap();
    insta::assert_json_snapshot!(
        "generated_manifest_sections",
        serde_json::json!({
            "load_order": manifest["load_order"],
            "sequences": manifest["sequences"],
            "generated": manifest["generated"],
        })
    );
}

fn check_errors(env: &Env, name: &str, text: &str) -> Vec<(String, String, String)> {
    env.profile(name, text);
    let report = export_check(&env.dir, name).unwrap();
    report
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| {
            (
                d.rule_id.clone(),
                d.json_path.clone().unwrap_or_default(),
                d.file.clone().unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn profile_errors_name_file_and_json_path() {
    let env = fixture("orders_pg_model");
    let entry =
        |extra: &str| format!("[[data]]\nentities = [\"shop.*\"]\nformat = \"csv\"\n{extra}\n");
    let case = |extra: &str, rule: &str, path: &str| {
        let found = check_errors(&env, "bad", &entry(extra));
        assert!(
            found
                .iter()
                .any(|(r, p, f)| r == rule && p == path && f == "exports/bad.toml"),
            "{extra}: {found:?}"
        );
    };
    case(
        "generate = { rows = 3, per_parent = \"1\" }",
        "DB-EXP-004",
        "$.data[0].generate",
    );
    case("generate = { }", "DB-EXP-004", "$.data[0].generate");
    case(
        "generate = { per_parent = \"5..1\" }",
        "DB-EXP-004",
        "$.data[0].generate.per_parent",
    );
    case(
        "generate = { per_parent = \"many\" }",
        "DB-EXP-004",
        "$.data[0].generate.per_parent",
    );
    case(
        "generate = { rows = 3, null_share = 150 }",
        "DB-EXP-004",
        "$.data[0].generate.null_share",
    );
    case(
        "generate = { rows = 3 }\nwhere = \"id > 1\"",
        "DB-EXP-004",
        "$.data[0].where",
    );
    case(
        "generate = { rows = 3 }\n[data.mask]\nname = \"hash\"",
        "DB-EXP-004",
        "$.data[0].mask",
    );
    case(
        "[data.columns]\nname = { fake = \"name\" }",
        "DB-EXP-004",
        "$.data[0].columns",
    );
    case(
        "generate = { rows = 3 }\n[data.columns]\nname = { fake = \"name\", constant = \"x\" }",
        "DB-EXP-004",
        "$.data[0].columns.name",
    );
    case(
        "generate = { rows = 3 }\n[data.columns]\nname = {}",
        "DB-EXP-004",
        "$.data[0].columns.name",
    );
    case(
        "generate = { rows = 3 }\n[data.columns]\nnope = { constant = 1 }",
        "DB-EXP-027",
        "$.data[0].columns.nope",
    );
    case(
        "generate = { rows = 3 }\n[data.columns]\nid = { fake = \"email\" }",
        "DB-EXP-027",
        "$.data[0].columns.id",
    );
    case(
        "generate = { rows = 3 }\n[data.columns]\nid = { constant = \"text\" }",
        "DB-EXP-027",
        "$.data[0].columns.id",
    );
    // An unknown key is an error with its path, as everywhere else.
    case(
        "generate = { rows = 3, color = 1 }",
        "DB-EXP-004",
        "$.data[0].generate.color",
    );
    // Read and generated entries do not mix.
    let found = check_errors(
        &env,
        "mixed",
        "[[data]]\nentities = [\"shop.customers\"]\nformat = \"csv\"\ngenerate = { rows = 2 }\n[[data]]\nentities = [\"shop.orders\"]\nformat = \"csv\"\n",
    );
    assert!(
        found
            .iter()
            .any(|(r, p, _)| r == "DB-EXP-004" && p == "$.data[1]"),
        "{found:?}"
    );
    // Conflicting plans for one entity.
    let found = check_errors(
        &env,
        "conflict",
        "[[data]]\nentities = [\"shop.customers\"]\nformat = \"csv\"\ngenerate = { rows = 2 }\n[[data]]\nentities = [\"shop.customers\"]\nformat = \"ndjson\"\ngenerate = { rows = 3 }\n",
    );
    assert!(found.iter().any(|(r, ..)| r == "DB-EXP-013"), "{found:?}");
}

#[tokio::test]
async fn references_to_entities_that_are_not_generated_are_errors() {
    let env = fixture("orders_pg_model");
    let found = check_errors(
        &env,
        "partial",
        "[[data]]\nentities = [\"shop.orders\"]\nformat = \"csv\"\ngenerate = { rows = 3 }\n",
    );
    let found: Vec<_> = found.iter().filter(|(r, ..)| r == "DB-EXP-025").collect();
    assert_eq!(found.len(), 1, "{found:?}");
    // The run writes nothing.
    let out = env.out("partial");
    let report = run(&env, "partial", &out).await;
    assert!(!report.written);
    assert!(!out.exists() || tree(&out).is_empty());
}

#[tokio::test]
async fn a_required_native_column_is_an_error_at_the_column() {
    let env = fixture("orders_pg_model");
    let path = env.dir.join("schema/shop/orders.json");
    let mut model: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let fields = model["fields"].as_array_mut().unwrap();
    let at = fields.iter().position(|f| f["name"] == "status").unwrap();
    fields[at]["type"] = serde_json::json!({ "kind": "native" });
    fields[at]["extensions"] =
        serde_json::json!({ "postgres": { "version": 1, "data": { "type": "tsvector" } } });
    std::fs::write(&path, serde_json::to_string_pretty(&model).unwrap()).unwrap();
    let all = "[[data]]\nentities = [\"*\"]\nformat = \"ndjson\"\ngenerate = { rows = 3 }\n";
    let found = check_errors(&env, "native", all);
    assert!(
        found.iter().any(|(r, p, f)| r == "DB-EXP-023"
            && p == &format!("$.fields[{at}]")
            && f == "schema/shop/orders.json"),
        "{found:?}"
    );
    // With a constant for the column it works.
    let fixed = format!("{all}[data.columns]\nstatus = {{ constant = \"x\" }}\n");
    let found = check_errors(&env, "native2", &fixed);
    assert!(found.is_empty(), "{found:?}");
    // Nullable: NULL in every row, with an info.
    model["fields"][at]["nullable"] = serde_json::json!(true);
    std::fs::write(&path, serde_json::to_string_pretty(&model).unwrap()).unwrap();
    assert!(check_errors(&env, "native3", all).is_empty());
    let out = env.out("native3");
    let report = run(&env, "native3", &out).await;
    ok(&report);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-EXP-023" && !d.is_error())
    );
    assert!(
        rows(&out, "shop", "orders")
            .iter()
            .all(|r| r["status"].is_null())
    );
}

#[tokio::test]
async fn mongodb_collections_are_refused() {
    let env = fixture("shop_mongodb_model");
    let found = check_errors(
        &env,
        "docs",
        "[[data]]\nentities = [\"*\"]\nformat = \"ndjson\"\ngenerate = { rows = 3 }\n",
    );
    assert!(found.iter().any(|(r, ..)| r == "DB-EXP-001"), "{found:?}");
}

#[tokio::test]
async fn saving_a_generating_profile_validates_it_and_needs_no_connection() {
    let env = fixture("orders_pg_model");
    let good = "[[data]]\nentities = [\"shop.*\"]\nformat = \"ndjson\"\ngenerate = { rows = 3 }\n";
    let saved = save_export_profile(&env.dir, "gen", good).unwrap();
    assert!(saved.saved, "{:?}", saved.diagnostics);
    let check = export_check(&env.dir, "gen").unwrap();
    assert!(!check.needs_connection);
    assert_eq!(check.generated.as_ref().unwrap().entities.len(), 7);
    let bad = save_export_profile(
        &env.dir,
        "bad",
        "[[data]]\nentities = [\"shop.*\"]\nformat = \"ndjson\"\ngenerate = { rows = 3, per_parent = \"2\" }\n",
    )
    .unwrap();
    assert!(!bad.saved);
    assert_eq!(
        bad.diagnostics[0].json_path.as_deref(),
        Some("$.data[0].generate")
    );
}

#[tokio::test]
async fn generate_data_without_a_profile_writes_rows_for_every_entity() {
    let env = fixture("orders_pg_model");
    let out = env.out("free");
    let report = generate_data(GenerateRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        rows: 6,
        seed: 9,
        formats: &[DataFormat::Ndjson, DataFormat::SqlInsert],
        output: Some(&out),
        confined: false,
    })
    .await
    .unwrap();
    ok(&report);
    assert_eq!(report.files.iter().filter(|f| f.kind == "data").count(), 14);
    assert!(
        report
            .files
            .iter()
            .filter(|f| f.kind == "data")
            .all(|f| f.rows == Some(6))
    );
    assert_eq!(rows(&out, "shop", "orders").len(), 6);
}
