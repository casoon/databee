//! Subsets, samples and masks of data exports (package 13 A) against PostgreSQL, MySQL/MariaDB,
//! SQL Server and SQLite: every exported reference resolves, masked fields hold none of the original
//! values and keep joining, runs are reproducible.

#[path = "../../../tests/common/mssql.rs"]
mod mssql;
#[path = "../../../tests/common/mysql.rs"]
mod mysql;
#[path = "../../../tests/common/pg.rs"]
mod pg;
#[path = "../../../tests/common/subset_shop.rs"]
mod shop;
#[path = "../../../tests/common/sqlite.rs"]
mod sqlite;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use databee_core::{
    ExportReport, ExportRequest, PullRequest, apply_changeset_system, export_check, init, pull,
    revision, run_export, save_export_profile,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, Row};

const KEY: &str = "a fixed key for the tests";

enum Held {
    Pg(pg::TestDb),
    My(mysql::TestDb, mysql::Server, String),
    Lite(sqlite::TestDb),
    Ms(mssql::TestDb, String),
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
            Held::Ms(d, _) => d.run_script(sql).await,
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
            Held::Ms(d, _) => d.query(sql).await[0].get::<i64, _>(0).unwrap(),
        }
    }

    /// An empty database of the same kind.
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
            Held::Ms(_, server_url) => {
                let d = mssql::TestDb::create(test, server_url).await;
                Src {
                    url: d.url.clone(),
                    ns: "dbo".into(),
                    name: self.name,
                    held: Held::Ms(d, server_url.clone()),
                }
            }
        }
    }
}

/// Every database that is configured, each with the shop loaded.
async fn sources(test: &str) -> Vec<Src> {
    let mut out = Vec::new();
    if let Some(d) = pg::TestDb::create(test).await {
        d.run_script(shop::PG_DDL).await;
        d.run_script(&shop::data_sql()).await;
        out.push(Src {
            url: d.url.clone(),
            ns: "public".into(),
            name: "postgres",
            held: Held::Pg(d),
        });
    }
    for (server, server_url) in mysql::servers() {
        let d = mysql::TestDb::create(test, server, &server_url).await;
        d.run_script(shop::MYSQL_DDL).await;
        d.run_script(&shop::data_sql()).await;
        out.push(Src {
            url: d.url.clone(),
            ns: d.name.clone(),
            name: "mysql",
            held: Held::My(d, server, server_url),
        });
    }
    if let Some(server_url) = mssql::server() {
        let d = mssql::TestDb::create(test, &server_url).await;
        d.run_script(shop::MSSQL_DDL).await;
        d.run_script(&shop::data_sql()).await;
        out.push(Src {
            url: d.url.clone(),
            ns: "dbo".into(),
            name: "mssql",
            held: Held::Ms(d, server_url),
        });
    }
    let d = sqlite::TestDb::create(test);
    d.run_script(shop::SQLITE_DDL).await;
    d.run_script(&shop::data_sql()).await;
    out.push(Src {
        url: d.url.clone(),
        ns: "main".into(),
        name: "sqlite",
        held: Held::Lite(d),
    });
    out
}

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
}

impl Env {
    fn out(&self, name: &str) -> PathBuf {
        self.dir.join("out").join(name)
    }

    fn profile(&self, name: &str, text: &str) {
        std::fs::create_dir_all(self.dir.join("exports")).unwrap();
        std::fs::write(self.dir.join(format!("exports/{name}.toml")), text).unwrap();
    }
}

async fn project(src: &Src) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("shop")).unwrap();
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

async fn run_with(
    env: &Env,
    src: &Src,
    name: &str,
    output: &Path,
    key: Option<&str>,
    strict: bool,
) -> ExportReport {
    run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile: name,
        connection: None,
        url: Some(&src.url),
        output: Some(output),
        confined: false,
        strict,
        mask_key: key,
    })
    .await
    .unwrap()
}

async fn run(env: &Env, src: &Src, name: &str, output: &Path) -> ExportReport {
    run_with(env, src, name, output, Some(KEY), false).await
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

fn ok(report: &ExportReport) {
    assert!(
        report.written,
        "{:?}",
        report
            .diagnostics
            .iter()
            .filter(|d| d.is_error())
            .collect::<Vec<_>>()
    );
}

fn rows(out: &Path, ns: &str, table: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(out.join(format!("data/{ns}.{table}.ndjson"))).unwrap();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn ids(rows: &[Value], column: &str) -> BTreeSet<i64> {
    rows.iter().filter_map(|r| r[column].as_i64()).collect()
}

/// Every foreign key of the shop resolves inside the exported rows.
fn assert_references_resolve(out: &Path, ns: &str) {
    let customers = rows(out, ns, "customers");
    let products = rows(out, ns, "products");
    let orders = rows(out, ns, "orders");
    let items = rows(out, ns, "order_items");
    let (cid, pid, oid) = (
        ids(&customers, "id"),
        ids(&products, "id"),
        ids(&orders, "id"),
    );
    for c in &customers {
        if let Some(r) = c["referred_by"].as_i64() {
            assert!(
                cid.contains(&r),
                "customer {} refers to a missing customer",
                c["id"]
            );
        }
    }
    for o in &orders {
        assert!(
            cid.contains(&o["customer_id"].as_i64().unwrap()),
            "order {}",
            o["id"]
        );
    }
    for i in &items {
        assert!(oid.contains(&i["order_id"].as_i64().unwrap()), "item {i}");
        assert!(pid.contains(&i["product_id"].as_i64().unwrap()), "item {i}");
    }
}

/// Loads the DDL of the project and the SQL files of the export (in load order) into an
/// empty database of the same kind, with the foreign keys on.
async fn reload(src: &Src, report: &ExportReport, out: &Path, test: &str, keys_off: bool) -> Src {
    let target = src.empty(test).await;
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
        if keys_off {
            script.push_str("SET SESSION foreign_key_checks = 0;\n");
        }
    }
    script.push_str(&strip(
        std::fs::read_to_string(out.join("schema/schema.sql")).unwrap(),
    ));
    for entity in &report.load_order {
        let file = report
            .files
            .iter()
            .find(|f| f.entity.as_deref() == Some(entity) && f.path.ends_with("insert.sql"))
            .unwrap_or_else(|| panic!("no insert file for {entity}"));
        script.push_str(&strip(
            std::fs::read_to_string(out.join(&file.path)).unwrap(),
        ));
    }
    target.script(&script).await;
    target
}

const ORPHANS: [&str; 3] = [
    "SELECT count(*) FROM customers c LEFT JOIN customers r ON r.id = c.referred_by WHERE c.referred_by IS NOT NULL AND r.id IS NULL",
    "SELECT count(*) FROM orders o LEFT JOIN customers c ON c.id = o.customer_id WHERE c.id IS NULL",
    "SELECT count(*) FROM order_items i LEFT JOIN orders o ON o.id = i.order_id LEFT JOIN products p ON p.id = i.product_id WHERE o.id IS NULL OR p.id IS NULL",
];

async fn assert_no_orphans(target: &Src) {
    for q in ORPHANS {
        assert_eq!(target.count(q).await, 0, "{}: {q}", target.name);
    }
}

fn subset_profile(ns: &str, root_options: &str, top: &str) -> String {
    format!(
        r#"{top}
[[data]]
entities = ["{ns}.customers"]
format = "ndjson"
{root_options}
[[data]]
entities = ["{ns}.*"]
format = "ndjson"
[[data]]
entities = ["{ns}.*"]
format = "sql-insert"
[[schema]]
kind = "ddl"
"#
    )
}

#[tokio::test]
async fn a_subset_by_where_and_sample_resolves_every_reference() {
    for src in sources("subset_where").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        env.profile(
            "sub",
            &subset_profile(
                &ns,
                "where = \"country = 'DE'\"\nsample = { rows = 5 }\ninclude_children = true",
                "",
            ),
        );
        let out = env.out("a");
        let report = run(&env, &src, "sub", &out).await;
        ok(&report);
        assert_references_resolve(&out, &ns);

        // The five first German customers, and customer 12, who refers to 10.
        let customers = rows(&out, &ns, "customers");
        assert_eq!(
            ids(&customers, "id"),
            BTreeSet::from([2, 4, 6, 8, 10, 12]),
            "{}",
            src.name
        );
        // Their orders and items, the products of the items; the lookup table is whole.
        let orders = rows(&out, &ns, "orders");
        assert_eq!(orders.len(), 18);
        assert!(
            orders
                .iter()
                .all(|o| [2, 4, 6, 8, 10, 12].contains(&o["customer_id"].as_i64().unwrap()))
        );
        let items = rows(&out, &ns, "order_items");
        assert!(!items.is_empty());
        let wanted: BTreeSet<i64> = shop::items()
            .iter()
            .filter(|(o, _, _)| orders.iter().any(|r| r["id"] == *o))
            .map(|(_, _, p)| i64::from(*p))
            .collect();
        assert_eq!(ids(&rows(&out, &ns, "products"), "id"), wanted);
        assert_eq!(rows(&out, &ns, "country_codes").len(), 3);

        // The manifest carries the subset with the hull statistics, and the files their rows.
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
        let subset = &manifest["subset"];
        assert_eq!(subset["mode"], "all");
        assert_eq!(subset["roots"][0]["entity"], format!("{ns}.customers"));
        assert_eq!(subset["roots"][0]["where"], "country = 'DE'");
        assert_eq!(subset["roots"][0]["include_children"], true);
        let hull = &subset["entities"][format!("{ns}.customers")];
        assert_eq!(
            (hull["selected"].as_u64(), hull["pulled"].as_u64()),
            (Some(6), Some(0))
        );
        assert_eq!(
            subset["entities"][format!("{ns}.country_codes")]["constrained"],
            false
        );
        let products = &subset["entities"][format!("{ns}.products")];
        assert_eq!(products["selected"], 0);
        assert!(products["pulled"].as_u64().unwrap() > 0);

        // The SQL files load into an empty database built from the project DDL, with the
        // foreign keys on, and the counts match.
        let target = reload(&src, &report, &out, "subset_where_target", false).await;
        assert_no_orphans(&target).await;
        assert_eq!(target.count("SELECT count(*) FROM customers").await, 6);
        assert_eq!(target.count("SELECT count(*) FROM orders").await, 18);
        assert_eq!(
            target.count("SELECT count(*) FROM order_items").await,
            items.len() as i64
        );
    }
}

#[tokio::test]
async fn a_percent_sample_is_deterministic_and_depends_on_the_seed() {
    for src in sources("subset_percent").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        let profile = |seed: u32| {
            subset_profile(
                &ns,
                &format!("sample = {{ percent = 25, seed = {seed} }}\ninclude_children = true"),
                "",
            )
        };
        env.profile("p1", &profile(1));
        env.profile("p2", &profile(2));
        let (a, b, c) = (env.out("a"), env.out("b"), env.out("c"));
        let first = run(&env, &src, "p1", &a).await;
        ok(&first);
        ok(&run(&env, &src, "p1", &b).await);
        ok(&run(&env, &src, "p2", &c).await);
        assert_eq!(tree(&a), tree(&b), "same data and seed, same bytes");
        assert_references_resolve(&a, &ns);
        assert_references_resolve(&c, &ns);
        let (one, two) = (rows(&a, &ns, "customers"), rows(&c, &ns, "customers"));
        assert_ne!(
            ids(&one, "id"),
            ids(&two, "id"),
            "another seed picks other rows"
        );
        let target = reload(&src, &first, &a, "subset_percent_target", false).await;
        assert_no_orphans(&target).await;
    }
}

#[tokio::test]
async fn dangling_keys_are_followed_or_cut() {
    for src in sources("subset_dangling").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        let root = "where = \"id IN (4, 6, 9)\"";
        env.profile("follow", &subset_profile(&ns, root, ""));
        env.profile("cut", &subset_profile(&ns, root, "dangling = \"null\""));
        let (a, b) = (env.out("a"), env.out("b"));
        let followed = run(&env, &src, "follow", &a).await;
        ok(&followed);
        assert_references_resolve(&a, &ns);
        // 9 refers to 7, which comes along.
        assert_eq!(
            ids(&rows(&a, &ns, "customers"), "id"),
            BTreeSet::from([4, 6, 7, 9]),
            "{}",
            src.name
        );
        // No include_children: nothing selects orders, and the report says so.
        assert!(rows(&a, &ns, "orders").is_empty());
        assert!(
            followed
                .diagnostics
                .iter()
                .any(|d| d.rule_id == "DB-EXP-019")
        );

        let cut = run(&env, &src, "cut", &b).await;
        ok(&cut);
        assert_references_resolve(&b, &ns);
        let customers = rows(&b, &ns, "customers");
        assert_eq!(ids(&customers, "id"), BTreeSet::from([4, 6, 9]));
        let refs: BTreeMap<i64, Option<i64>> = customers
            .iter()
            .map(|c| (c["id"].as_i64().unwrap(), c["referred_by"].as_i64()))
            .collect();
        // 6 keeps its referrer 4, 9 loses 7.
        assert_eq!(refs, BTreeMap::from([(4, None), (6, Some(4)), (9, None)]));
        let target = reload(&src, &cut, &b, "subset_dangling_target", false).await;
        assert_no_orphans(&target).await;
    }
}

#[tokio::test]
async fn related_only_leaves_unrelated_tables_empty() {
    for src in sources("subset_related").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        env.profile(
            "rel",
            &subset_profile(
                &ns,
                "where = \"id = 1\"\ninclude_children = true",
                "subset = \"related-only\"",
            ),
        );
        let out = env.out("a");
        ok(&run(&env, &src, "rel", &out).await);
        assert!(rows(&out, &ns, "country_codes").is_empty());
        assert_eq!(
            ids(&rows(&out, &ns, "customers"), "id"),
            BTreeSet::from([1])
        );
        assert_references_resolve(&out, &ns);
    }
}

fn mask_profile(ns: &str, extra: &str) -> String {
    format!(
        r#"
[[data]]
entities = ["{ns}.*"]
format = "ndjson"
[[data]]
entities = ["{ns}.*"]
format = "csv"
[[data]]
entities = ["{ns}.*"]
format = "sql-insert"
[[data]]
entities = ["{ns}.customers"]
format = "ndjson"
{extra}
[data.mask]
id = "hash"
email = {{ fake = "email" }}
full_name = {{ fake = "name" }}
phone = "keep_format"
birth_date = {{ shift_date = 20 }}
note = "null"
[[data]]
entities = ["{ns}.products"]
format = "ndjson"
[data.mask]
id = "hash"
sku = "hash"
name = {{ fake = "text" }}
price = {{ round = 5 }}
[[schema]]
kind = "ddl"
"#
    )
}

fn all_text(out: &Path, table_part: &str) -> String {
    tree(&out.join("data"))
        .into_iter()
        .filter(|(p, _)| p.contains(table_part))
        .map(|(_, b)| String::from_utf8(b).unwrap())
        .collect()
}

#[tokio::test]
async fn masked_fields_hold_no_original_values_and_keys_still_join() {
    for src in sources("masking").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        env.profile("m", &mask_profile(&ns, ""));
        let out = env.out("a");
        let report = run(&env, &src, "m", &out).await;
        ok(&report);

        // The report names strategies and the columns that follow a masked key; no values.
        let masked = &report.masked;
        let customers = &masked[&format!("{ns}.customers")];
        assert_eq!(customers["id"].strategy, "hash");
        assert_eq!(customers["email"].strategy, "fake:email");
        assert_eq!(customers["phone"].strategy, "keep_format");
        assert_eq!(
            customers["referred_by"].follows.as_deref(),
            Some(&*format!("{ns}.customers.id"))
        );
        let orders = &masked[&format!("{ns}.orders")];
        assert_eq!(orders["customer_id"].strategy, "hash");
        assert_eq!(
            orders["customer_id"].follows.as_deref(),
            Some(&*format!("{ns}.customers.id"))
        );
        assert!(masked[&format!("{ns}.order_items")].contains_key("product_id"));

        // None of the original values is in any file, and the form is kept.
        let text = all_text(&out, "customers");
        for i in 1..=shop::CUSTOMERS {
            for original in [shop::email(i), shop::full_name(i), shop::phone(i)] {
                assert!(
                    !text.contains(&original),
                    "{}: `{original}` was exported",
                    src.name
                );
            }
            if let Some(n) = shop::note(i) {
                assert!(!text.contains(&n));
            }
        }
        let products = all_text(&out, "products");
        for p in 1..=shop::PRODUCTS {
            assert!(!products.contains(&format!("SKU-{p:04}")));
            assert!(!products.contains(&format!("Product {p}")));
        }
        let rows_out = rows(&out, &ns, "customers");
        assert_eq!(rows_out.len(), shop::CUSTOMERS as usize);
        let mut seen_ids = BTreeSet::new();
        let mut seen_emails = BTreeSet::new();
        for (k, r) in rows_out.iter().enumerate() {
            let original = k as u32 + 1;
            let email = r["email"].as_str().unwrap();
            assert!(email.len() <= 254 && email.contains('@'), "{email}");
            assert!(
                seen_emails.insert(email.to_owned()),
                "unique emails stay unique"
            );
            assert!(r["full_name"].as_str().unwrap().len() <= 120);
            let phone = r["phone"].as_str().unwrap();
            assert_eq!(phone.len(), shop::phone(original).len());
            for (a, b) in shop::phone(original).chars().zip(phone.chars()) {
                assert_eq!(a.is_ascii_digit(), b.is_ascii_digit());
                if !a.is_ascii_digit() {
                    assert_eq!(a, b);
                }
            }
            assert!(r["note"].is_null());
            assert_ne!(
                r["birth_date"].as_str().unwrap(),
                shop::birth_date(original)
            );
            assert!(seen_ids.insert(r["id"].as_i64().unwrap()));
            assert!(r["id"].as_i64().unwrap() >= 0);
        }
        assert_ne!(
            seen_ids,
            (1..=i64::from(shop::CUSTOMERS)).collect::<BTreeSet<_>>()
        );
        let masked_ids = ids(&rows_out, "id");
        for r in &rows_out {
            if let Some(x) = r["referred_by"].as_i64() {
                assert!(
                    masked_ids.contains(&x),
                    "a masked referrer is a masked customer"
                );
            }
        }
        let order_rows = rows(&out, &ns, "orders");
        assert!(
            order_rows
                .iter()
                .all(|o| masked_ids.contains(&o["customer_id"].as_i64().unwrap()))
        );

        // The masked files load into an empty database and the keys join.
        let target = reload(&src, &report, &out, "masking_target", true).await;
        assert_no_orphans(&target).await;
        assert_eq!(
            target.count("SELECT count(*) FROM customers").await,
            i64::from(shop::CUSTOMERS)
        );
        assert_eq!(
            target
                .count("SELECT count(*) FROM orders o JOIN customers c ON c.id = o.customer_id")
                .await,
            shop::orders().len() as i64
        );
    }
}

#[tokio::test]
async fn masked_runs_are_reproducible_with_the_same_key() {
    for src in sources("masking_repeat").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        env.profile(
            "m",
            &mask_profile(&ns, "where = \"country = 'DE'\"\ninclude_children = true"),
        );
        let (a, b, c) = (env.out("a"), env.out("b"), env.out("c"));
        ok(&run(&env, &src, "m", &a).await);
        ok(&run(&env, &src, "m", &b).await);
        assert_eq!(
            tree(&a),
            tree(&b),
            "{}: same data, key and seed, same bytes",
            src.name
        );
        let other = run_with(&env, &src, "m", &c, Some("another key"), false).await;
        ok(&other);
        assert_ne!(tree(&a), tree(&c), "another key gives other values");
        assert_ne!(
            std::fs::read(a.join(format!("data/{ns}.customers.csv"))).unwrap(),
            std::fs::read(c.join(format!("data/{ns}.customers.csv"))).unwrap()
        );
        // The key itself is nowhere.
        for (path, bytes) in tree(&a) {
            assert!(!String::from_utf8_lossy(&bytes).contains(KEY), "{path}");
        }
    }
}

#[tokio::test]
async fn a_missing_key_gives_a_random_one_and_an_info() {
    if std::env::var("DATABEE_MASK_KEY").is_ok() {
        return;
    }
    let src = sources("masking_random").await.pop().unwrap();
    let ns = src.ns.clone();
    let env = project(&src).await;
    env.profile("m", &mask_profile(&ns, ""));
    let (a, b) = (env.out("a"), env.out("b"));
    let first = run_with(&env, &src, "m", &a, None, false).await;
    let second = run_with(&env, &src, "m", &b, None, false).await;
    ok(&first);
    let info = first
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "DB-EXP-021")
        .unwrap();
    assert_eq!(info.severity, databee_model::Severity::Info);
    assert_ne!(tree(&a), tree(&b), "a random key is not reproducible");
    // Consistent inside the run: every order still joins to a customer.
    assert_references_resolve(&a, &ns);
    ok(&second);
}

#[tokio::test]
async fn a_failing_where_is_reported_with_file_and_json_path() {
    for src in sources("subset_server_error").await {
        let ns = src.ns.clone();
        let env = project(&src).await;
        env.profile(
            "bad",
            &subset_profile(&ns, "where = \"no_such_column = 1\"", ""),
        );
        let out = env.out("a");
        let report = run(&env, &src, "bad", &out).await;
        assert!(!report.written);
        let d = report
            .diagnostics
            .iter()
            .find(|d| d.rule_id == "DB-EXP-012")
            .unwrap();
        assert_eq!(d.file.as_deref(), Some("exports/bad.toml"));
        assert_eq!(d.json_path.as_deref(), Some("$.data[0].where"));
        assert!(d.message.contains("no_such_column"), "{}", d.message);
        assert!(
            !out.exists() || tree(&out).is_empty(),
            "nothing was written"
        );
    }
}

#[tokio::test]
async fn profile_problems_are_found_before_anything_runs() {
    let src = sources("subset_offline").await.pop().unwrap();
    let ns = src.ns.clone();
    let env = project(&src).await;
    let check = |name: &str, text: String| {
        env.profile(name, &text);
        export_check(&env.dir, name).unwrap().diagnostics
    };
    let found = |d: &[databee_model::Diagnostic]| -> Vec<(String, String)> {
        d.iter()
            .filter(|d| d.severity != databee_model::Severity::Info)
            .map(|d| (d.rule_id.clone(), d.json_path.clone().unwrap_or_default()))
            .collect()
    };

    // Entries that disagree about one entity.
    let d = check(
        "conflict",
        format!(
            "[[data]]\nentities = [\"{ns}.customers\"]\nformat = \"csv\"\nwhere = \"id < 5\"\n[[data]]\nentities = [\"{ns}.*\"]\nformat = \"ndjson\"\nwhere = \"id < 9\"\n"
        ),
    );
    assert!(
        found(&d).contains(&("DB-EXP-013".to_owned(), "$.data[1].where".to_owned())),
        "{d:?}"
    );

    // A foreign key cannot be masked on its own; different rules on joined columns conflict.
    let d = check(
        "fk",
        format!(
            "[[data]]\nentities = [\"{ns}.*\"]\nformat = \"csv\"\n[data.mask]\ncustomer_id = \"hash\"\n"
        ),
    );
    assert!(
        found(&d)
            .iter()
            .any(|(r, p)| r == "DB-EXP-013" && p == "$.data[0].mask.customer_id"),
        "{d:?}"
    );
    let d = check(
        "clash",
        format!(
            "[[data]]\nentities = [\"{ns}.*\"]\nformat = \"csv\"\n[data.mask]\nid = \"hash\"\ncustomer_id = {{ fake = \"name\" }}\n"
        ),
    );
    assert!(found(&d).iter().any(|(r, _)| r == "DB-EXP-013"), "{d:?}");

    // Rules that do not fit: a constant on a key, null on a required column, a date rule on text,
    // an unknown column.
    let d = check(
        "fit",
        format!(
            "[[data]]\nentities = [\"{ns}.customers\"]\nformat = \"csv\"\n[data.mask]\nemail = {{ constant = \"x\" }}\nfull_name = \"null\"\nphone = {{ shift_date = 3 }}\nnope = \"hash\"\n"
        ),
    );
    let f = found(&d);
    for path in ["email", "full_name", "phone", "nope"] {
        assert!(
            f.contains(&("DB-EXP-014".to_owned(), format!("$.data[0].mask.{path}"))),
            "{path}: {d:?}"
        );
    }

    // A valid subset and masks: the check shows roots and masked columns, no values.
    env.profile(
        "good",
        &mask_profile(&ns, "where = \"country = 'DE'\"\ninclude_children = true"),
    );
    let report = export_check(&env.dir, "good").unwrap();
    assert!(
        !report.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        report.diagnostics
    );
    let subset = report.subset.as_ref().unwrap();
    assert_eq!(subset.roots[0].entity, format!("{ns}.customers"));
    assert!(subset.entities[&format!("{ns}.orders")].constrained);
    assert!(!subset.entities[&format!("{ns}.country_codes")].constrained);
    assert!(report.masked[&format!("{ns}.orders")].contains_key("customer_id"));
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-EXP-020"));
    let text = serde_json::to_string(&report).unwrap();
    for i in [1, 17] {
        assert!(!text.contains(&shop::email(i)));
    }
}

#[tokio::test]
async fn sensitive_columns_without_a_mask_warn_and_strict_stops() {
    let src = sources("subset_sensitive").await.pop().unwrap();
    let ns = src.ns.clone();
    let env = project(&src).await;
    let base = revision(&env.dir).unwrap().revision;
    let changes = json!({"base_revision": base, "ops": [
        {"op": "alter_field", "field": format!("{ns}.customers.email"), "sensitive": true},
        {"op": "alter_field", "field": format!("{ns}.customers.note"), "sensitive": true},
    ]});
    let changeset: databee_core::Changeset = serde_json::from_value(changes).unwrap();
    let applied = apply_changeset_system(&env.dir, &changeset).unwrap();
    assert!(applied.applied, "{:?}", applied.diagnostics);

    let profile = |mask: &str| {
        format!("[[data]]\nentities = [\"{ns}.customers\"]\nformat = \"csv\"\n[data.mask]\n{mask}")
    };
    env.profile("open", &profile("full_name = \"hash\"\n"));
    let report = export_check(&env.dir, "open").unwrap();
    let warned: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-EXP-015")
        .map(|d| d.message.clone())
        .collect();
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(warned.iter().any(|m| m.contains("customers.email")));
    // The name of `phone` hints at personal data; nothing is masked on its own.
    let hints: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-EXP-016")
        .collect();
    assert!(hints.iter().any(|d| d.message.contains("customers.phone")));
    assert!(
        hints
            .iter()
            .all(|d| d.severity == databee_model::Severity::Info)
    );

    // A normal run goes on and reports the warnings; `--strict` stops before writing.
    let out = env.out("a");
    let lenient = run(&env, &src, "open", &out).await;
    ok(&lenient);
    assert!(
        lenient
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-EXP-015")
    );
    let strict_out = env.out("b");
    let strict = run_with(&env, &src, "open", &strict_out, Some(KEY), true).await;
    assert!(!strict.written);
    assert!(
        strict
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "DB-EXP-015" && d.is_error())
    );
    assert!(!strict_out.exists());

    // Masking the two columns clears the warning; strict goes through.
    env.profile(
        "closed",
        &profile("email = { fake = \"email\" }\nnote = \"null\"\n"),
    );
    let report = export_check(&env.dir, "closed").unwrap();
    assert!(!report.diagnostics.iter().any(|d| d.rule_id == "DB-EXP-015"));
    let done = run_with(&env, &src, "closed", &env.out("c"), Some(KEY), true).await;
    ok(&done);

    // The mark survives a pull.
    pull(PullRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        connection: None,
        url: Some(&src.url),
        schemas: &[],
    })
    .await
    .unwrap();
    let report = export_check(&env.dir, "open").unwrap();
    assert_eq!(
        report
            .diagnostics
            .iter()
            .filter(|d| d.rule_id == "DB-EXP-015")
            .count(),
        2
    );
}

#[tokio::test]
async fn profiles_with_subsets_and_masks_can_be_saved() {
    let src = sources("subset_save").await.pop().unwrap();
    let ns = src.ns.clone();
    let env = project(&src).await;
    let text = mask_profile(&ns, "where = \"id < 5\"");
    let saved = save_export_profile(&env.dir, "s", &text).unwrap();
    assert!(saved.saved, "{:?}", saved.diagnostics);
    let refused = save_export_profile(
        &env.dir,
        "t",
        &format!("[[data]]\nentities = [\"{ns}.*\"]\nformat = \"csv\"\nwhere = \"id < 5 -- x\"\n"),
    )
    .unwrap();
    assert!(!refused.saved);
    assert_eq!(refused.diagnostics[0].rule_id, "DB-EXP-011");
}

/// Golden files with a fixed key: the subset and masked sections of the manifest, and one
/// masked csv and ndjson file. The database kinds with stable names and text forms.
#[tokio::test]
async fn goldens_of_the_manifest_sections_and_masked_files() {
    for src in sources("subset_golden").await {
        if src.name == "mysql" || src.name == "mssql" {
            continue;
        }
        let ns = src.ns.clone();
        let env = project(&src).await;
        env.profile(
            "g",
            &mask_profile(
                &ns,
                "where = \"country = 'DE'\"\nsample = { rows = 4 }\ninclude_children = true",
            ),
        );
        let out = env.out("a");
        ok(&run(&env, &src, "g", &out).await);
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
        let sections = json!({"subset": manifest["subset"], "masked": manifest["masked"]});
        let name = src.name;
        insta::assert_json_snapshot!(format!("manifest_sections_{name}"), sections);
        insta::assert_snapshot!(
            format!("masked_customers_csv_{name}"),
            std::fs::read_to_string(out.join(format!("data/{ns}.customers.csv"))).unwrap()
        );
        insta::assert_snapshot!(
            format!("masked_customers_ndjson_{name}"),
            std::fs::read_to_string(out.join(format!("data/{ns}.customers.ndjson"))).unwrap()
        );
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

#[test]
fn collections_take_no_subsets_or_masks() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mongodb_model"),
        &dir,
    );
    std::fs::create_dir_all(dir.join("exports")).unwrap();
    std::fs::write(
        dir.join("exports/docs.toml"),
        "[[data]]\nentities = [\"shop.customers\"]\nformat = \"ndjson\"\nwhere = \"x = 1\"\nsample = { rows = 2 }\n[data.mask]\nemail = \"hash\"\n",
    )
    .unwrap();
    let report = export_check(&dir, "docs").unwrap();
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-EXP-001")
        .map(|d| d.json_path.clone().unwrap())
        .collect();
    assert!(
        found.contains(&"$.data[0].where".to_owned()),
        "{:?}",
        report.diagnostics
    );
    assert!(found.contains(&"$.data[0].sample".to_owned()));
    assert!(found.contains(&"$.data[0].mask".to_owned()));
    assert!(report.diagnostics.iter().any(|d| d.is_error()));
}
