//! Fixture -> pull -> DDL -> empty database -> pull -> semantically equal
//! (needs `DATABEE_TEST_MYSQL_URL` or `DATABEE_TEST_MARIADB_URL`).

#[path = "../../../tests/common/mysql.rs"]
mod mysql;

use databee_adapter::{IntrospectOptions, SchemaIntrospector};
use databee_diff::compare;
use databee_model::Project;
use databee_mysql::{MysqlIntrospector, ZERO_DATE_RULE, emit_ddl};

async fn pull(db: &mysql::TestDb) -> Project {
    MysqlIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
        .project
}

/// Database A holds the fixture; B is empty and gets the generated DDL. The zero-date
/// default needs a relaxed `sql_mode`, as the warning says.
async fn roundtrip(
    test: &str,
    server: mysql::Server,
    url: &str,
) -> (mysql::TestDb, mysql::TestDb, Project, Project) {
    let a = mysql::TestDb::create(test, server, url).await;
    a.load_fixture().await;
    let model_a = pull(&a).await;

    let artifact = emit_ddl(&model_a).unwrap();
    assert!(
        artifact
            .diagnostics
            .iter()
            .all(|d| d.rule_id == ZERO_DATE_RULE),
        "{:?}",
        artifact.diagnostics
    );
    assert_eq!(artifact.diagnostics.len(), 1);

    let b = mysql::TestDb::create(test, server, url).await;
    b.run_script(&format!(
        "SET SESSION sql_mode = 'NO_ENGINE_SUBSTITUTION';\n{}",
        artifact.to_sql()
    ))
    .await;
    let mut model_b = pull(&b).await;
    // The databases are called differently; the model is the same.
    model_b.namespaces[0].name = model_a.namespaces[0].name.clone();
    (a, b, model_a, model_b)
}

#[tokio::test]
async fn the_shop_fixture_roundtrips_without_differences() {
    for (server, url) in mysql::servers() {
        let (_a, _b, a, b) = roundtrip("mysql_roundtrip", server, &url).await;
        let differences = compare(&a, &b);
        assert!(differences.is_empty(), "{server:?}: {differences:#?}");
    }
}

#[tokio::test]
async fn dropping_an_index_in_the_target_is_the_only_difference() {
    for (server, url) in mysql::servers() {
        let (_a, b_db, a, _) = roundtrip("mysql_roundtrip_drop", server, &url).await;
        b_db.run_script("ALTER TABLE customer DROP INDEX idx_customer_name;")
            .await;
        let mut b = pull(&b_db).await;
        b.namespaces[0].name = a.namespaces[0].name.clone();
        let differences = compare(&a, &b);
        assert_eq!(differences.len(), 1, "{differences:#?}");
        assert!(
            differences[0].path.ends_with("idx_customer_name"),
            "{:?}",
            differences[0]
        );
    }
}

#[tokio::test]
async fn two_databases_roundtrip_with_qualified_names() {
    for (server, url) in mysql::servers() {
        let a = mysql::TestDb::create("mysql_two_a", server, &url).await;
        let b = mysql::TestDb::create("mysql_two_b", server, &url).await;
        a.run_script("CREATE TABLE parent (id INT NOT NULL PRIMARY KEY) ENGINE=InnoDB;")
            .await;
        b.run_script(&format!(
            "CREATE TABLE child (id INT NOT NULL PRIMARY KEY, p INT NOT NULL,
               CONSTRAINT fk_child_parent FOREIGN KEY (p) REFERENCES `{}`.parent (id)) ENGINE=InnoDB;",
            a.name
        ))
        .await;
        let model = MysqlIntrospector::connect(&b.url, None)
            .await
            .unwrap()
            .introspect(&IntrospectOptions {
                namespaces: Some(vec![a.name.clone(), b.name.clone()]),
            })
            .await
            .unwrap()
            .project;
        let sql = emit_ddl(&model).unwrap().to_sql();
        assert!(sql.starts_with("CREATE DATABASE IF NOT EXISTS"), "{sql}");
        // Recreate both databases from the script.
        a.run_server_script(&format!(
            "DROP DATABASE `{}`; DROP DATABASE `{}`;",
            b.name, a.name
        ))
        .await;
        a.run_server_script(&sql).await;
        let again = MysqlIntrospector::connect(&b.url, None)
            .await
            .unwrap()
            .introspect(&IntrospectOptions {
                namespaces: Some(vec![a.name.clone(), b.name.clone()]),
            })
            .await
            .unwrap()
            .project;
        let differences = compare(&model, &again);
        assert!(differences.is_empty(), "{differences:#?}");
    }
}

/// MySQL 8 reports string literals in checks, generation expressions and expression defaults
/// with one more layer of escapes than its DDL takes; the pulled model must reload.
#[tokio::test]
async fn string_literals_in_expressions_roundtrip() {
    const TABLE: &str = r"CREATE TABLE note (
  id INT NOT NULL PRIMARY KEY,
  status VARCHAR(10) NOT NULL,
  body VARCHAR(40) NOT NULL DEFAULT 'it''s',
  label VARCHAR(60) NOT NULL DEFAULT (concat('it''s', '-', 'x')),
  tagged VARCHAR(80) AS (concat(status, ':', 'back\\slash')) STORED,
  CONSTRAINT chk_note_status CHECK (status IN ('new', 'it''s')),
  CONSTRAINT chk_note_body CHECK (body <> 'back\\slash')
)";
    for (server, url) in mysql::servers() {
        let a = mysql::TestDb::create("mysql_literals", server, &url).await;
        a.run_script(TABLE).await;
        let model_a = pull(&a).await;
        let sql = emit_ddl(&model_a).unwrap().to_sql();
        let b = mysql::TestDb::create("mysql_literals", server, &url).await;
        b.run_script(&sql).await;
        b.run_script("INSERT INTO note (id, status) VALUES (1, 'it''s')")
            .await;
        let mut model_b = pull(&b).await;
        model_b.namespaces[0].name = model_a.namespaces[0].name.clone();
        let differences = compare(&model_a, &model_b);
        assert!(differences.is_empty(), "{server:?}: {differences:#?}");
    }
}
