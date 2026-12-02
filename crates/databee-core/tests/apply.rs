//! `generate alter`, approval and `plan apply` against a real PostgreSQL (see `DATABEE_TEST_PG_URL`).

#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::path::{Path, PathBuf};

use databee_core::{
    AlterRequest, ApplyReport, ApplyRequest, PullRequest, apply_plan, approve_plan, generate_alter,
    init, load_plan, project, pull, snapshot,
};
use databee_diff::compare;
use databee_model::*;
use databee_postgres::normalize_for_database;
use sqlx::{AssertSqlSafe, Connection};

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    config: PathBuf,
    db: pg::TestDb,
}

/// The fixture database, pulled into a project, with snapshot `v1`.
async fn setup(test: &str) -> Option<Env> {
    setup_with(test, false).await
}

/// Like `setup`; `extended` adds the roundtrip fixture (second schema, arrays, more constraints).
async fn setup_with(test: &str, extended: bool) -> Option<Env> {
    let db = pg::TestDb::create(test).await?;
    if extended {
        db.load_extended_fixture().await;
    } else {
        db.load_fixture().await;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    let config = tmp.path().join("config");
    init(&dir, None).unwrap();
    pull(PullRequest {
        project_dir: &dir,
        config_dir: &config,
        connection: None,
        url: Some(&db.url),
        schemas: &[],
    })
    .await
    .unwrap();
    snapshot(&dir, Some("v1")).unwrap();
    Some(Env {
        _tmp: tmp,
        dir,
        config,
        db,
    })
}

fn edit(dir: &Path, change: impl FnOnce(&mut Project)) {
    let mut model = project::open(dir).unwrap().project;
    change(&mut model);
    project::save(dir, &model).unwrap();
}

fn entity_mut<'a>(p: &'a mut Project, name: &str) -> &'a mut Entity {
    p.entities.iter_mut().find(|e| e.name == name).unwrap()
}

fn new_field(name: &str, ty: LogicalType, nullable: bool) -> Field {
    Field {
        optional: false,
        sensitive: false,
        id: Id::new(),
        name: name.into(),
        ty,
        nullable,
        default: None,
        comment: None,
        children: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    }
}

fn request<'a>(env: &'a Env, name: &'a str) -> AlterRequest<'a> {
    AlterRequest {
        project_dir: &env.dir,
        from: None,
        to: None,
        renames: &[],
        name: Some(name),
    }
}

/// Generates and approves a plan the way a human would.
fn plan_and_approve(env: &Env, name: &str) -> databee_core::AlterReport {
    let report = generate_alter(request(env, name)).unwrap();
    assert!(report.applicable, "{:#?}", report.diagnostics);
    approve_plan(&env.dir, &env.config, name, &mut |_| true).unwrap();
    report
}

async fn apply(
    env: &Env,
    name: &str,
    stop_after_groups: Option<usize>,
) -> Result<ApplyReport, databee_core::CoreError> {
    apply_plan(ApplyRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        name,
        connection: None,
        url: Some(&env.db.url),
        stop_after_groups,
    })
    .await
}

async fn scalar_bool(env: &Env, sql: &str) -> bool {
    let mut conn = env.db.connect().await;
    sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut conn)
        .await
        .unwrap()
}

/// Reads the database again and compares it with the model in the project.
async fn assert_database_matches_project(env: &Env) {
    let dir = env._tmp.path().join("verify");
    init(&dir, None).unwrap();
    pull(PullRequest {
        project_dir: &dir,
        config_dir: &env.config,
        connection: None,
        url: Some(&env.db.url),
        schemas: &[],
    })
    .await
    .unwrap();
    let pulled = project::open(&dir).unwrap().project;
    let mut expected = project::open(&env.dir).unwrap().project;
    normalize_for_database(&mut expected);
    let differences = compare(&expected, &pulled);
    assert!(differences.is_empty(), "{differences:#?}");
}

#[tokio::test]
async fn model_change_reaches_the_database() {
    let Some(env) = setup("model_change_reaches_the_database").await else {
        return;
    };
    edit(&env.dir, |p| {
        let created_at;
        {
            let order = entity_mut(p, "order");
            created_at = order
                .fields
                .iter()
                .find(|f| f.name == "created_at")
                .unwrap()
                .id;
            order.name = "purchase".into();
            order.indexes.push(Index {
                id: Id::new(),
                name: "purchase_created_at_idx".into(),
                name_generated: false,
                unique: false,
                parts: vec![IndexPart::Field(created_at)],
                predicate: None,
                extensions: Extensions::default(),
            });
        }
        let customer = entity_mut(p, "customer");
        customer
            .fields
            .push(new_field("note", LogicalType::Text { max_len: None }, true));
        let name = customer
            .fields
            .iter_mut()
            .find(|f| f.name == "name")
            .unwrap();
        name.ty = LogicalType::Text { max_len: Some(300) };
        if let TypeKind::Enum { values } = &mut p.types[0].kind {
            values.push("refunded".into());
        }
    });

    let report = plan_and_approve(&env, "main");
    assert_eq!(report.steps, 5, "{report:#?}");
    let sql = std::fs::read_to_string(env.dir.join("plans/main.sql")).unwrap();
    assert!(sql.contains("RENAME TO \"purchase\""), "{sql}");
    assert!(sql.contains("CREATE INDEX CONCURRENTLY \"purchase_created_at_idx\""));
    assert!(!sql.contains("DROP TABLE"));

    let done = apply(&env, "main", None).await.unwrap();
    assert!(done.completed, "{:#?}", done.diagnostics);
    assert_eq!((done.steps_applied, done.resumed_from), (5, 0));
    assert_database_matches_project(&env).await;
    // Renamed, not recreated: the data model still has the same table behind the new name.
    assert!(scalar_bool(&env, "SELECT to_regclass('public.purchase') IS NOT NULL").await);
    assert!(scalar_bool(&env, "SELECT to_regclass('public.\"order\"') IS NULL").await);

    // A finished plan runs no step again.
    let again = apply(&env, "main", None).await.unwrap();
    assert!(again.completed);
    assert_eq!((again.steps_applied, again.resumed_from), (0, 5));
}

#[tokio::test]
async fn apply_needs_an_approval_for_the_current_hash() {
    let Some(env) = setup("apply_needs_an_approval").await else {
        return;
    };
    edit(&env.dir, |p| {
        entity_mut(p, "order").name = "purchase".into()
    });
    generate_alter(request(&env, "rename")).unwrap();

    // Not approved yet.
    let err = apply(&env, "rename", None).await.unwrap_err().to_string();
    assert!(err.contains("not approved"), "{err}");
    assert!(scalar_bool(&env, "SELECT to_regclass('public.\"order\"') IS NOT NULL").await);

    // Approved, then changed.
    approve_plan(&env.dir, &env.config, "rename", &mut |_| true).unwrap();
    let path = env.dir.join("plans/rename.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace("TO \\\"purchase\\\"", "TO \\\"purchased\\\""),
    )
    .unwrap();
    let err = apply(&env, "rename", None).await.unwrap_err().to_string();
    assert!(err.contains("changed after it was generated"), "{err}");
    assert!(!load_plan(&env.dir, "rename").unwrap().intact());
    assert!(scalar_bool(&env, "SELECT to_regclass('public.\"order\"') IS NOT NULL").await);
    assert!(!env.dir.join("plans/rename.progress.json").exists());
}

#[tokio::test]
async fn a_manual_change_of_the_database_is_caught_before_the_first_step() {
    let Some(env) = setup("manual_change_is_caught").await else {
        return;
    };
    edit(&env.dir, |p| {
        entity_mut(p, "order").name = "purchase".into()
    });
    plan_and_approve(&env, "rename");

    env.db
        .run_script("ALTER TABLE customer ADD COLUMN vip boolean;")
        .await;
    let report = apply(&env, "rename", None).await.unwrap();
    assert!(!report.completed);
    assert_eq!(report.steps_applied, 0);
    let rules: Vec<&str> = report
        .diagnostics
        .iter()
        .map(|d| d.rule_id.as_str())
        .collect();
    assert!(rules.contains(&"DB-ALT-007"), "{rules:?}");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.message.contains("customer.columns.vip")),
        "{:#?}",
        report.diagnostics
    );
    // Nothing ran.
    assert!(scalar_bool(&env, "SELECT to_regclass('public.\"order\"') IS NOT NULL").await);
    assert!(!env.dir.join("plans/rename.progress.json").exists());
}

fn two_group_change(p: &mut Project) {
    let customer = entity_mut(p, "customer");
    customer
        .fields
        .push(new_field("note", LogicalType::Text { max_len: None }, true));
    let name = customer
        .fields
        .iter()
        .find(|f| f.name == "name")
        .unwrap()
        .id;
    customer.indexes.push(Index {
        id: Id::new(),
        name: "customer_name_idx".into(),
        name_generated: false,
        unique: false,
        parts: vec![IndexPart::Field(name)],
        predicate: None,
        extensions: Extensions::default(),
    });
}

#[tokio::test]
async fn an_interrupted_plan_continues_after_the_last_completed_group() {
    let Some(env) = setup("interrupted_plan_continues").await else {
        return;
    };
    edit(&env.dir, two_group_change);
    plan_and_approve(&env, "two");

    let first = apply(&env, "two", Some(1)).await.unwrap();
    assert!(!first.completed);
    assert_eq!(first.steps_applied, 1);
    assert!(scalar_bool(
        &env,
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 'customer' AND column_name = 'note')"
    )
    .await);
    assert!(
        scalar_bool(
            &env,
            "SELECT to_regclass('public.customer_name_idx') IS NULL"
        )
        .await
    );
    let progress = std::fs::read_to_string(env.dir.join("plans/two.progress.json")).unwrap();
    assert!(progress.contains("\"completed_steps\": 1"), "{progress}");

    // The database no longer matches the source model, but a resumed run does not check that.
    let second = apply(&env, "two", None).await.unwrap();
    assert!(second.completed, "{:#?}", second.diagnostics);
    assert_eq!((second.resumed_from, second.steps_applied), (1, 1));
    assert_database_matches_project(&env).await;
}

/// An index build the interrupted run left invalid, and one that finished unnoticed.
#[tokio::test]
async fn a_resumed_index_build_replaces_an_invalid_index_and_keeps_a_valid_one() {
    for (valid, test) in [
        (false, "resume_invalid_index"),
        (true, "resume_valid_index"),
    ] {
        let Some(env) = setup(test).await else {
            return;
        };
        edit(&env.dir, two_group_change);
        plan_and_approve(&env, "two");
        let first = apply(&env, "two", Some(1)).await.unwrap();
        assert_eq!(first.steps_applied, 1);

        if valid {
            env.db
                .run_script("CREATE INDEX CONCURRENTLY customer_name_idx ON customer (name);")
                .await;
        } else {
            // A unique build on duplicate values fails and leaves an invalid index behind.
            env.db
                .run_script(
                    "INSERT INTO customer (email, name) VALUES ('a@x', 'dup'), ('b@x', 'dup');",
                )
                .await;
            let mut conn = env.db.connect().await;
            let failed = sqlx::raw_sql(AssertSqlSafe(
                "CREATE UNIQUE INDEX CONCURRENTLY customer_name_idx ON customer (name)".to_owned(),
            ))
            .execute(&mut conn)
            .await;
            assert!(failed.is_err());
            conn.close().await.unwrap();
            assert!(
                scalar_bool(
                    &env,
                    "SELECT NOT indisvalid FROM pg_index WHERE indexrelid = 'public.customer_name_idx'::regclass"
                )
                .await
            );
        }

        let done = apply(&env, "two", None).await.unwrap();
        assert!(done.completed, "{valid}: {:#?}", done.diagnostics);
        assert!(
            scalar_bool(
                &env,
                "SELECT indisvalid AND NOT indisunique FROM pg_index WHERE indexrelid = 'public.customer_name_idx'::regclass"
            )
            .await
        );
    }
}

#[tokio::test]
async fn a_failing_step_stops_the_plan_and_the_fixed_database_resumes_there() {
    let Some(env) = setup("failing_step_resumes").await else {
        return;
    };
    // SET NOT NULL on a nullable column that holds NULLs.
    env.db
        .run_script(
            "ALTER TABLE customer ALTER COLUMN name DROP NOT NULL; \
             INSERT INTO customer (email, name) VALUES ('n@x', NULL);",
        )
        .await;
    pull(PullRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        connection: None,
        url: Some(&env.db.url),
        schemas: &[],
    })
    .await
    .unwrap();
    snapshot(&env.dir, Some("v2")).unwrap();
    edit(&env.dir, |p| {
        let name = entity_mut(p, "customer")
            .fields
            .iter_mut()
            .find(|f| f.name == "name")
            .unwrap();
        name.nullable = false;
    });
    let report = generate_alter(AlterRequest {
        from: Some("v2"),
        ..request(&env, "nn")
    })
    .unwrap();
    assert_eq!(report.steps, 4);
    approve_plan(&env.dir, &env.config, "nn", &mut |_| true).unwrap();

    let err = apply(&env, "nn", None).await.unwrap_err().to_string();
    assert!(err.contains("step 2 of 4"), "{err}");
    let progress = std::fs::read_to_string(env.dir.join("plans/nn.progress.json")).unwrap();
    assert!(progress.contains("\"completed_steps\": 1"), "{progress}");

    env.db
        .run_script("UPDATE customer SET name = 'unknown' WHERE name IS NULL;")
        .await;
    let done = apply(&env, "nn", None).await.unwrap();
    assert!(done.completed, "{:#?}", done.diagnostics);
    assert_eq!((done.resumed_from, done.steps_applied), (1, 3));
    assert!(
        scalar_bool(
            &env,
            "SELECT attnotnull FROM pg_attribute WHERE attrelid = 'customer'::regclass AND attname = 'name'"
        )
        .await
    );
    // The helper constraint is gone.
    assert!(
        scalar_bool(
            &env,
            "SELECT NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'databee_nn_name')"
        )
        .await
    );
}

#[tokio::test]
async fn a_table_dropped_and_created_in_the_database_is_a_possible_rename() {
    let Some(env) = setup("possible_rename_after_pull").await else {
        return;
    };
    env.db
        .run_script(
            "CREATE TABLE purchase (LIKE \"order\" INCLUDING ALL); \
             DROP VIEW open_orders; \
             DROP TABLE \"order\";",
        )
        .await;
    pull(PullRequest {
        project_dir: &env.dir,
        config_dir: &env.config,
        connection: None,
        url: Some(&env.db.url),
        schemas: &[],
    })
    .await
    .unwrap();

    let report = generate_alter(request(&env, "guess")).unwrap();
    let rules: Vec<&str> = report
        .diagnostics
        .iter()
        .map(|d| d.rule_id.as_str())
        .collect();
    assert!(rules.contains(&"DB-ALT-003"), "{:#?}", report.diagnostics);
    assert!(!report.applicable);
    let err = approve_plan(&env.dir, &env.config, "guess", &mut |_| true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("has errors"), "{err}");

    let renames = ["public.order=public.purchase".to_owned()];
    let confirmed = generate_alter(AlterRequest {
        renames: &renames,
        ..request(&env, "confirmed")
    })
    .unwrap();
    assert!(
        confirmed
            .diagnostics
            .iter()
            .all(|d| d.rule_id != "DB-ALT-003"),
        "{:#?}",
        confirmed.diagnostics
    );
    let sql = std::fs::read_to_string(env.dir.join("plans/confirmed.sql")).unwrap();
    assert!(
        sql.contains("ALTER TABLE \"public\".\"order\" RENAME TO \"purchase\""),
        "{sql}"
    );
    assert!(!sql.contains("DROP TABLE"), "{sql}");
}

#[tokio::test]
async fn a_not_null_column_without_default_blocks_the_plan() {
    let Some(env) = setup("backfill_blocks_the_plan").await else {
        return;
    };
    edit(&env.dir, |p| {
        entity_mut(p, "customer").fields.push(new_field(
            "region",
            LogicalType::Text { max_len: None },
            false,
        ));
    });
    let report = generate_alter(request(&env, "region")).unwrap();
    assert!(!report.applicable);
    assert_eq!(report.backfills, 1);
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-ALT-001"));
    let err = apply(&env, "region", None).await.unwrap_err().to_string();
    assert!(err.contains("not approved"), "{err}");
}

fn named_key(name: &str, field: Id) -> Key {
    Key {
        id: Id::new(),
        name: Some(name.into()),
        name_generated: false,
        fields: vec![field],
        extensions: Extensions::default(),
    }
}

#[tokio::test]
async fn a_larger_plan_with_constraints_and_new_objects_reaches_the_database() {
    let Some(env) = setup_with("larger_plan_reaches_the_database", true).await else {
        return;
    };
    edit(&env.dir, |p| {
        let public = p.namespaces.iter().find(|n| n.name == "public").unwrap().id;
        let customer = entity_mut(p, "customer");
        let (customer_id, customer_pk) = (customer.id, customer.fields[0].id);

        // Check and foreign key on existing tables.
        let event = entity_mut(p, "event");
        let event_id = event.fields[0].id;
        event.checks.push(Check {
            id: Id::new(),
            name: "event_id_pos".into(),
            name_generated: false,
            expr: Expr::new("(id > 0)"),
            extensions: Extensions::default(),
        });
        let event_entity = event.id;
        let odd = entity_mut(p, "Odd Name");
        odd.foreign_keys.push(ForeignKey {
            meta: Default::default(),
            id: Id::new(),
            name: "odd_order_fkey".into(),
            name_generated: false,
            fields: vec![odd.fields[0].id],
            target_entity: event_entity,
            target_fields: vec![event_id],
            on_delete: RefAction::Cascade,
            on_update: RefAction::NoAction,
            extensions: Extensions::default(),
        });

        // Drop a column and an index, tighten a column, change defaults.
        let item = entity_mut(p, "order_item");
        item.fields.retain(|f| f.name != "ratio");
        item.indexes.retain(|i| i.name != "order_item_sku_idx");
        item.fields
            .iter_mut()
            .find(|f| f.name == "amount")
            .unwrap()
            .nullable = false;
        let order = entity_mut(p, "order");
        let mut priority = new_field("priority", LogicalType::Int { bits: IntBits::B32 }, false);
        priority.default = Some(Expr::new("0"));
        order.fields.push(priority);
        order
            .fields
            .iter_mut()
            .find(|f| f.name == "note")
            .unwrap()
            .default = Some(Expr::new("'y'::text"));

        // A new enum and a new table that uses it and points at customer.
        let level = TypeDef {
            id: Id::new(),
            namespace: public,
            name: "level".into(),
            kind: TypeKind::Enum {
                values: vec!["low".into(), "high".into()],
            },
            extensions: Extensions::default(),
        };
        let level_id = level.id;
        p.types.push(level);
        let id = new_field("id", LogicalType::Int { bits: IntBits::B64 }, false);
        let kind = new_field("kind", LogicalType::Enum { type_id: level_id }, false);
        let owner = new_field(
            "customer_id",
            LogicalType::Int { bits: IntBits::B64 },
            false,
        );
        let (pk, owner_id) = (id.id, owner.id);
        p.entities.push(Entity {
            id: Id::new(),
            namespace: public,
            name: "audit_log".into(),
            kind: EntityKind::Table,
            comment: Some("Audit trail".into()),
            fields: vec![id, kind, owner],
            primary_key: Some(named_key("audit_log_pkey", pk)),
            unique_keys: vec![],
            foreign_keys: vec![ForeignKey {
                meta: Default::default(),
                id: Id::new(),
                name: "audit_log_customer_fkey".into(),
                name_generated: false,
                fields: vec![owner_id],
                target_entity: customer_id,
                target_fields: vec![customer_pk],
                on_delete: RefAction::Cascade,
                on_update: RefAction::NoAction,
                extensions: Extensions::default(),
            }],
            checks: vec![],
            indexes: vec![Index {
                id: Id::new(),
                name: "audit_log_customer_idx".into(),
                name_generated: false,
                unique: false,
                parts: vec![IndexPart::Field(owner_id)],
                predicate: None,
                extensions: Extensions::default(),
            }],
            meta: Meta::default(),
            extensions: Extensions::default(),
        });
    });

    let report = plan_and_approve(&env, "larger");
    assert_eq!(report.destructive, 2, "{report:#?}");
    let sql = std::fs::read_to_string(env.dir.join("plans/larger.sql")).unwrap();
    for needle in [
        "DROP INDEX CONCURRENTLY \"public\".\"order_item_sku_idx\"",
        "DROP COLUMN \"ratio\"",
        "CREATE TABLE \"public\".\"audit_log\"",
        "\"odd_order_fkey\" FOREIGN KEY",
        "VALIDATE CONSTRAINT \"odd_order_fkey\"",
        "VALIDATE CONSTRAINT \"event_id_pos\"",
        "CREATE INDEX \"audit_log_customer_idx\"",
    ] {
        assert!(sql.contains(needle), "missing {needle}\n{sql}");
    }

    let done = apply(&env, "larger", None).await.unwrap();
    assert!(done.completed, "{:#?}", done.diagnostics);
    assert_database_matches_project(&env).await;
}

#[tokio::test]
async fn a_column_added_in_the_middle_ends_up_last_and_is_only_an_info() {
    let Some(env) = setup("column_added_in_the_middle").await else {
        return;
    };
    edit(&env.dir, |p| {
        entity_mut(p, "customer").fields.insert(
            1,
            new_field("note", LogicalType::Text { max_len: None }, true),
        );
    });
    let report = plan_and_approve(&env, "middle");
    assert!(report.diagnostics.iter().any(|d| d.rule_id == "DB-ALT-008"));
    let done = apply(&env, "middle", None).await.unwrap();
    assert!(done.completed, "{:#?}", done.diagnostics);
    let infos: Vec<_> = done
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "DB-ALT-008")
        .collect();
    assert_eq!(infos.len(), 1, "{:#?}", done.diagnostics);
    assert_eq!(infos[0].severity, Severity::Info);
    assert!(done.diagnostics.iter().all(|d| d.rule_id != "DB-ALT-004"));
}
