//! A relationship found in data (`meta.origin = inferred`, document databases) is never a
//! constraint: everything that emits structure leaves it out or shows it as inferred.

use databee_codegen::Lang;
use databee_diff::diff;
use databee_model::{
    Dialect, Entity, EntityKind, Extensions, Field, ForeignKey, IdGen, IntBits, Key, LogicalType,
    Meta, Origin, Project, SeqIdGen,
};
use databee_postgres::AlterOptions;
use databee_render::{Format, RenderOptions, View};

fn field(ids: &mut SeqIdGen, name: &str, nullable: bool) -> Field {
    Field {
        id: ids.next_id(),
        name: name.to_owned(),
        ty: LogicalType::Int { bits: IntBits::B64 },
        nullable,
        optional: false,
        sensitive: false,
        default: None,
        comment: None,
        children: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    }
}

fn entity(ids: &mut SeqIdGen, ns: databee_model::Id, name: &str, fields: Vec<Field>) -> Entity {
    Entity {
        id: ids.next_id(),
        namespace: ns,
        name: name.to_owned(),
        kind: EntityKind::Table,
        comment: None,
        primary_key: Some(Key {
            id: ids.next_id(),
            name: None,
            name_generated: false,
            fields: vec![fields[0].id],
            extensions: Extensions::default(),
        }),
        fields,
        unique_keys: vec![],
        foreign_keys: vec![],
        checks: vec![],
        indexes: vec![],
        meta: Meta::default(),
        extensions: Extensions::default(),
    }
}

/// `orders.customer_id` refers to `customers.id`, once declared and once inferred.
fn project(dialect: Dialect, origin: Origin) -> Project {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("refs");
    p.dialect = dialect;
    let ns = databee_model::Namespace {
        id: ids.next_id(),
        name: match dialect {
            Dialect::Sqlite => "main".into(),
            _ => "public".into(),
        },
        comment: None,
        extensions: Extensions::default(),
    };
    let cf = vec![field(&mut ids, "id", false)];
    let customers = entity(&mut ids, ns.id, "customers", cf);
    let of = vec![
        field(&mut ids, "id", false),
        field(&mut ids, "customer_id", true),
    ];
    let mut orders = entity(&mut ids, ns.id, "orders", of);
    orders.foreign_keys.push(ForeignKey {
        id: ids.next_id(),
        name: "orders_customer_id_fkey".into(),
        name_generated: false,
        fields: vec![orders.fields[1].id],
        target_entity: customers.id,
        target_fields: vec![customers.fields[0].id],
        on_delete: Default::default(),
        on_update: Default::default(),
        meta: Meta {
            origin,
            confidence: None,
        },
        extensions: Extensions::default(),
    });
    p.namespaces.push(ns);
    p.entities.push(customers);
    p.entities.push(orders);
    p.canonicalize();
    p
}

fn ddl_text(
    artifact: Result<databee_postgres::DdlArtifact, Vec<databee_model::Diagnostic>>,
) -> String {
    artifact
        .unwrap()
        .statements
        .iter()
        .map(|s| s.sql.clone())
        .collect::<Vec<_>>()
        .join(";\n")
}

#[test]
fn sql_ddl_emits_a_declared_key_and_leaves_the_inferred_one_out() {
    for origin in [Origin::Declared, Origin::Inferred] {
        let emitted = origin == Origin::Declared;
        let pg = ddl_text(databee_postgres::emit_ddl(&project(
            Dialect::Postgres,
            origin,
        )));
        assert_eq!(pg.contains("FOREIGN KEY"), emitted, "{pg}");
        let my = databee_mysql::emit_ddl(&project(Dialect::Mysql, origin)).unwrap();
        let my: String = my.statements.iter().map(|s| s.sql.clone()).collect();
        assert_eq!(my.contains("FOREIGN KEY"), emitted, "{my}");
        let lite = databee_sqlite::emit_ddl(&project(Dialect::Sqlite, origin)).unwrap();
        let lite: String = lite.statements.iter().map(|s| s.sql.clone()).collect();
        assert_eq!(lite.contains("FOREIGN KEY"), emitted, "{lite}");
    }
}

#[test]
fn alter_plans_neither_add_nor_drop_an_inferred_key() {
    let none = {
        let mut p = project(Dialect::Postgres, Origin::Inferred);
        p.entities[1].foreign_keys.clear();
        p
    };
    let inferred = project(Dialect::Postgres, Origin::Inferred);
    let steps = |old: &Project, new: &Project| {
        let changes = diff(old, new);
        databee_postgres::plan_alter(old, new, &changes, &AlterOptions::default())
            .steps
            .iter()
            .map(|s| s.sql.clone())
            .collect::<Vec<_>>()
    };
    let add = steps(&none, &inferred);
    assert!(add.iter().all(|s| !s.contains("FOREIGN KEY")), "{add:?}");
    let drop = steps(&inferred, &none);
    assert!(
        drop.iter().all(|s| !s.contains("DROP CONSTRAINT")),
        "{drop:?}"
    );
    let declared = project(Dialect::Postgres, Origin::Declared);
    assert!(
        steps(&none, &declared)
            .iter()
            .any(|s| s.contains("FOREIGN KEY")),
        "a declared key is still added"
    );
}

#[test]
fn views_show_the_inferred_relationship_as_inferred() {
    let p = project(Dialect::Postgres, Origin::Inferred);
    let (dbml, _) = databee_viz::to_dbml(&p);
    assert!(!dbml.contains("Ref"), "{dbml}");
    let mermaid = databee_viz::erd_mermaid(&p, &Default::default());
    assert!(
        !mermaid.contains("||--") && !mermaid.contains("}o--"),
        "{mermaid}"
    );
    let dict = databee_viz::to_dictionary(&p, None);
    assert!(
        dict.markdown.contains("orders_customer_id_fkey (inferred)"),
        "{}",
        dict.markdown
    );
    assert!(!dict.markdown.contains("| FK "), "{}", dict.markdown);

    let mut opts = RenderOptions::new(View::Erd { namespaces: None });
    opts.format = Format::Svg;
    let svg = databee_render::render(&p, &opts).svg_or_html;
    assert!(svg.contains("data-origin=\"inferred\""), "{svg}");
    assert!(svg.contains(">inferred<"));
    let declared = databee_render::render(&project(Dialect::Postgres, Origin::Declared), &opts);
    assert!(!declared.svg_or_html.contains("inferred"));
    opts.format = Format::Html;
    let html = databee_render::render(&p, &opts).svg_or_html;
    assert!(html.contains("(inferred)"));
}

#[test]
fn codegen_and_lint_ignore_the_inferred_relationship() {
    let p = project(Dialect::Postgres, Origin::Inferred);
    for lang in [Lang::TypeScript, Lang::Python, Lang::CSharp] {
        let g = databee_codegen::generate(&p, lang);
        assert!(
            g.diagnostics
                .iter()
                .any(|d| d.rule_id == "DB-GEN-004" && d.message.contains("inferred")),
            "{lang:?}: {:?}",
            g.diagnostics
        );
        let text: String = g.files.iter().map(|f| f.content.clone()).collect();
        assert!(!text.to_lowercase().contains("references("), "{lang:?}");
    }
    let findings = databee_lint::lint(&p, &p.lint);
    assert!(
        findings
            .iter()
            .all(|d| !d.message.contains("orders_customer_id_fkey")),
        "{findings:?}"
    );
    let declared = databee_lint::lint(&project(Dialect::Postgres, Origin::Declared), &p.lint);
    assert!(
        declared
            .iter()
            .any(|d| d.message.contains("orders_customer_id_fkey"))
    );
}

#[test]
fn the_migration_plan_has_no_step_for_an_inferred_key() {
    use databee_migrate::{BuildInput, StoredRules, build};
    let rules = StoredRules::default();
    for (origin, expected) in [(Origin::Declared, true), (Origin::Inferred, false)] {
        let p = project(Dialect::Postgres, origin);
        let plan = build(BuildInput {
            name: "m",
            target: &p,
            rules: &rules,
            source_dialect: Dialect::Mysql,
            source_project: "src",
            source_revision: "r",
            target_revision: "t",
            batch_size: 100,
        });
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(json.contains("orders_customer_id_fkey"), expected, "{json}");
    }
}
