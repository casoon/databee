//! Exports against a real PostgreSQL (see `DATABEE_TEST_PG_URL`): formats, determinism,
//! re-import and profile validation.

#[path = "../../../tests/common/pg.rs"]
mod pg;
#[path = "../../../tests/common/export_zoo.rs"]
mod zoo;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_core::{
    ExportReport, ExportRequest, PullRequest, export_check, export_list, init, pull, run_export,
    save_export_profile,
};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, Row};

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
}

impl Env {
    fn out(&self, name: &str) -> PathBuf {
        self.dir.join("out").join(name)
    }
}

/// A project pulled from `db`, with the profile `name` = `profile`.
async fn env(db: &pg::TestDb, name: &str, profile: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("zoo")).unwrap();
    pull(PullRequest {
        project_dir: &dir,
        config_dir: &config,
        connection: None,
        url: Some(&db.url),
        schemas: &[],
    })
    .await
    .unwrap();
    std::fs::create_dir_all(dir.join("exports")).unwrap();
    std::fs::write(dir.join(format!("exports/{name}.toml")), profile).unwrap();
    Env {
        _tmp: tmp,
        dir,
        config,
    }
}

async fn run(env: &Env, db: &pg::TestDb, name: &str, output: Option<&Path>) -> ExportReport {
    run_export(ExportRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        profile: name,
        connection: None,
        url: Some(&db.url),
        output,
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap()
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

const ALL_FORMATS: &str = r#"
[[data]]
entities = ["*"]
format = "csv"
[[data]]
entities = ["*"]
format = "ndjson"
[[data]]
entities = ["*"]
format = "sql-insert"
[[data]]
entities = ["*"]
format = "sql-copy"
[[schema]]
kind = "ddl"
[[schema]]
kind = "dbml"
[[schema]]
kind = "json-schema"
[[schema]]
kind = "dictionary"
findings = true
[[schema]]
kind = "diagram"
view = "overview"
format = "svg"
"#;

fn errors(report: &ExportReport) -> Vec<String> {
    report
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(ToString::to_string)
        .collect()
}

#[tokio::test]
async fn every_value_kind_in_every_format() {
    let Some(db) = pg::TestDb::create("export_value_kinds").await else {
        return;
    };
    db.run_script(zoo::ZOO_SQL).await;
    let env = env(&db, "all", ALL_FORMATS).await;
    let report = run(&env, &db, "all", None).await;
    assert!(report.written, "{:?}", report.diagnostics);
    assert!(errors(&report).is_empty(), "{:?}", errors(&report));

    let out = env.out("exports/all");
    let files = tree(&out);
    // Golden outputs of the table with every type, per format.
    for (path, name) in [
        ("data/public.a_parent.csv", "csv"),
        ("data/public.a_parent.ndjson", "ndjson"),
        ("data/public.a_parent.insert.sql", "sql_insert"),
        ("data/public.a_parent.copy.sql", "sql_copy"),
    ] {
        insta::assert_snapshot!(
            format!("zoo_{name}"),
            String::from_utf8(files[path].clone())
                .unwrap()
                .replace("\r\n", "<CRLF>\n")
        );
    }
    // The rest of the layout: one file per entity and format.
    let data: Vec<_> = files.keys().filter(|k| k.starts_with("data/")).collect();
    assert_eq!(data.len(), 4 * 4);
    assert!(files.contains_key("data/ops.odd_name.ndjson"));
    assert!(files.contains_key("data/public.c_loose.copy.sql"));
    assert!(files.contains_key("manifest.json"));

    // The table without a primary key is flagged and sorted by all columns, as text.
    let no_pk: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-EXP-002")
        .collect();
    assert_eq!(no_pk.len(), 1, "{no_pk:?}");
    assert!(no_pk[0].message.contains("public.c_loose"));
    insta::assert_snapshot!(
        "loose_ndjson",
        String::from_utf8(files["data/public.c_loose.ndjson"].clone()).unwrap()
    );

    // Generated columns appear in csv and ndjson, not in SQL.
    let sql = String::from_utf8(files["data/public.a_parent.insert.sql"].clone()).unwrap();
    assert!(sql.contains("OVERRIDING SYSTEM VALUE"));
    assert!(!sql.contains("\"len\""));
    assert!(String::from_utf8_lossy(&files["data/public.a_parent.csv"]).contains(",len\r\n"));

    // Manifest: hashes and counts agree with the files; no time in it.
    let manifest: serde_json::Value = serde_json::from_slice(&files["manifest.json"]).unwrap();
    assert_eq!(manifest["profile"], "all");
    assert_eq!(manifest["model_revision"], report.revision);
    let listed = manifest["files"].as_array().unwrap();
    assert_eq!(listed.len(), report.files.len());
    for f in listed {
        let path = f["path"].as_str().unwrap();
        let bytes = &files[path];
        assert_eq!(f["sha256"], databee_postgres::sha256_hex(bytes), "{path}");
        assert_eq!(f["bytes"], bytes.len());
    }
    let rows = |path: &str| {
        listed.iter().find(|f| f["path"] == path).unwrap()["rows"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(rows("data/public.a_parent.ndjson"), 3);
    assert_eq!(rows("data/public.b_child.csv"), 1203);
    assert_eq!(rows("data/public.c_loose.insert.sql"), 7);
    let mut keys: Vec<_> = manifest.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "files",
            "format_version",
            "load_order",
            "model_revision",
            "profile",
            "sequences"
        ]
    );
    assert_eq!(
        manifest["load_order"],
        json!([
            "ops.Odd Name",
            "public.a_parent",
            "public.b_child",
            "public.c_loose"
        ])
    );
    assert_eq!(
        manifest["sequences"],
        json!([{"sequence": "public.a_parent_id_seq", "table": "public.a_parent", "last_value": 10, "is_called": true}])
    );
    // The sequence follows the data in both SQL formats.
    for path in [
        "data/public.a_parent.insert.sql",
        "data/public.a_parent.copy.sql",
    ] {
        let text = String::from_utf8_lossy(&files[path]).into_owned();
        assert!(
            text.ends_with(
                "SELECT pg_catalog.setval('\"public\".\"a_parent_id_seq\"', 10, true);\n"
            ),
            "{path}"
        );
    }
    // 1203 rows in 500-row batches: three INSERT statements.
    let child = String::from_utf8(files["data/public.b_child.insert.sql"].clone()).unwrap();
    assert_eq!(child.matches("INSERT INTO").count(), 3);
    assert!(!files["schema/schema.sql"].is_empty());
}

#[tokio::test]
async fn two_runs_write_identical_bytes() {
    let Some(db) = pg::TestDb::create("export_two_runs").await else {
        return;
    };
    db.run_script(zoo::ZOO_SQL).await;
    let env = env(&db, "all", ALL_FORMATS).await;
    let (a, b) = (env.out("run-a"), env.out("run-b"));
    let first = run(&env, &db, "all", Some(&a)).await;
    let second = run(&env, &db, "all", Some(&b)).await;
    assert!(first.written && second.written);
    let (ta, tb) = (tree(&a), tree(&b));
    assert!(ta.len() > 20);
    assert_eq!(ta.keys().collect::<Vec<_>>(), tb.keys().collect::<Vec<_>>());
    for (path, bytes) in &ta {
        assert_eq!(bytes, &tb[path], "{path} differs between runs");
    }
    // The same directory again: still the same bytes, and no temporary files are left.
    let again = run(&env, &db, "all", Some(&a)).await;
    assert!(again.written);
    assert_eq!(tree(&a), ta);
    assert!(ta.keys().all(|k| !k.contains(".tmp")));
}

async fn checksums(url: &str) -> Vec<(String, String, String)> {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    sqlx::query(zoo::CHECKSUM_SQL)
        .fetch_all(&mut conn)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// Loads the data files of `report` (in its `load_order`) into `target`.
async fn import(
    target: &pg::TestDb,
    files: &BTreeMap<String, Vec<u8>>,
    report: &ExportReport,
    extension: &str,
) {
    let mut conn = target.connect().await;
    for entity in &report.load_order {
        let path = &report
            .files
            .iter()
            .find(|f| f.entity.as_deref() == Some(entity) && f.path.ends_with(extension))
            .unwrap_or_else(|| panic!("no {extension} file for {entity}"))
            .path;
        let text = std::str::from_utf8(&files[path]).unwrap();
        if extension == "copy.sql" {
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
        } else if !text.is_empty() {
            sqlx::raw_sql(AssertSqlSafe(text.to_owned()))
                .execute(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("{path}: {e}"));
        }
    }
}

async fn next_id(url: &str, insert: &str) -> i64 {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    sqlx::query_scalar(AssertSqlSafe(insert.to_owned()))
        .fetch_one(&mut conn)
        .await
        .unwrap()
}

async fn reimport(format_ext: &str, test: &str) {
    let Some(source) = pg::TestDb::create(test).await else {
        return;
    };
    source.run_script(zoo::ZOO_SQL).await;
    let env = env(&source, "all", ALL_FORMATS).await;
    let report = run(&env, &source, "all", None).await;
    assert!(report.written, "{:?}", report.diagnostics);
    let files = tree(&env.out("exports/all"));

    // An empty database with the DDL of the project, then the data files.
    let target = pg::TestDb::create(&format!("{test}_target")).await.unwrap();
    let ddl = String::from_utf8(files["schema/schema.sql"].clone()).unwrap();
    target.run_script(&ddl).await;
    import(&target, &files, &report, format_ext).await;

    let (want, got) = (checksums(&source.url).await, checksums(&target.url).await);
    assert_eq!(want.len(), 4);
    assert_eq!(want[2].1, "1203");
    assert_eq!(
        got, want,
        "row counts and checksums after re-import of {format_ext}"
    );
}

#[tokio::test]
async fn reimporting_sql_insert_gives_the_same_rows_and_checksums() {
    reimport("insert.sql", "export_reimport_insert").await;
}

#[tokio::test]
async fn reimporting_sql_copy_gives_the_same_rows_and_checksums() {
    reimport("copy.sql", "export_reimport_copy").await;
}

#[tokio::test]
async fn profile_errors_name_the_file_and_the_json_path() {
    let Some(db) = pg::TestDb::create("export_profile_errors").await else {
        return;
    };
    db.run_script(zoo::ZOO_SQL).await;
    let env = env(&db, "x", "[[schema]]\nkind = \"ddl\"\n").await;
    let write = |name: &str, text: &str| {
        std::fs::write(env.dir.join(format!("exports/{name}.toml")), text).unwrap();
    };
    let diag = |name: &str| {
        let report = export_check(&env.dir, name).unwrap();
        report.diagnostics
    };

    write(
        "bad-format",
        "[[data]]\nentities = [\"*\"]\nformat = \"xml\"\n",
    );
    let d = &diag("bad-format");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        (
            d[0].rule_id.as_str(),
            d[0].file.as_deref(),
            d[0].json_path.as_deref()
        ),
        (
            "DB-EXP-004",
            Some("exports/bad-format.toml"),
            Some("$.data[0].format")
        )
    );
    assert!(d[0].message.contains("xml"));

    write(
        "reserved",
        "[[data]]\nentities = [\"*\"]\nformat = \"csv\"\nwhere = \"id > 1; DROP TABLE t\"\n",
    );
    let d = &diag("reserved");
    let found: Vec<_> = d
        .iter()
        .map(|d| (d.rule_id.as_str(), d.json_path.as_deref().unwrap()))
        .collect();
    assert_eq!(found, [("DB-EXP-011", "$.data[0].where")]);

    write(
        "nomatch",
        "[[data]]\nentities = [\"public.nope\", \"nowhere.*\", \"public.a_parent\"]\nformat = \"csv\"\n",
    );
    let d = &diag("nomatch");
    let found: Vec<_> = d
        .iter()
        .map(|d| (d.rule_id.as_str(), d.json_path.as_deref().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("DB-EXP-005", "$.data[0].entities[0]"),
            ("DB-EXP-005", "$.data[0].entities[1]")
        ]
    );

    write(
        "outside",
        "output = \"../elsewhere\"\n[[schema]]\nkind = \"ddl\"\n",
    );
    assert_eq!(diag("outside")[0].json_path.as_deref(), Some("$.output"));

    write(
        "dupe",
        "[[data]]\nentities = [\"public.c_loose\"]\nformat = \"csv\"\n[[data]]\nentities = [\"public.*\"]\nformat = \"csv\"\n",
    );
    let report = export_check(&env.dir, "dupe").unwrap();
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-EXP-007"));
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-EXP-002"));
    assert_eq!(report.tables.len(), 3);

    // A profile that does not validate is not run: nothing is written.
    let report = run(&env, &db, "reserved", None).await;
    assert!(!report.written && !errors(&report).is_empty());
    assert!(!env.dir.join("out").exists());

    // The good one is valid and offline.
    let ok = export_check(&env.dir, "x").unwrap();
    assert!(ok.diagnostics.is_empty() && !ok.needs_connection);

    // `list` shows the good profiles and reports the broken ones.
    let list = export_list(&env.dir).unwrap();
    let names: Vec<_> = list.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["dupe", "nomatch", "outside", "reserved", "x"]);
    assert_eq!(list.diagnostics.len(), 1);
    assert_eq!(
        list.diagnostics[0].file.as_deref(),
        Some("exports/bad-format.toml")
    );
}

#[tokio::test]
async fn schema_exports_need_no_database() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    init(&dir, Some("offline")).unwrap();
    let (project, _) = {
        #[path = "../../databee-model/tests/common/fixture.rs"]
        mod fixture;
        fixture::project()
    };
    databee_core::project::save(&dir, &project).unwrap();
    let saved = save_export_profile(
        &dir,
        "docs",
        "[[schema]]\nkind = \"dictionary\"\n[[schema]]\nkind = \"json-schema\"\n[[schema]]\nkind = \"dbml\"\n",
    )
    .unwrap();
    assert!(saved.saved, "{:?}", saved.diagnostics);
    let text = std::fs::read_to_string(dir.join("exports/docs.toml")).unwrap();
    assert!(
        text.starts_with(
            "#:schema https://casoon.github.io/databee/schemas/0.1/export.schema.json\n"
        )
    );
    assert!(dir.join(".databee/schemas/export.schema.json").exists());
    let report = run_export(ExportRequest {
        project_dir: &dir,
        config_dir: &tmp.path().join("no-config"),
        profile: "docs",
        connection: None,
        url: None,
        output: None,
        confined: true,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap();
    assert!(report.written, "{:?}", report.diagnostics);
    let paths: Vec<_> = report.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "schema/dictionary.html",
            "schema/dictionary.md",
            "schema/json-schema/public.customer.schema.json",
            "schema/json-schema/public.order.schema.json",
            "schema/schema.dbml",
        ]
    );
    assert!(dir.join("out/exports/docs/manifest.json").exists());
}

const CHILD_FIRST: &str = r#"
CREATE TABLE z_parent (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text);
CREATE TABLE a_child (
    id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    parent_id int NOT NULL REFERENCES z_parent (id),
    note text
);
INSERT INTO z_parent (name) VALUES ('p1'), ('p2'), ('p3');
INSERT INTO a_child (parent_id, note) SELECT 1 + g % 3, 'c' || g FROM generate_series(1, 700) g;
DELETE FROM a_child WHERE id > 650;
"#;

const SQL_PROFILE: &str = r#"
[[data]]
entities = ["*"]
format = "sql-insert"
[[data]]
entities = ["*"]
format = "sql-copy"
[[schema]]
kind = "ddl"
"#;

async fn child_checksums(url: &str) -> Vec<(String, String)> {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    sqlx::query(
        "SELECT count(*)::text, md5(string_agg(t::text, E'\n' ORDER BY t::text)) FROM a_child t \
         UNION ALL SELECT count(*)::text, md5(string_agg(t::text, E'\n' ORDER BY t::text)) FROM z_parent t",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

#[tokio::test]
async fn a_child_that_sorts_first_is_loaded_after_its_parent_and_sequences_continue() {
    let Some(source) = pg::TestDb::create("export_load_order").await else {
        return;
    };
    source.run_script(CHILD_FIRST).await;
    let env = env(&source, "sql", SQL_PROFILE).await;
    let report = run(&env, &source, "sql", None).await;
    assert!(report.written, "{:?}", report.diagnostics);
    assert_eq!(report.load_order, ["public.z_parent", "public.a_child"]);
    let files = tree(&env.out("exports/sql"));
    let manifest: serde_json::Value = serde_json::from_slice(&files["manifest.json"]).unwrap();
    assert_eq!(
        manifest["load_order"],
        json!(["public.z_parent", "public.a_child"])
    );
    let seqs: Vec<_> = manifest["sequences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["sequence"].as_str().unwrap(),
                s["last_value"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seqs,
        [
            ("public.a_child_id_seq", 700),
            ("public.z_parent_id_seq", 3)
        ]
    );

    for (ext, name) in [("insert.sql", "insert"), ("copy.sql", "copy")] {
        // The DDL has the foreign keys before any row is loaded.
        let target = pg::TestDb::create(&format!("export_load_order_{name}"))
            .await
            .unwrap();
        target
            .run_script(std::str::from_utf8(&files["schema/schema.sql"]).unwrap())
            .await;
        import(&target, &files, &report, ext).await;
        assert_eq!(
            child_checksums(&target.url).await,
            child_checksums(&source.url).await,
            "{ext}"
        );
        // The next values are the source's: the sequences were not left at their start.
        let child = "INSERT INTO a_child (parent_id) VALUES (1) RETURNING id::bigint";
        let parent = "INSERT INTO z_parent (name) VALUES ('x') RETURNING id::bigint";
        assert_eq!(next_id(&target.url, child).await, 701, "{ext}");
        assert_eq!(next_id(&target.url, parent).await, 4, "{ext}");
    }
    assert_eq!(
        next_id(
            &source.url,
            "INSERT INTO a_child (parent_id) VALUES (1) RETURNING id::bigint"
        )
        .await,
        701
    );
}

#[tokio::test]
async fn foreign_key_cycles_are_ordered_or_reported() {
    let Some(db) = pg::TestDb::create("export_fk_cycles").await else {
        return;
    };
    db.run_script(
        "CREATE TABLE soft_a (id int PRIMARY KEY, b int);
         CREATE TABLE soft_b (id int PRIMARY KEY, a int NOT NULL REFERENCES soft_a (id));
         ALTER TABLE soft_a ADD FOREIGN KEY (b) REFERENCES soft_b (id);
         CREATE TABLE hard_x (id int PRIMARY KEY, y int NOT NULL);
         CREATE TABLE hard_y (id int PRIMARY KEY, x int NOT NULL);
         ALTER TABLE hard_x ADD FOREIGN KEY (y) REFERENCES hard_y (id);
         ALTER TABLE hard_y ADD FOREIGN KEY (x) REFERENCES hard_x (id);
         CREATE TABLE self_ref (id int PRIMARY KEY, up int REFERENCES self_ref (id));",
    )
    .await;
    let soft = "[[data]]\nentities = [\"public.soft_a\", \"public.soft_b\", \"public.self_ref\"]\nformat = \"csv\"\n";
    let hard = "[[data]]\nentities = [\"public.hard_y\", \"public.hard_x\"]\nformat = \"csv\"\n";
    let env = env(&db, "soft", soft).await;
    std::fs::write(env.dir.join("exports/hard.toml"), hard).unwrap();

    // A cycle broken by a nullable key: the table with the hard key to the other goes last.
    let check = export_check(&env.dir, "soft").unwrap();
    assert!(check.diagnostics.is_empty(), "{:?}", check.diagnostics);
    let order: Vec<_> = check.tables.iter().map(|t| t.entity.as_str()).collect();
    assert_eq!(order, ["public.self_ref", "public.soft_a", "public.soft_b"]);

    // A cycle of hard keys is reported with the tables and a hint; the export still runs.
    let check = export_check(&env.dir, "hard").unwrap();
    let cycle: Vec<_> = check
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-EXP-008")
        .collect();
    assert_eq!(cycle.len(), 1, "{:?}", check.diagnostics);
    assert!(cycle[0].message.contains("public.hard_x, public.hard_y"));
    assert!(cycle[0].message.contains("deferred or disabled"));
    let order: Vec<_> = check.tables.iter().map(|t| t.entity.as_str()).collect();
    assert_eq!(order, ["public.hard_x", "public.hard_y"]);
    let report = run(&env, &db, "hard", None).await;
    assert!(report.written, "{:?}", report.diagnostics);
}

const SERIALS: &str = r#"
CREATE TABLE s_serial (id serial PRIMARY KEY, v text);
CREATE TABLE s_big (id bigserial PRIMARY KEY, v text);
INSERT INTO s_serial (v) SELECT 'a' || g FROM generate_series(1, 40) g;
INSERT INTO s_big (v) SELECT 'b' || g FROM generate_series(1, 25) g;
DELETE FROM s_serial WHERE id > 38;
"#;

async fn serial_checksums(url: &str) -> Vec<(String, String)> {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    sqlx::query(
        "SELECT count(*)::text, md5(string_agg(t::text, E'\n' ORDER BY t::text)) FROM s_serial t \
         UNION ALL SELECT count(*)::text, md5(string_agg(t::text, E'\n' ORDER BY t::text)) FROM s_big t",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

#[tokio::test]
async fn serial_columns_are_recreated_with_their_sequences_and_inserts_continue() {
    let Some(source) = pg::TestDb::create("export_serial").await else {
        return;
    };
    source.run_script(SERIALS).await;
    let env = env(&source, "sql", SQL_PROFILE).await;
    let report = run(&env, &source, "sql", None).await;
    assert!(report.written, "{:?}", report.diagnostics);
    let files = tree(&env.out("exports/sql"));
    let ddl = std::str::from_utf8(&files["schema/schema.sql"]).unwrap();
    assert!(ddl.contains("CREATE SEQUENCE \"public\".\"s_serial_id_seq\" AS integer;"));
    for (ext, name) in [("insert.sql", "insert"), ("copy.sql", "copy")] {
        let target = pg::TestDb::create(&format!("export_serial_{name}"))
            .await
            .unwrap();
        target.run_script(ddl).await;
        import(&target, &files, &report, ext).await;
        assert_eq!(
            serial_checksums(&target.url).await,
            serial_checksums(&source.url).await,
            "{ext}"
        );
        let serial = "INSERT INTO s_serial (v) VALUES ('x') RETURNING id::bigint";
        let big = "INSERT INTO s_big (v) VALUES ('x') RETURNING id::bigint";
        assert_eq!(next_id(&target.url, serial).await, 41, "{ext}");
        assert_eq!(next_id(&target.url, big).await, 26, "{ext}");
    }
}
