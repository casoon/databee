#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
mod common {
    pub mod xml;
}

use common::xml::{self, Node};
use databee_diff::diff;
use databee_model::*;
use databee_render::{Detail, RenderOptions, Rendered, Theme, View, render};
use fixture::*;

fn svg_of(project: &Project, view: View, detail: Detail) -> (Rendered, Node) {
    let mut opts = RenderOptions::new(view);
    opts.detail = detail;
    let out = render(project, &opts);
    let root = xml::parse(&out.svg_or_html).unwrap_or_else(|e| panic!("not well-formed: {e}"));
    (out, root)
}

fn erd() -> View {
    View::Erd { namespaces: None }
}

#[test]
fn erd_is_well_formed_and_shows_every_entity() {
    let (p, _) = project();
    let (out, root) = svg_of(&p, erd(), Detail::Columns);
    assert_eq!(root.name, "svg");
    assert_eq!(root.attr("role"), Some("img"));
    let entities = root.by_class("entity");
    let names: Vec<_> = entities
        .iter()
        .filter_map(|n| n.attr("data-name"))
        .collect();
    assert_eq!(names, ["customer", "order"]);
    assert_eq!((out.stats.entities, out.stats.relationships), (2, 1));
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    // title and desc for assistive technology
    let title = root.children.iter().find(|n| n.name == "title").unwrap();
    assert!(title.text.contains("orders"));
    let desc = root.children.iter().find(|n| n.name == "desc").unwrap();
    assert!(
        desc.text
            .contains("order(customer_id) references customer(id)")
    );
}

#[test]
fn key_markers_sit_on_the_right_columns() {
    let (p, _) = project();
    let (_, root) = svg_of(&p, erd(), Detail::Columns);
    let chips = |entity: &str, column: &str| -> Vec<String> {
        let e = root.find_class("entity", "data-name", entity);
        let col = e
            .by_class("column")
            .into_iter()
            .find(|c| {
                c.children
                    .iter()
                    .any(|t| t.name == "text" && t.text == column)
            })
            .unwrap_or_else(|| panic!("no column {column}"));
        col.children
            .iter()
            .filter(|t| t.name == "text" && matches!(t.text.as_str(), "PK" | "FK" | "UK" | "IX"))
            .map(|t| t.text.clone())
            .collect()
    };
    assert_eq!(chips("customer", "id"), ["PK"]);
    assert_eq!(chips("customer", "email"), ["UK"]);
    assert!(chips("customer", "name").is_empty());
    assert_eq!(chips("order", "id"), ["PK"]);
    assert_eq!(chips("order", "customer_id"), ["FK", "IX"]);
    assert!(chips("order", "status").is_empty());
}

#[test]
fn relationship_carries_cardinalities_and_marks() {
    let (p, _) = project();
    let (_, root) = svg_of(&p, erd(), Detail::Columns);
    let rels = root.by_class("relationship");
    assert_eq!(rels.len(), 1);
    let r = rels[0];
    // order.customer_id is NOT NULL: exactly one customer; a customer has 0..n orders.
    assert_eq!(r.attr("data-parent-cardinality"), Some("1"));
    assert_eq!(r.attr("data-child-cardinality"), Some("0..n"));
    let order = root.find_class("entity", "data-name", "order");
    let customer = root.find_class("entity", "data-name", "customer");
    assert_eq!(r.attr("data-child"), order.attr("data-id"));
    assert_eq!(r.attr("data-parent"), customer.attr("data-id"));
    // one polyline, two bars for "exactly one", three feet and a circle for "0..n"
    let lines = r
        .descendants()
        .into_iter()
        .filter(|n| n.name == "line")
        .count();
    assert_eq!(lines, 2 + 3);
    assert_eq!(
        r.descendants()
            .into_iter()
            .filter(|n| n.name == "polyline")
            .count(),
        1
    );
}

#[test]
fn nullable_and_unique_foreign_keys_change_the_cardinality() {
    let (mut p, _) = project();
    let order = p.entities.iter_mut().find(|e| e.name == "order").unwrap();
    order.fields[1].nullable = true;
    let fk_field = order.fields[1].id;
    order.unique_keys.push(Key {
        id: Id::from_ulid(ulid::Ulid::from_parts(0, 99)),
        name: Some("order_customer_key".into()),
        name_generated: false,
        fields: vec![fk_field],
        extensions: Extensions::default(),
    });
    let (_, root) = svg_of(&p, erd(), Detail::Columns);
    let r = root.by_class("relationship")[0];
    assert_eq!(r.attr("data-parent-cardinality"), Some("0..1"));
    assert_eq!(r.attr("data-child-cardinality"), Some("0..1"));
}

#[test]
fn detail_levels_change_the_rows() {
    let (p, _) = project();
    let rows = |detail| {
        let (_, root) = svg_of(&p, erd(), detail);
        let o = root.find_class("entity", "data-name", "order");
        (o.by_class("column").len(), o.texts().join("|"))
    };
    let (keys, keys_text) = rows(Detail::Keys);
    assert_eq!(keys, 2);
    assert!(keys_text.contains("+ 3 more columns"));
    assert_eq!(rows(Detail::Columns).0, 5);
    let (full, full_text) = rows(Detail::Full);
    assert_eq!(full, 5);
    assert!(full_text.contains("not null"));
    assert!(full_text.contains("default now()"));
    assert!(full_text.contains("index order_customer_id_idx (customer_id)"));
}

#[test]
fn overview_shows_names_only() {
    let (p, _) = project();
    let (out, root) = svg_of(&p, View::Overview, Detail::Full);
    assert!(root.by_class("column").is_empty());
    assert_eq!(root.by_class("entity").len(), 2);
    assert_eq!(out.stats.relationships, 1);
}

#[test]
fn focus_follows_foreign_keys_to_the_depth() {
    let (mut p, mut ids) = project();
    let public = p.namespaces[0].id;
    let order = find(&p, "order").clone();
    let order_id = field(
        &mut ids,
        "order_id",
        LogicalType::Int { bits: IntBits::B64 },
    );
    let mut item = entity(&mut ids, public, "order_item", vec![order_id]);
    item.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "item_order_fkey".into(),
        name_generated: false,
        fields: vec![item.fields[0].id],
        target_entity: order.id,
        target_fields: vec![order.fields[0].id],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    p.entities.push(item);
    p.canonicalize();
    let names = |depth| {
        let view = View::Focus {
            entity: find(&p, "customer").id,
            depth,
        };
        let (_, root) = svg_of(&p, view, Detail::Columns);
        root.by_class("entity")
            .iter()
            .filter_map(|n| n.attr("data-name").map(str::to_owned))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(0), ["customer"]);
    assert_eq!(names(1), ["customer", "order"]);
    assert_eq!(names(2), ["customer", "order", "order_item"]);
}

#[test]
fn focus_on_an_unknown_entity_warns() {
    let (p, _) = project();
    let view = View::Focus {
        entity: Id::from_ulid(ulid::Ulid::from_parts(0, 12345)),
        depth: 1,
    };
    let (out, root) = svg_of(&p, view, Detail::Columns);
    assert!(out.warnings.iter().any(|w| w.rule_id == "DB-RND-003"));
    assert!(root.by_class("entity").is_empty());
}

#[test]
fn namespace_selection_limits_the_entities() {
    let (p, _) = project();
    let view = View::Erd {
        namespaces: Some(vec!["other".into()]),
    };
    let (out, _) = svg_of(&p, view, Detail::Columns);
    assert_eq!(out.stats.entities, 0);
}

#[test]
fn diff_marks_a_new_column_and_a_renamed_table() {
    let (old, _) = project();
    let mut new = old.clone();
    let mut ids = SeqIdGen::new();
    for _ in 0..500 {
        ids.next_id();
    }
    let order = new.entities.iter_mut().find(|e| e.name == "order").unwrap();
    order
        .fields
        .push(field(&mut ids, "note", LogicalType::Text { max_len: None }));
    let customer = new
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap();
    customer.name = "client".into();
    new.canonicalize();
    let changes = diff(&old, &new);
    let view = View::Diff {
        changes,
        old: Box::new(old),
    };
    let (out, root) = svg_of(&new, view, Detail::Columns);
    let client = root.find_class("entity", "data-name", "client");
    assert_eq!(client.attr("data-change"), Some("renamed"));
    assert!(client.texts().contains(&"RENAMED"));
    assert!(client.texts().contains(&"renamed from customer"));
    let order = root.find_class("entity", "data-name", "order");
    assert_eq!(order.attr("data-change"), None);
    let changed: Vec<_> = root
        .by_class("column")
        .into_iter()
        .filter(|c| c.attr("data-change").is_some())
        .collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].attr("data-change"), Some("added"));
    assert!(changed[0].texts().contains(&"note"));
    let desc = root.children.iter().find(|n| n.name == "desc").unwrap();
    assert!(
        desc.text.contains("order: column note added"),
        "{}",
        desc.text
    );
    assert!(
        desc.text.contains("renamed from customer to client"),
        "{}",
        desc.text
    );
    assert!(out.warnings.is_empty());
    assert_eq!(out.manifest.view, "diff");
}

#[test]
fn diff_draws_removed_objects_dashed() {
    let (old, _) = project();
    let mut new = old.clone();
    new.entities.retain(|e| e.name != "order");
    let changes = diff(&old, &new);
    let view = View::Diff {
        changes,
        old: Box::new(old),
    };
    let (out, root) = svg_of(&new, view, Detail::Columns);
    let order = root.find_class("entity", "data-name", "order");
    assert_eq!(order.attr("data-change"), Some("removed"));
    assert!(
        order
            .descendants()
            .iter()
            .any(|n| n.attr("stroke-dasharray").is_some())
    );
    // the foreign key of the removed table is drawn as removed relationship
    let rel = root.by_class("relationship");
    assert_eq!(rel.len(), 1);
    assert_eq!(rel[0].attr("data-change"), Some("removed"));
    assert_eq!(out.stats.entities, 2);
}

#[test]
fn the_same_input_gives_the_same_bytes_and_hashes() {
    let (p, _) = project();
    let a = render(&p, &RenderOptions::new(erd()));
    let b = render(&p, &RenderOptions::new(erd()));
    assert_eq!(a, b);
    assert_eq!(a.manifest.input_hash.len(), 64);
    assert_eq!(a.manifest.output_hash.len(), 64);
    assert_eq!(a.manifest.theme, "light");
    let mut o = RenderOptions::new(erd());
    o.theme = Theme::Dark;
    let c = render(&p, &o);
    assert_ne!(a.manifest.input_hash, c.manifest.input_hash);
    assert_ne!(a.manifest.output_hash, c.manifest.output_hash);
}

#[test]
fn hostile_names_are_escaped() {
    let (mut p, _) = project();
    p.entities[0].name = "x<script>&\"'".into();
    p.entities[0].fields[2].name = "n]]><b>".into();
    let (_, root) = svg_of(&p, erd(), Detail::Columns);
    assert!(
        root.by_class("entity")
            .iter()
            .any(|n| n.attr("data-name") == Some("x<script>&\"'"))
    );
}

#[test]
fn long_names_are_cut_with_a_warning() {
    let (mut p, _) = project();
    p.entities[1].fields[2].name =
        "an_extremely_long_column_name_that_cannot_possibly_fit_in_a_box".into();
    let (out, root) = svg_of(&p, erd(), Detail::Columns);
    assert!(out.warnings.iter().any(|w| w.rule_id == "DB-RND-001"));
    assert!(
        root.texts()
            .iter()
            .any(|t| t.starts_with("an_extremely") && t.ends_with('\u{2026}'))
    );
}
