//! Introspection of the `shop` fixture and of the gaps (needs `DATABEE_TEST_MYSQL_URL` or
//! `DATABEE_TEST_MARIADB_URL`; a test runs once for each configured server).

#[path = "../../../tests/common/mysql.rs"]
mod mysql;

use std::collections::BTreeSet;

use databee_adapter::{
    Capability, DatabaseAdapter, IntrospectOptions, Introspection, SchemaIntrospector, Support,
};
use databee_model::{Entity, Field, IndexPart, LogicalType, Project, RefAction};
use databee_mysql::{Flavor, MysqlAdapter, MysqlIntrospector};
use serde_json::Value;

async fn pull(db: &mysql::TestDb) -> Introspection {
    MysqlIntrospector::connect(&db.url, None)
        .await
        .unwrap()
        .introspect(&IntrospectOptions::default())
        .await
        .unwrap()
}

fn entity<'a>(p: &'a Project, name: &str) -> &'a Entity {
    p.entities.iter().find(|e| e.name == name).unwrap()
}

fn field<'a>(e: &'a Entity, name: &str) -> &'a Field {
    e.fields.iter().find(|f| f.name == name).unwrap()
}

fn ext<'a>(e: &'a databee_model::Extensions, key: &str) -> Option<&'a Value> {
    databee_mysql::mysql(e)?.get(key)
}

fn flavor(server: mysql::Server) -> Flavor {
    match server {
        mysql::Server::Mysql => Flavor::Mysql,
        mysql::Server::Mariadb => Flavor::Mariadb,
    }
}

#[tokio::test]
async fn the_shop_fixture_is_captured() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("shop_captured", server, &url).await;
        db.load_fixture().await;
        let r = pull(&db).await;
        let p = &r.project;
        let mut verified: BTreeSet<Capability> = BTreeSet::new();

        // Project: dialect, flavor, server settings.
        assert_eq!(p.dialect, databee_model::Dialect::Mysql);
        assert_eq!(Flavor::of(p), flavor(server));
        let info = databee_mysql::mysql(&p.extensions).unwrap();
        assert!(info["sql_mode"].as_str().is_some());
        assert!(info["time_zone"].as_str().is_some());
        assert!(
            info["version"]
                .as_str()
                .unwrap()
                .chars()
                .next()
                .unwrap()
                .is_ascii_digit()
        );
        assert_eq!(p.namespaces.len(), 1);
        assert_eq!(p.namespaces[0].name, db.name);
        verified.insert(Capability::Namespace);
        assert_eq!(
            p.entities.len(),
            if server == mysql::Server::Mysql { 8 } else { 7 }
        );
        verified.insert(Capability::Table);
        verified.insert(Capability::Column);
        assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);

        // customer: unsigned auto increment key, unique key over a _ci collation, prefix index,
        // fulltext index, TINYINT(1), ENUM and SET, comments, engine and character set.
        let customer = entity(p, "customer");
        assert_eq!(customer.comment.as_deref(), Some("Customers of the shop"));
        assert_eq!(ext(&customer.extensions, "engine").unwrap(), "InnoDB");
        assert_eq!(ext(&customer.extensions, "charset").unwrap(), "utf8mb4");
        assert_eq!(
            ext(&customer.extensions, "collation").unwrap(),
            "utf8mb4_general_ci"
        );
        verified.insert(Capability::Comment);
        let id = field(customer, "id");
        assert_eq!(ext(&id.extensions, "type").unwrap(), "bigint unsigned");
        assert_eq!(ext(&id.extensions, "unsigned").unwrap(), true);
        assert_eq!(ext(&id.extensions, "auto_increment").unwrap(), true);
        verified.insert(Capability::Identity);
        verified.insert(Capability::UnsignedInt);
        assert_eq!(customer.primary_key.as_ref().unwrap().fields, [id.id]);
        verified.insert(Capability::PrimaryKey);
        let email = field(customer, "email");
        assert_eq!(
            ext(&email.extensions, "collation").unwrap(),
            "utf8mb4_general_ci"
        );
        assert_eq!(
            email.comment.as_deref(),
            Some("Login, unique ignoring case")
        );
        let uq = &customer.unique_keys[0];
        assert_eq!(uq.name.as_deref(), Some("uq_customer_email"));
        assert_eq!(uq.fields, [email.id]);
        verified.insert(Capability::UniqueKey);
        assert_eq!(
            ext(&field(customer, "country").extensions, "collation").unwrap(),
            "ascii_bin"
        );
        assert_eq!(
            field(customer, "country").default.as_ref().unwrap().source,
            "'DE'"
        );
        assert_eq!(
            ext(&field(customer, "is_active").extensions, "type").unwrap(),
            "tinyint(1)"
        );
        assert_eq!(
            field(customer, "is_active").ty,
            LogicalType::Int {
                bits: databee_model::IntBits::B16
            }
        );
        assert_eq!(
            field(customer, "created_at")
                .default
                .as_ref()
                .unwrap()
                .source
                .to_ascii_lowercase()
                .replace("()", ""),
            "current_timestamp"
        );
        assert!(
            ext(&field(customer, "updated_at").extensions, "on_update")
                .unwrap()
                .as_str()
                .unwrap()
                .to_ascii_lowercase()
                .starts_with("current_timestamp")
        );
        verified.insert(Capability::Default);
        let status = field(customer, "status");
        assert_eq!(status.ty, LogicalType::Native);
        assert_eq!(
            ext(&status.extensions, "values").unwrap(),
            &serde_json::json!(["new", "active", "blocked"])
        );
        verified.insert(Capability::EnumType);
        let tags = field(customer, "tags");
        assert_eq!(
            ext(&tags.extensions, "values").unwrap(),
            &serde_json::json!(["vip", "newsletter", "beta"])
        );
        verified.insert(Capability::SetType);
        let prefix = customer
            .indexes
            .iter()
            .find(|i| i.name == "idx_customer_name")
            .unwrap();
        assert_eq!(ext(&prefix.extensions, "parts").unwrap()[0]["prefix"], 20);
        verified.insert(Capability::PrefixIndex);
        verified.insert(Capability::Index);
        let fulltext = customer
            .indexes
            .iter()
            .find(|i| i.name == "ft_customer_bio")
            .unwrap();
        assert_eq!(ext(&fulltext.extensions, "method").unwrap(), "FULLTEXT");
        verified.insert(Capability::FulltextIndex);

        // product: generated columns, checks, spatial index, JSON, native geometry.
        let product = entity(p, "product");
        let gross = field(product, "gross");
        assert_eq!(ext(&gross.extensions, "storage").unwrap(), "stored");
        assert!(
            ext(&gross.extensions, "generated")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("price")
        );
        assert_eq!(
            ext(&field(product, "price_cents").extensions, "storage").unwrap(),
            "virtual"
        );
        verified.insert(Capability::GeneratedColumn);
        assert_eq!(product.checks.len(), 2, "{:?}", product.checks);
        verified.insert(Capability::Check);
        let spatial = product
            .indexes
            .iter()
            .find(|i| i.name == "sp_product_location")
            .unwrap();
        assert_eq!(ext(&spatial.extensions, "method").unwrap(), "SPATIAL");
        verified.insert(Capability::SpatialIndex);
        assert_eq!(field(product, "attrs").ty, LogicalType::Json);
        assert_eq!(field(product, "location").ty, LogicalType::Native);
        assert_eq!(
            ext(&field(product, "location").extensions, "type").unwrap(),
            "point"
        );
        assert_eq!(
            ext(&field(product, "weight_g").extensions, "type").unwrap(),
            "mediumint unsigned"
        );

        // orders: descending key part, foreign key actions, self-reference.
        let orders = entity(p, "orders");
        let idx = orders
            .indexes
            .iter()
            .find(|i| i.name == "idx_orders_customer_placed")
            .unwrap();
        assert_eq!(idx.parts.len(), 2);
        assert!(matches!(idx.parts[1], IndexPart::Field(_)));
        assert_eq!(ext(&idx.extensions, "parts").unwrap()[1]["desc"], true);
        let fk = &orders.foreign_keys[0];
        assert_eq!(fk.name, "fk_orders_customer");
        assert_eq!(fk.on_delete, RefAction::Cascade);
        assert_eq!(fk.on_update, RefAction::Restrict);
        assert_eq!(fk.target_entity, customer.id);
        verified.insert(Capability::ForeignKey);
        let category = entity(p, "category");
        assert_eq!(category.foreign_keys[0].target_entity, category.id);
        assert_eq!(category.foreign_keys[0].on_delete, RefAction::SetNull);
        let item = entity(p, "order_item");
        assert_eq!(item.primary_key.as_ref().unwrap().fields.len(), 2);
        assert_eq!(item.unique_keys.len(), 1);
        assert_eq!(
            ext(&field(item, "qty").extensions, "zerofill").unwrap(),
            true
        );

        // legacy_event: MyISAM, a zero date as default.
        let legacy = entity(p, "legacy_event");
        assert_eq!(ext(&legacy.extensions, "engine").unwrap(), "MyISAM");
        assert_eq!(
            field(legacy, "happened").default.as_ref().unwrap().source,
            "'0000-00-00 00:00:00'"
        );
        assert_eq!(ext(&legacy.extensions, "charset").unwrap(), "latin1");

        // all_types: every type has a mapping.
        let all = entity(p, "all_types");
        assert_eq!(all.fields.len(), 31);
        assert_eq!(field(all, "c_json").ty, LogicalType::Json);
        assert_eq!(
            ext(&field(all, "c_year").extensions, "type").unwrap(),
            "year"
        );
        assert_eq!(
            ext(&field(all, "c_time").extensions, "type").unwrap(),
            "time(3)"
        );
        assert_eq!(
            ext(&field(all, "c_bit").extensions, "type").unwrap(),
            "bit(1)"
        );
        assert_eq!(
            ext(&field(all, "c_binary").extensions, "type").unwrap(),
            "binary(16)"
        );
        assert_eq!(
            field(all, "c_timestamp").ty,
            LogicalType::Timestamp { tz: true }
        );
        assert_eq!(
            field(all, "c_datetime").ty,
            LogicalType::Timestamp { tz: false }
        );

        if server == mysql::Server::Mysql {
            // Functional key part, invisible index, check that is not enforced.
            let audit = entity(p, "audit_entry");
            let functional = audit
                .indexes
                .iter()
                .find(|i| i.name == "idx_audit_actor_lower")
                .unwrap();
            assert!(matches!(functional.parts[0], IndexPart::Expr(_)));
            verified.insert(Capability::ExpressionIndex);
            let hidden = audit
                .indexes
                .iter()
                .find(|i| i.name == "idx_audit_detail")
                .unwrap();
            assert_eq!(ext(&hidden.extensions, "visible").unwrap(), false);
            assert_eq!(ext(&audit.checks[0].extensions, "enforced").unwrap(), false);
        }

        // Every claim of the matrix is covered above; everything else is not claimed.
        let claimed: BTreeSet<Capability> = MysqlAdapter::new(flavor(server))
            .capabilities()
            .into_iter()
            .filter(|(_, s)| *s != Support::None)
            .map(|(c, _)| c)
            .collect();
        assert_eq!(claimed, verified, "{server:?}");
    }
}

#[tokio::test]
async fn objects_that_are_not_captured_are_reported() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("mysql_gaps", server, &url).await;
        db.run_script(
            "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, v INT NOT NULL) ENGINE=InnoDB;
             CREATE TABLE part (id INT NOT NULL, PRIMARY KEY (id)) ENGINE=InnoDB
               PARTITION BY HASH (id) PARTITIONS 2;
             CREATE VIEW vw AS SELECT id FROM t;
             CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW SET NEW.v = 1;
             CREATE PROCEDURE proc() SELECT 1;
             CREATE FUNCTION fn() RETURNS INT DETERMINISTIC RETURN 1;",
        )
        .await;
        let r = pull(&db).await;
        let kinds: Vec<&str> = r
            .diagnostics
            .iter()
            .inspect(|d| assert_eq!(d.rule_id, "DB-INT-001"))
            .map(|d| d.message.as_str())
            .collect();
        for expected in [
            "partitioned table",
            "view",
            "trigger",
            "procedure",
            "function",
        ] {
            assert!(
                kinds.iter().any(|m| m.starts_with(expected)),
                "{expected}: {kinds:?}"
            );
        }
        assert_eq!(r.project.entities.len(), 1);
    }
}

#[tokio::test]
async fn a_foreign_key_to_another_database_is_external() {
    for (server, url) in mysql::servers() {
        let a = mysql::TestDb::create("mysql_cross_a", server, &url).await;
        let b = mysql::TestDb::create("mysql_cross_b", server, &url).await;
        a.run_script("CREATE TABLE parent (id INT NOT NULL PRIMARY KEY) ENGINE=InnoDB;")
            .await;
        b.run_script(&format!(
            "CREATE TABLE child (id INT NOT NULL PRIMARY KEY, p INT NOT NULL,
               CONSTRAINT fk_child_parent FOREIGN KEY (p) REFERENCES `{}`.parent (id)) ENGINE=InnoDB;",
            a.name
        ))
        .await;
        let r = pull(&b).await;
        assert!(r.project.entities[0].foreign_keys.is_empty());
        assert_eq!(r.external_foreign_keys.len(), 1);
        assert_eq!(r.external_foreign_keys[0].target_namespace, a.name);
        assert_eq!(r.external_foreign_keys[0].target_entity, "parent");
        assert!(
            r.catalog_refs
                .contains_key(&r.external_foreign_keys[0].foreign_key.id)
        );

        // Both databases at once resolve the key.
        let both = MysqlIntrospector::connect(&b.url, None)
            .await
            .unwrap()
            .introspect(&IntrospectOptions {
                namespaces: Some(vec![a.name.clone(), b.name.clone()]),
            })
            .await
            .unwrap();
        assert_eq!(both.project.namespaces.len(), 2);
        let child = entity(&both.project, "child");
        assert_eq!(child.foreign_keys.len(), 1);
        assert!(both.external_foreign_keys.is_empty());
    }
}

#[tokio::test]
async fn a_missing_database_is_an_error() {
    for (server, url) in mysql::servers() {
        let db = mysql::TestDb::create("mysql_missing", server, &url).await;
        let err = MysqlIntrospector::connect(&db.url, None)
            .await
            .unwrap()
            .introspect(&IntrospectOptions {
                namespaces: Some(vec!["no_such_database".into()]),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no_such_database"), "{err}");
    }
}
