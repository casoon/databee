//! SQL Server through the core: pull by URL scheme, the project files, DDL, exports and a
//! reload of the export (needs `DATABEE_TEST_MSSQL_URL`).

#[path = "../../../tests/common/mssql.rs"]
mod mssql;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_adapter::{DataReader, RowOrder, TableRead};
use databee_core::{
    ExportRequest, PullRequest, generate_ddl, generate_ddl_for, init, init_with_dialect, pull,
    run_export, transform_project,
};
use databee_model::Dialect;
use databee_mssql::MssqlDataReader;

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
}

fn env(profile: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("shop")).unwrap();
    std::fs::create_dir_all(dir.join("exports")).unwrap();
    std::fs::write(dir.join("exports/all.toml"), profile).unwrap();
    Env {
        _tmp: tmp,
        dir,
        config,
    }
}

async fn pull_url(env: &Env, url: &str) -> databee_core::PullReport {
    pull(PullRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        connection: None,
        url: Some(url),
        schemas: &[],
    })
    .await
    .unwrap()
}

async fn export(env: &Env, url: &str, output: &Path) -> databee_core::ExportReport {
    run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile: "all",
        connection: None,
        url: Some(url),
        output: Some(output),
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap()
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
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

/// The files of the model with every ID replaced by a number in the order of appearance.
fn golden(dir: &Path) -> String {
    let mut ids: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = String::new();
    for (path, bytes) in snapshot(&dir.join("schema")) {
        let text = String::from_utf8(bytes).unwrap();
        out.push_str(&format!("=== schema/{path}\n"));
        let mut rest = text.as_str();
        while !rest.is_empty() {
            // A ULID is 26 characters of Crockford base32 in quotes.
            let found = rest.char_indices().find(|&(i, c)| {
                c == '"'
                    && rest.get(i + 27..i + 28) == Some("\"")
                    && rest[i + 1..i + 27]
                        .chars()
                        .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
            });
            match found {
                Some((i, _)) => {
                    out.push_str(&rest[..i]);
                    let id = rest[i + 1..i + 27].to_owned();
                    let n = ids.len();
                    let n = *ids.entry(id).or_insert(n + 1);
                    out.push_str(&format!("\"id-{n}\""));
                    rest = &rest[i + 28..];
                }
                None => {
                    out.push_str(rest);
                    break;
                }
            }
        }
    }
    out
}

const PROFILE: &str = r#"
[[data]]
entities = ["*"]
format = "csv"
[[data]]
entities = ["*"]
format = "ndjson"
[[data]]
entities = ["*"]
format = "sql-insert"
[[schema]]
kind = "ddl"
[[schema]]
kind = "json-schema"
[[schema]]
kind = "dictionary"
"#;

#[tokio::test]
async fn mssql_is_pulled_by_scheme_and_a_second_pull_changes_nothing() {
    let Some(server) = mssql::server() else {
        return;
    };
    let db = mssql::TestDb::create("core_pull", &server).await;
    db.load_fixture().await;
    let env = env(PROFILE);
    // The dialect comes from the URL scheme, `sqlserver://` is the same as `mssql://`.
    let url = db.url.replacen("mssql://", "sqlserver://", 1);
    let report = pull_url(&env, &url).await;
    assert_eq!(report.summary.entities, 11);
    let project_toml = std::fs::read_to_string(env.dir.join("project.toml")).unwrap();
    assert!(
        project_toml.contains("dialect = \"mssql\""),
        "{project_toml}"
    );
    // The objects the model does not capture stay in the project for the transformation.
    for gap in [
        "kind = \"procedure\"\nname = \"shop.usp_recent_orders\"",
        "kind = \"trigger\"\nname = \"shop.order.tr_order_touch\"",
        "kind = \"view\"\nname = \"shop.v_open_orders\"",
    ] {
        assert!(project_toml.contains(gap), "{gap} in {project_toml}");
    }
    let before = snapshot(&env.dir);
    let again = pull_url(&env, &db.url).await;
    assert!(again.removed.is_empty(), "{:?}", again.removed);
    assert_eq!(
        snapshot(&env.dir),
        before,
        "a second pull is byte-identical"
    );

    // No connection data in the project files or the report.
    let rendered = serde_json::to_string(&report).unwrap();
    let password = databee_mssql::parse_url(&server, None).unwrap().password;
    for (path, bytes) in &before {
        let text = String::from_utf8_lossy(bytes);
        for needle in [password.as_str(), "127.0.0.1", db.name.as_str()] {
            assert!(!text.contains(needle), "{path} contains {needle}");
        }
    }
    assert!(!rendered.contains(&password));

    insta::assert_snapshot!("shop_mssql_model", golden(&env.dir));
}

#[tokio::test]
async fn init_takes_the_dialect_and_only_postgres_is_a_target_of_the_transformation() {
    let tmp = tempfile::tempdir().unwrap();
    init_with_dialect(&tmp.path().join("m"), Some("m"), Dialect::Mssql).unwrap();
    let text = std::fs::read_to_string(tmp.path().join("m/project.toml")).unwrap();
    assert!(text.contains("dialect = \"mssql\""), "{text}");
    let report = transform_project(
        &tmp.path().join("m"),
        "postgres",
        &tmp.path().join("out"),
        None,
    )
    .unwrap();
    assert_eq!(report.target_dialect, Dialect::Postgres);
    for (to, expect) in [
        ("mssql", "not a target"),
        ("mysql", "into PostgreSQL only"),
        ("sqlite", "into PostgreSQL only"),
        ("mongodb", "into PostgreSQL only"),
    ] {
        let err = transform_project(
            &tmp.path().join("m"),
            to,
            &tmp.path().join(format!("out-{to}")),
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains(expect), "{to}: {err}");
    }
    // A model of another dialect is no source for SQL Server either.
    init(&tmp.path().join("p"), Some("p")).unwrap();
    let err = transform_project(
        &tmp.path().join("p"),
        "mssql",
        &tmp.path().join("out-p"),
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("not a target"), "{err}");
    let fit = databee_core::analyze_fit(&tmp.path().join("m")).unwrap();
    assert!(fit.targets.iter().any(|t| t.dialect == Dialect::Mssql));
}

#[tokio::test]
async fn the_ddl_is_generated_and_a_foreign_target_reports_what_it_cannot_carry() {
    let Some(server) = mssql::server() else {
        return;
    };
    let db = mssql::TestDb::create("core_ddl", &server).await;
    db.load_fixture().await;
    let env = env(PROFILE);
    pull_url(&env, &db.url).await;
    let ddl = generate_ddl(&env.dir).unwrap();
    assert_eq!(ddl.dialect, Dialect::Mssql);
    assert!(
        ddl.sql.contains("CREATE TABLE [shop].[customer]"),
        "{}",
        ddl.sql
    );
    assert!(ddl.diagnostics.is_empty(), "{:?}", ddl.diagnostics);
    let pg = generate_ddl_for(&env.dir, Some(Dialect::Postgres)).unwrap();
    assert!(
        pg.diagnostics.iter().any(|d| d.rule_id == "DB-DDL-006"),
        "{:?}",
        pg.diagnostics
    );
}

async fn rows_of(
    url: &str,
    schema: &str,
    table: &str,
    columns: &[&str],
    key: &str,
) -> Vec<Vec<Option<String>>> {
    let mut reader = MssqlDataReader::connect(url, None).await.unwrap();
    let mut rows = Vec::new();
    reader
        .read_table(
            &TableRead {
                schema: schema.into(),
                table: table.into(),
                columns: columns.iter().map(|c| (*c).to_owned()).collect(),
                order: RowOrder::Columns(vec![key.into()]),
                page: Default::default(),
            },
            &mut |values| {
                rows.push(values.iter().map(|v| v.map(str::to_owned)).collect());
                Ok(())
            },
        )
        .await
        .unwrap();
    reader.finish().await.unwrap();
    rows
}

#[tokio::test]
async fn exports_are_written_for_sql_server_and_reload_into_an_empty_database() {
    let Some(server) = mssql::server() else {
        return;
    };
    let db = mssql::TestDb::create("core_export", &server).await;
    db.load_fixture().await;
    db.load_data().await;
    let env = env(PROFILE);
    pull_url(&env, &db.url).await;
    let out = env.dir.join("out/run");
    let r = export(&env, &db.url, &out).await;
    assert!(r.written, "{:?}", r.diagnostics);
    let again = env.dir.join("out/again");
    assert!(export(&env, &db.url, &again).await.written);
    assert_eq!(snapshot(&out).len(), snapshot(&again).len());
    for (path, bytes) in snapshot(&out) {
        if path != "manifest.json" {
            assert_eq!(bytes, snapshot(&again)[&path], "{path}: two runs are equal");
        }
    }

    // csv, ndjson and sql-insert in the forms of this database.
    let customers = std::fs::read_to_string(out.join("data/shop.customer.ndjson")).unwrap();
    let ann: serde_json::Value = serde_json::from_str(customers.lines().next().unwrap()).unwrap();
    assert_eq!(ann["id"], 1000);
    assert_eq!(ann["is_active"], true);
    assert_eq!(ann["display_name"], "Ann 'Anna' Lee");
    assert_eq!(ann["created_at"], "2024-01-02T03:04:05.123");
    let orders = std::fs::read_to_string(out.join("data/shop.order.ndjson")).unwrap();
    let first: serde_json::Value = serde_json::from_str(orders.lines().next().unwrap()).unwrap();
    assert_eq!(first["placed_at"], "2024-03-10T08:00:00.000+01:00");
    let csv = std::fs::read_to_string(out.join("data/shop.customer.csv")).unwrap();
    assert!(
        csv.starts_with("id,email,display_name,country,is_active,"),
        "{csv}"
    );
    assert!(
        csv.contains("1000,ann@example.com,Ann 'Anna' Lee,DE,true,12.5000,"),
        "{csv}"
    );
    let insert = std::fs::read_to_string(out.join("data/shop.customer.insert.sql")).unwrap();
    assert!(
        insert.starts_with(
            "SET IDENTITY_INSERT [shop].[customer] ON;\nINSERT INTO [shop].[customer] ("
        ),
        "{insert}"
    );
    assert!(insert.contains("N'ann@example.com'"), "{insert}");
    assert!(
        insert
            .trim_end()
            .ends_with("SET IDENTITY_INSERT [shop].[customer] OFF;"),
        "{insert}"
    );
    let types = std::fs::read_to_string(out.join("data/shop.all_types.insert.sql")).unwrap();
    assert!(types.contains("0x00112233"), "{types}");
    assert!(types.contains("N'nvarchar ü'"), "{types}");
    // sql-copy is PostgreSQL only.
    std::fs::write(
        env.dir.join("exports/copy.toml"),
        "[[data]]\nentities = [\"*\"]\nformat = \"sql-copy\"\n",
    )
    .unwrap();
    let refused = run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile: "copy",
        connection: None,
        url: Some(&db.url),
        output: Some(&env.dir.join("out/copy")),
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap();
    assert!(!refused.written);
    assert!(
        refused
            .diagnostics
            .iter()
            .any(|d| d.message.contains("PostgreSQL only"))
    );

    // Re-import: the DDL of the project, then the SQL files in load order.
    let target = mssql::TestDb::create("core_export_copy", &server).await;
    let mut script = generate_ddl(&env.dir).unwrap().sql;
    for entity in &r.load_order {
        let file = format!("data/{}.insert.sql", entity.to_lowercase());
        script.push_str(&std::fs::read_to_string(out.join(&file)).unwrap());
    }
    target.run_script(&script).await;
    let tables: [(&str, &str, &[&str], &str); 6] = [
        ("ref", "country", &["code", "name"], "code"),
        (
            "shop",
            "customer",
            &[
                "id",
                "email",
                "display_name",
                "country",
                "is_active",
                "balance",
                "rating",
                "ratio",
                "bio",
                "birthday",
                "created_at",
            ],
            "id",
        ),
        (
            "shop",
            "order",
            &[
                "id",
                "customer_id",
                "placed_at",
                "shipped_on",
                "status",
                "note",
            ],
            "id",
        ),
        (
            "shop",
            "product",
            &[
                "id",
                "sku",
                "title",
                "price",
                "gross",
                "price_cents",
                "stock",
                "rank_no",
                "attrs",
            ],
            "id",
        ),
        ("shop", "setting", &["name", "value", "contact"], "name"),
        (
            "shop",
            "all_types",
            &[
                "id",
                "c_bit",
                "c_tinyint",
                "c_smallint",
                "c_int",
                "c_bigint",
                "c_decimal",
                "c_numeric",
                "c_money",
                "c_smallmoney",
                "c_real",
                "c_float",
                "c_char",
                "c_varchar",
                "c_nchar",
                "c_nvarchar",
                "c_nvarchar_max",
                "c_varchar_max",
                "c_text",
                "c_ntext",
                "c_binary",
                "c_varbinary",
                "c_varbinary_max",
                "c_image",
                "c_date",
                "c_time",
                "c_datetime",
                "c_datetime2",
                "c_smalldatetime",
                "c_datetimeoffset",
                "c_uniqueidentifier",
                "c_xml",
                "c_variant",
                "c_hierarchyid",
            ],
            "id",
        ),
    ];
    for (schema, table, columns, key) in tables {
        let a = rows_of(&db.url, schema, table, columns, key).await;
        let b = rows_of(&target.url, schema, table, columns, key).await;
        assert!(!a.is_empty(), "{schema}.{table}");
        assert_eq!(a, b, "{schema}.{table} after the reload");
    }
    // The identity counter continues after the imported maximum.
    let next = target
        .query("SELECT CAST(IDENT_CURRENT('shop.customer') AS bigint)")
        .await[0]
        .get::<i64, _>(0)
        .unwrap();
    assert_eq!(next, 1010);
}
