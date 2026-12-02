#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use std::fs;

use databee_core::layout::{LAYOUT_PATH, prune_layout, read_layout, save_layout};
use databee_core::project::save;
use databee_viz::{Layout, Position};
use fixture::*;

fn layout_for(project: &databee_model::Project) -> Layout {
    let mut layout = Layout::default();
    for (i, e) in project.entities.iter().enumerate() {
        layout.entities.insert(
            e.id,
            Position {
                x: 100.0 * i as f64,
                y: 20.5,
            },
        );
    }
    layout
}

#[test]
fn layout_survives_field_changes_and_renames_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let (mut project, _) = project();
    save(dir.path(), &project).unwrap();
    assert!(
        save_layout(dir.path(), &layout_for(&project), &project)
            .unwrap()
            .is_empty()
    );
    let before = fs::read(dir.path().join(LAYOUT_PATH)).unwrap();

    // Field change.
    project
        .entities
        .iter_mut()
        .find(|e| e.name == "customer")
        .unwrap()
        .fields[2]
        .nullable = true;
    save(dir.path(), &project).unwrap();
    assert_eq!(fs::read(dir.path().join(LAYOUT_PATH)).unwrap(), before);

    // Rename of an entity and of a field.
    let order = project
        .entities
        .iter_mut()
        .find(|e| e.name == "order")
        .unwrap();
    order.name = "purchase".into();
    order.fields[3].name = "amount".into();
    save(dir.path(), &project).unwrap();
    assert!(prune_layout(dir.path()).unwrap().is_empty());
    assert_eq!(fs::read(dir.path().join(LAYOUT_PATH)).unwrap(), before);
}

#[test]
fn deleting_an_entity_removes_its_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (mut project, _) = project();
    save(dir.path(), &project).unwrap();
    let mut layout = layout_for(&project);
    let order_id = find(&project, "order").id;
    layout.groups.push(databee_viz::Group {
        id: "g1".into(),
        name: "Sales".into(),
        entities: project.entities.iter().map(|e| e.id).collect(),
    });
    save_layout(dir.path(), &layout, &project).unwrap();

    project.entities.retain(|e| e.id != order_id);
    save(dir.path(), &project).unwrap();
    let diagnostics = prune_layout(dir.path()).unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].rule_id, "DB-LAY-001");
    assert!(diagnostics[0].message.contains(&order_id.to_string()));

    let layout = read_layout(dir.path()).unwrap().unwrap();
    assert_eq!(layout.entities.len(), 1);
    assert!(!layout.entities.contains_key(&order_id));
    assert!(!layout.groups[0].entities.contains(&order_id));
}

#[test]
fn saving_prunes_unknown_ids_and_missing_layout_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let (project, mut ids) = project();
    save(dir.path(), &project).unwrap();
    assert!(read_layout(dir.path()).unwrap().is_none());
    let mut layout = layout_for(&project);
    let ghost = databee_model::IdGen::next_id(&mut ids);
    layout.entities.insert(ghost, Position { x: 1.0, y: 2.0 });
    let diagnostics = save_layout(dir.path(), &layout, &project).unwrap();
    assert_eq!(diagnostics.len(), 1);
    let saved = read_layout(dir.path()).unwrap().unwrap();
    assert!(!saved.entities.contains_key(&ghost));
}

#[test]
fn unreadable_layout_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("diagrams")).unwrap();
    fs::write(dir.path().join(LAYOUT_PATH), "{ nope").unwrap();
    assert!(read_layout(dir.path()).is_err());
}

#[test]
fn auto_layout_prefers_the_saved_positions_and_set_positions_keeps_groups() {
    use databee_core::layout::{auto_layout, set_positions};
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = project();
    save(dir.path(), &project).unwrap();
    let auto = auto_layout(dir.path()).unwrap();
    assert_eq!(auto.len(), project.entities.len());
    assert!(auto.iter().all(|b| b.w > 0 && b.h > 0));

    let id = project.entities[0].id;
    let mut positions = std::collections::BTreeMap::new();
    positions.insert(id, Position { x: 640.0, y: 320.0 });
    assert!(set_positions(dir.path(), &positions).unwrap().is_empty());
    let moved = auto_layout(dir.path()).unwrap();
    let b = moved.iter().find(|b| b.id == id).unwrap();
    assert_eq!((b.x, b.y), (640, 320));
    assert_eq!(
        read_layout(dir.path()).unwrap().unwrap().entities[&id],
        Position { x: 640.0, y: 320.0 }
    );
}
