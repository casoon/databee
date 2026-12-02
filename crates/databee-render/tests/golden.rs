#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_diff::diff;
use databee_model::*;
use databee_render::{Detail, Format, RenderOptions, Theme, View, render};
use fixture::*;

/// The fixture plus a 1:1 child with a space in its name and an optional 1:n child.
fn extended() -> Project {
    let (mut p, mut ids) = project();
    let public = p.namespaces[0].id;
    let customer = find(&p, "customer").clone();
    let order = find(&p, "order").clone();
    let int64 = LogicalType::Int { bits: IntBits::B64 };

    let profile_fields = vec![
        field(&mut ids, "customer_id", int64.clone()),
        field(&mut ids, "bio text", LogicalType::Text { max_len: None }),
    ];
    let mut profile = entity(&mut ids, public, "customer profile", profile_fields);
    profile.unique_keys.push(Key {
        id: ids.next_id(),
        name: Some("profile_customer_key".into()),
        name_generated: false,
        fields: vec![profile.fields[0].id],
        extensions: Extensions::default(),
    });
    profile.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "profile_customer_fkey".into(),
        name_generated: false,
        fields: vec![profile.fields[0].id],
        target_entity: customer.id,
        target_fields: vec![customer.fields[0].id],
        on_delete: RefAction::Cascade,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });

    let mut note_order = field(&mut ids, "order_id", int64);
    note_order.nullable = true;
    let mut note = entity(&mut ids, public, "order_note", vec![note_order]);
    note.foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "note_order_fkey".into(),
        name_generated: false,
        fields: vec![note.fields[0].id],
        target_entity: order.id,
        target_fields: vec![order.fields[0].id],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    p.entities.push(profile);
    p.entities.push(note);
    p.canonicalize();
    p
}

/// `p` with a column added to `order` and `customer` renamed.
fn changed(p: &Project) -> Project {
    let mut new = p.clone();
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
    new
}

fn golden(name: &str, project: &Project, mut opts: RenderOptions, theme: Theme) {
    opts.theme = theme;
    let out = render(project, &opts);
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_path("golden");
    settings.set_prepend_module_to_snapshot(false);
    settings.bind(|| {
        insta::assert_snapshot!(format!("{name}_{}", theme.name()), out.svg_or_html);
    });
}

#[test]
fn golden_views_in_light_and_dark() {
    let (base, _) = project();
    let ext = extended();
    let order = find(&ext, "order").id;
    let new = changed(&ext);
    let changes = diff(&ext, &new);
    for theme in [Theme::Light, Theme::Dark] {
        golden(
            "erd",
            &ext,
            RenderOptions::new(View::Erd { namespaces: None }),
            theme,
        );
        golden(
            "erd_base",
            &base,
            RenderOptions::new(View::Erd { namespaces: None }),
            theme,
        );
        let mut keys = RenderOptions::new(View::Erd { namespaces: None });
        keys.detail = Detail::Keys;
        golden("erd_keys", &ext, keys, theme);
        let mut full = RenderOptions::new(View::Erd { namespaces: None });
        full.detail = Detail::Full;
        golden("erd_full", &ext, full, theme);
        golden(
            "focus",
            &ext,
            RenderOptions::new(View::Focus {
                entity: order,
                depth: 1,
            }),
            theme,
        );
        golden("overview", &ext, RenderOptions::new(View::Overview), theme);
        golden(
            "diff",
            &new,
            RenderOptions::new(View::Diff {
                changes: changes.clone(),
                old: Box::new(ext.clone()),
            }),
            theme,
        );
    }
}

#[test]
fn golden_html_page() {
    let ext = extended();
    let mut opts = RenderOptions::new(View::Erd { namespaces: None });
    opts.format = Format::Html;
    golden("erd_page", &ext, opts.clone(), Theme::Light);
    golden("erd_page", &ext, opts, Theme::Print);
}
