//! Names PostgreSQL gives to unnamed keys of long tables and columns match the helper
//! (needs `DATABEE_TEST_PG_URL`).
#[path = "../../../tests/common/pg.rs"]
mod pg;

use databee_adapter::{IntrospectOptions, SchemaIntrospector};
use databee_diff::diff;
use databee_postgres::{
    AlterOptions, PgExecutor, default_primary_key_name, default_unique_key_name, plan_alter,
};

async fn constraint_names(db: &pg::TestDb, table: &str) -> Vec<(String, char)> {
    let mut conn = db.connect().await;
    sqlx::query_as::<_, (String, i8)>(
        "SELECT conname::text, contype::\"char\" FROM pg_constraint \
         WHERE conrelid = format('%I', $1::text)::regclass ORDER BY conname",
    )
    .bind(table)
    .fetch_all(&mut conn)
    .await
    .unwrap()
    .into_iter()
    .map(|(n, t)| (n, t as u8 as char))
    .collect()
}

#[tokio::test]
async fn long_unnamed_keys_get_the_name_the_helper_predicts() {
    let Some(db) = pg::TestDb::create("long_unnamed_keys").await else {
        return;
    };
    // The composite key starts with the other column: equal truncations would make PostgreSQL
    // append a number, which depends on database state and is not modelled.
    let cases: [(String, String, String); 3] = [
        ("t".repeat(62), "ident".into(), "code".into()),
        ("tbl_".repeat(15), "c".repeat(40), "d".repeat(40)),
        ("ä".repeat(30), "ö".repeat(30), "x".into()),
    ];
    for (table, ucol, other) in &cases {
        db.run_script(&format!(
            "CREATE TABLE \"{table}\" (id int PRIMARY KEY, \"{ucol}\" int UNIQUE, \"{other}\" int, \
             UNIQUE (\"{other}\", \"{ucol}\"))"
        ))
        .await;
        let found = constraint_names(&db, table).await;
        let mut expected = vec![
            (default_primary_key_name(table), 'p'),
            (default_unique_key_name(table, &[ucol]), 'u'),
            (default_unique_key_name(table, &[other, ucol]), 'u'),
        ];
        expected.sort();
        assert_eq!(found, expected, "table {table}");
    }
}

#[tokio::test]
async fn alter_plan_drops_unnamed_keys_of_a_long_table() {
    let Some(db) = pg::TestDb::create("alter_long_unnamed_keys").await else {
        return;
    };
    let table = "t".repeat(62);
    let col = "c".repeat(50);
    db.run_script(&format!(
        "CREATE TABLE \"{table}\" (id int PRIMARY KEY, \"{col}\" int UNIQUE)"
    ))
    .await;
    let exec = PgExecutor::connect(&db.url, None).await.unwrap();
    let mut old = exec
        .introspector()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
        .project;
    // As if the model never named the keys: the planner has to derive PostgreSQL's names.
    let e = &mut old.entities[0];
    e.primary_key.as_mut().unwrap().name = None;
    e.unique_keys[0].name = None;
    let mut new = old.clone();
    new.entities[0].primary_key = None;
    new.entities[0].unique_keys.clear();
    let plan = plan_alter(&old, &new, &diff(&old, &new), &AlterOptions::default());
    assert!(plan.is_applicable(), "{:?}", plan.diagnostics);
    for g in plan.groups() {
        let sqls: Vec<&str> = plan.steps[g.steps].iter().map(|s| s.sql.as_str()).collect();
        exec.run(&sqls, g.transactional).await.unwrap();
    }
    assert!(constraint_names(&db, &table).await.is_empty());
}
