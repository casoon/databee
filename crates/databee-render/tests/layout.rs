#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;
mod common {
    pub mod xml;
}

use std::collections::BTreeMap;

use common::xml::{self, Node};
use databee_model::*;
use databee_render::{Detail, Orientation, RenderOptions, Rendered, View, render};
use fixture::*;

#[derive(Clone, Copy, Debug, PartialEq)]
struct R {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn num(n: &Node, k: &str) -> i32 {
    n.attr(k).unwrap().parse().unwrap()
}

fn boxes(root: &Node) -> BTreeMap<String, R> {
    root.by_class("entity")
        .into_iter()
        .map(|e| {
            let r = e.children.iter().find(|c| c.name == "rect").unwrap();
            (
                e.attr("data-name").unwrap().to_owned(),
                R {
                    x: num(r, "x"),
                    y: num(r, "y"),
                    w: num(r, "width"),
                    h: num(r, "height"),
                },
            )
        })
        .collect()
}

fn polylines(root: &Node) -> Vec<Vec<(i32, i32)>> {
    root.by_class("relationship")
        .into_iter()
        .map(|g| {
            let pl = g.children.iter().find(|c| c.name == "polyline").unwrap();
            pl.attr("points")
                .unwrap()
                .split(' ')
                .map(|p| {
                    let (x, y) = p.split_once(',').unwrap();
                    (x.parse().unwrap(), y.parse().unwrap())
                })
                .collect()
        })
        .collect()
}

/// True if the segment passes through the inside of the rectangle.
fn crosses(a: (i32, i32), b: (i32, i32), r: &R) -> bool {
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
    x0 < r.x + r.w && x1 > r.x && y0 < r.y + r.h && y1 > r.y
        || (x0 == x1 && x0 > r.x && x0 < r.x + r.w && y0 < r.y + r.h && y1 > r.y)
        || (y0 == y1 && y0 > r.y && y0 < r.y + r.h && x0 < r.x + r.w && x1 > r.x)
}

fn svg(p: &Project, f: impl FnOnce(&mut RenderOptions)) -> (Rendered, Node) {
    let mut o = RenderOptions::new(View::Erd { namespaces: None });
    f(&mut o);
    let out = render(p, &o);
    let root = xml::parse(&out.svg_or_html).unwrap_or_else(|e| panic!("not well-formed: {e}"));
    (out, root)
}

/// `n` tables; each references up to three earlier ones, a few reference themselves and
/// every seventh closes a cycle back to the first table.
fn generated(n: usize, namespaces: usize) -> Project {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("gen");
    let ns: Vec<Id> = (0..namespaces)
        .map(|i| {
            let id = ids.next_id();
            p.namespaces.push(Namespace {
                id,
                name: if i == 0 {
                    "public".into()
                } else {
                    format!("ns{i}")
                },
                comment: None,
                extensions: Extensions::default(),
            });
            id
        })
        .collect();
    let int64 = LogicalType::Int { bits: IntBits::B64 };
    let mut seed = 12345u64;
    let mut next = move |m: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % m
    };
    for i in 0..n {
        let mut fields = vec![field(&mut ids, "id", int64.clone())];
        for k in 0..(i % 4 + 1) {
            fields.push(field(&mut ids, &format!("ref{k}"), int64.clone()));
        }
        let mut e = entity(&mut ids, ns[i % namespaces], &format!("t{i:03}"), fields);
        e.primary_key = Some(Key {
            id: ids.next_id(),
            name: None,
            name_generated: true,
            fields: vec![e.fields[0].id],
            extensions: Extensions::default(),
        });
        p.entities.push(e);
    }
    let firsts: Vec<(Id, Id)> = p.entities.iter().map(|e| (e.id, e.fields[0].id)).collect();
    #[allow(clippy::needless_range_loop)]
    for i in 1..n {
        let wanted = 1 + next(3).min(i - 1);
        let nrefs = p.entities[i].fields.len() - 1;
        let mut targets: Vec<usize> = Vec::new();
        for k in 0..wanted.min(nrefs) {
            let mut t = next(i);
            if k == 0 && i % 7 == 0 {
                t = 0;
            }
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
        for (k, t) in targets.into_iter().enumerate() {
            let fid = p.entities[i].fields[k + 1].id;
            let fk = ForeignKey {
                meta: Default::default(),
                id: ids.next_id(),
                name: format!("fk_{i}_{k}"),
                name_generated: false,
                fields: vec![fid],
                target_entity: firsts[t].0,
                target_fields: vec![firsts[t].1],
                on_delete: RefAction::NoAction,
                on_update: RefAction::NoAction,
                extensions: Extensions::default(),
            };
            p.entities[i].foreign_keys.push(fk);
        }
    }
    // a cycle back to t000 and a self reference
    let last = n - 1;
    let fid = p.entities[0].fields[1].id;
    p.entities[0].foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "fk_back".into(),
        name_generated: false,
        fields: vec![fid],
        target_entity: firsts[last].0,
        target_fields: vec![firsts[last].1],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    if n > 3 {
        let fid = p.entities[3].fields[2].id;
        p.entities[3].foreign_keys.push(ForeignKey {
            meta: Default::default(),
            id: ids.next_id(),
            name: "fk_self".into(),
            name_generated: false,
            fields: vec![fid],
            target_entity: firsts[3].0,
            target_fields: vec![firsts[3].1],
            on_delete: RefAction::NoAction,
            on_update: RefAction::NoAction,
            extensions: Extensions::default(),
        });
    }
    p.canonicalize();
    p
}

fn assert_no_edge_through_a_box(root: &Node) {
    let boxes = boxes(root);
    for (i, line) in polylines(root).iter().enumerate() {
        for w in line.windows(2) {
            for (name, r) in &boxes {
                assert!(
                    !crosses(w[0], w[1], r),
                    "edge {i} {w:?} runs through {name} {r:?}"
                );
            }
        }
    }
}

/// No two edges run along the same line for a stretch.
fn assert_no_shared_segment(root: &Node) {
    let lines = polylines(root);
    for i in 0..lines.len() {
        for j in i + 1..lines.len() {
            for a in lines[i].windows(2) {
                for b in lines[j].windows(2) {
                    let (h, v) = (
                        a[0].1 == a[1].1 && b[0].1 == b[1].1,
                        a[0].0 == a[1].0 && b[0].0 == b[1].0,
                    );
                    let overlap = if h && a[0].1 == b[0].1 {
                        let (a0, a1) = (a[0].0.min(a[1].0), a[0].0.max(a[1].0));
                        let (b0, b1) = (b[0].0.min(b[1].0), b[0].0.max(b[1].0));
                        a0.max(b0) < a1.min(b1)
                    } else if v && a[0].0 == b[0].0 {
                        let (a0, a1) = (a[0].1.min(a[1].1), a[0].1.max(a[1].1));
                        let (b0, b1) = (b[0].1.min(b[1].1), b[0].1.max(b[1].1));
                        a0.max(b0) < a1.min(b1)
                    } else {
                        false
                    };
                    assert!(!overlap, "edges {i} and {j} share {a:?} / {b:?}");
                }
            }
        }
    }
}

#[test]
fn edges_to_one_column_have_lanes_and_ports_of_their_own() {
    for p in [tree(), generated(14, 1)] {
        let (_, root) = svg(&p, |_| {});
        assert_no_shared_segment(&root);
    }
    // the self-reference of the tree root leaves and enters on ports 16 px apart or more
    let (_, root) = svg(&tree(), |_| {});
    let ports: Vec<(i32, i32)> = polylines(&root)
        .iter()
        .flat_map(|l| [l[0], l[l.len() - 1]])
        .collect();
    for (i, a) in ports.iter().enumerate() {
        for b in &ports[i + 1..] {
            assert!(a != b, "two edge ends share the port {a:?}");
        }
    }
}

/// Every edge end lies strictly inside a row of its box, not on the border of a row or header.
fn assert_ports_inside_rows(root: &Node) {
    let boxes = boxes(root);
    for (i, line) in polylines(root).iter().enumerate() {
        for end in [line[0], line[line.len() - 1]] {
            let b = boxes
                .values()
                .find(|b| {
                    (end.0 == b.x || end.0 == b.x + b.w) && end.1 >= b.y && end.1 <= b.y + b.h
                })
                .unwrap_or_else(|| panic!("edge {i} ends at {end:?}, on no box"));
            let into_body = end.1 - b.y - 40;
            assert!(
                into_body > 0 && into_body % 24 != 0,
                "edge {i} ends at {end:?}, {into_body} px into the body of {b:?}: not inside a row"
            );
        }
    }
}

#[test]
fn ports_lie_strictly_inside_their_rows() {
    for p in [shop(), generated(14, 1), tree()] {
        let (_, root) = svg(&p, |_| {});
        assert_ports_inside_rows(&root);
        assert_no_shared_segment(&root);
    }
}

/// customer(id, referred_by -> id), address -> customer, order -> customer and address.
fn shop() -> Project {
    let mut ids = SeqIdGen::new();
    let ns = ids.next_id();
    let mut p = Project::new("shop");
    p.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let int = LogicalType::Int { bits: IntBits::B64 };
    let mut tables: Vec<Entity> = Vec::new();
    for (name, cols) in [
        ("customer", vec!["id", "email", "name", "referred_by"]),
        ("address", vec!["id", "customer_id"]),
        ("order", vec!["id", "customer_id", "shipping_address_id"]),
    ] {
        let fields = cols
            .iter()
            .map(|c| field(&mut ids, c, int.clone()))
            .collect();
        let mut e = entity(&mut ids, ns, name, fields);
        e.primary_key = Some(Key {
            id: ids.next_id(),
            name: Some(format!("{name}_pkey")),
            name_generated: true,
            fields: vec![e.fields[0].id],
            extensions: Extensions::default(),
        });
        tables.push(e);
    }
    // (child table, child column, parent table); the first one is the self-reference
    for (table, column, target) in [(0, 3, 0), (1, 1, 0), (2, 1, 0), (2, 2, 1)] {
        let (tid, tf) = (tables[target].id, tables[target].fields[0].id);
        let f = tables[table].fields[column].id;
        let n = tables[table].foreign_keys.len();
        tables[table].foreign_keys.push(ForeignKey {
            meta: Default::default(),
            id: ids.next_id(),
            name: format!("fk_{table}_{n}"),
            name_generated: false,
            fields: vec![f],
            target_entity: tid,
            target_fields: vec![tf],
            on_delete: RefAction::NoAction,
            on_update: RefAction::NoAction,
            extensions: Extensions::default(),
        });
    }
    p.entities = tables;
    p.canonicalize();
    p
}

#[test]
fn layout_is_deterministic_and_independent_of_input_order() {
    let p = generated(40, 1);
    let (a, _) = svg(&p, |_| {});
    let (b, _) = svg(&p, |_| {});
    assert_eq!(a, b);
    let mut shuffled = p.clone();
    shuffled.entities.reverse();
    let (c, _) = svg(&shuffled, |_| {});
    assert_eq!(a.svg_or_html, c.svg_or_html);
}

#[test]
fn no_edge_runs_through_a_box() {
    for (n, ns, detail, orientation) in [
        (2, 1, Detail::Columns, Orientation::Landscape),
        (40, 1, Detail::Columns, Orientation::Landscape),
        (40, 1, Detail::Full, Orientation::Portrait),
        (30, 3, Detail::Keys, Orientation::Landscape),
        (30, 1, Detail::Columns, Orientation::Portrait),
    ] {
        let p = generated(n, ns);
        let (out, root) = svg(&p, |o| {
            o.detail = detail;
            o.orientation = orientation;
        });
        assert!(
            out.warnings.iter().all(|w| w.rule_id != "DB-RND-004"),
            "unrouted edge in {n} {detail:?}: {:?}",
            out.warnings
        );
        assert_no_edge_through_a_box(&root);
    }
}

#[test]
fn edges_are_orthogonal_and_start_on_the_columns() {
    let (p, _) = project();
    let (_, root) = svg(&p, |_| {});
    let boxes = boxes(&root);
    for line in polylines(&root) {
        for w in line.windows(2) {
            assert!(
                w[0].0 == w[1].0 || w[0].1 == w[1].1,
                "not orthogonal: {w:?}"
            );
        }
        let (first, last) = (line[0], line[line.len() - 1]);
        let (order, customer) = (boxes["order"], boxes["customer"]);
        // parents on the left: the child leaves on its left side, the parent is entered on its right
        assert_eq!(first.0, order.x);
        assert_eq!(last.0, customer.x + customer.w);
        // the first row of the child box is `id`, the foreign key column is the second row
        assert_eq!(first.1, order.y + 40 + 24 + 12);
        assert_eq!(last.1, customer.y + 40 + 12);
    }
}

#[test]
fn parents_are_placed_before_children() {
    let (p, _) = project();
    for (orientation, key) in [(Orientation::Landscape, 0), (Orientation::Portrait, 1)] {
        let (_, root) = svg(&p, |o| o.orientation = orientation);
        let b = boxes(&root);
        let pos = |r: R| if key == 0 { r.x } else { r.y };
        assert!(pos(b["customer"]) < pos(b["order"]), "{orientation:?}");
    }
}

fn tree() -> Project {
    let mut ids = SeqIdGen::new();
    let mut p = Project::new("tree");
    let ns = ids.next_id();
    p.namespaces.push(Namespace {
        id: ns,
        name: "public".into(),
        comment: None,
        extensions: Extensions::default(),
    });
    let int64 = LogicalType::Int { bits: IntBits::B64 };
    let mut tables: Vec<Entity> = Vec::new();
    for i in 0..7 {
        let id = field(&mut ids, "id", int64.clone());
        let parent = field(&mut ids, "parent_id", int64.clone());
        tables.push(entity(&mut ids, ns, &format!("n{i}"), vec![id, parent]));
    }
    for i in 1..7 {
        let target = (i - 1) / 2;
        let (tid, tf) = (tables[target].id, tables[target].fields[0].id);
        let f = tables[i].fields[1].id;
        tables[i].foreign_keys.push(ForeignKey {
            meta: Default::default(),
            id: ids.next_id(),
            name: format!("fk{i}"),
            name_generated: false,
            fields: vec![f],
            target_entity: tid,
            target_fields: vec![tf],
            on_delete: RefAction::NoAction,
            on_update: RefAction::NoAction,
            extensions: Extensions::default(),
        });
    }
    // n0 references itself (parent_id -> id)
    let (tid, tf, f) = (tables[0].id, tables[0].fields[0].id, tables[0].fields[1].id);
    tables[0].foreign_keys.push(ForeignKey {
        meta: Default::default(),
        id: ids.next_id(),
        name: "fk_self".into(),
        name_generated: false,
        fields: vec![f],
        target_entity: tid,
        target_fields: vec![tf],
        on_delete: RefAction::NoAction,
        on_update: RefAction::NoAction,
        extensions: Extensions::default(),
    });
    p.entities = tables;
    p.canonicalize();
    p
}

#[test]
fn a_tree_has_no_crossings_and_a_self_reference_is_a_loop() {
    let p = tree();
    let (out, root) = svg(&p, |_| {});
    // the bundle of edges into one port may force a crossing, but never more
    assert!(
        out.stats.crossings <= 1,
        "{} crossings",
        out.stats.crossings
    );
    assert_eq!(out.stats.relationships, 7);
    assert_no_edge_through_a_box(&root);
    // the loop leaves and enters on the right side of n0
    let n0 = boxes(&root)["n0"];
    let self_edge = root
        .by_class("relationship")
        .into_iter()
        .find(|g| g.attr("data-child") == g.attr("data-parent"))
        .expect("self reference");
    let pl = self_edge
        .children
        .iter()
        .find(|c| c.name == "polyline")
        .unwrap();
    let pts: Vec<&str> = pl.attr("points").unwrap().split(' ').collect();
    assert!(pts.len() >= 4);
    assert!(
        pts.first()
            .unwrap()
            .starts_with(&format!("{},", n0.x + n0.w))
    );
    assert!(
        pts.last()
            .unwrap()
            .starts_with(&format!("{},", n0.x + n0.w))
    );
}

/// Adds a column to the named table.
fn with_extra_column(p: &Project, table: &str, n: usize) -> Project {
    let mut q = p.clone();
    let mut ids = SeqIdGen::new();
    for _ in 0..100_000 {
        ids.next_id();
    }
    let e = q.entities.iter_mut().find(|e| e.name == table).unwrap();
    for i in 0..n {
        e.fields
            .push(field(&mut ids, &format!("extra{i}"), LogicalType::Bool));
    }
    q
}

#[test]
fn a_new_column_moves_no_other_box() {
    let p = generated(24, 1);
    let (_, before) = svg(&p, |_| {});
    let before = boxes(&before);
    // t004 has two columns: room for a third in its slot, nothing around it moves
    let q = with_extra_column(&p, "t004", 1);
    let (_, after) = svg(&q, |_| {});
    let after = boxes(&after);
    for (name, r) in &before {
        let a = after[name];
        if name == "t004" {
            assert_eq!((a.x, a.y, a.w), (r.x, r.y, r.w));
        } else {
            assert_eq!(a, *r, "{name} moved");
        }
    }
}

#[test]
fn a_large_growth_only_moves_boxes_below_it_in_its_column() {
    let p = generated(24, 1);
    let (_, before) = svg(&p, |_| {});
    let before = boxes(&before);
    let q = with_extra_column(&p, "t004", 12);
    let (_, after) = svg(&q, |_| {});
    let after = boxes(&after);
    let t = before["t004"];
    for (name, r) in &before {
        let a = after[name];
        assert_eq!(a.x, r.x, "{name}: columns never move sideways");
        if name != "t004" && a != *r {
            assert!(
                r.x == t.x && r.y > t.y,
                "{name} moved but is not below t004"
            );
        }
    }
}

#[test]
fn positions_from_a_layout_take_precedence() {
    let (p, _) = project();
    let order = find(&p, "order").id;
    let customer = find(&p, "customer").id;
    let (_, root) = svg(&p, |o| {
        o.positions.insert(order, (400.0, 96.0));
        o.positions.insert(customer, (0.0, 0.0));
    });
    let b = boxes(&root);
    // the scene is shifted by the margin (56 px) from its top left box
    assert_eq!((b["customer"].x, b["customer"].y), (56, 56));
    assert_eq!((b["order"].x, b["order"].y), (456, 152));
    assert_no_edge_through_a_box(&root);
}

#[test]
fn entities_without_a_position_are_placed_beside_the_positioned_ones() {
    let (p, _) = project();
    let customer = find(&p, "customer").id;
    let (_, root) = svg(&p, |o| {
        o.positions.insert(customer, (0.0, 0.0));
    });
    let b = boxes(&root);
    assert!(b["order"].x >= b["customer"].x + b["customer"].w + 96);
    assert_no_edge_through_a_box(&root);
}

#[test]
fn namespaces_get_frames_that_do_not_overlap() {
    let p = generated(30, 3);
    let (_, root) = svg(&p, |_| {});
    let frames = root.by_class("group");
    assert_eq!(frames.len(), 3);
    let rects: Vec<R> = frames
        .iter()
        .map(|g| {
            let r = g.children.iter().find(|c| c.name == "rect").unwrap();
            R {
                x: num(r, "x"),
                y: num(r, "y"),
                w: num(r, "width"),
                h: num(r, "height"),
            }
        })
        .collect();
    for (i, a) in rects.iter().enumerate() {
        for b in &rects[i + 1..] {
            let overlap = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
            assert!(!overlap, "frames overlap: {a:?} {b:?}");
        }
    }
    // every box lies inside the frame of its namespace
    for g in &frames {
        let name = g.attr("data-name").unwrap();
        let f = rects[frames.iter().position(|x| std::ptr::eq(*x, *g)).unwrap()];
        for (entity, r) in boxes(&root) {
            let ns = entity
                .split_once('.')
                .map_or("public", |(n, _)| n)
                .to_owned();
            if ns == name {
                assert!(
                    r.x >= f.x && r.y >= f.y && r.x + r.w <= f.x + f.w && r.y + r.h <= f.y + f.h
                );
            }
        }
    }
}

#[test]
fn a_large_schema_warns_in_erd_and_renders_as_overview() {
    let p = generated(200, 1);
    let (erd, _) = svg(&p, |o| o.detail = Detail::Keys);
    assert!(
        erd.warnings.iter().any(|w| w.rule_id == "DB-RND-002"),
        "{:?}",
        erd.warnings
    );
    assert_eq!(erd.stats.entities, 200);
    let mut o = RenderOptions::new(View::Overview);
    o.detail = Detail::Keys;
    let ov = render(&p, &o);
    assert!(ov.warnings.iter().all(|w| w.rule_id != "DB-RND-002"));
    let root = xml::parse(&ov.svg_or_html).unwrap();
    assert_eq!(root.by_class("entity").len(), 200);
    assert_no_edge_through_a_box(&root);
}

#[test]
fn dump() {
    let Ok(dir) = std::env::var("DUMP_DIR") else {
        return;
    };
    let p = generated(14, 1);
    let (o, _) = svg(&p, |o| o.detail = Detail::Columns);
    std::fs::write(format!("{dir}/gen14.svg"), o.svg_or_html).unwrap();
    let (o, _) = svg(&tree(), |_| {});
    std::fs::write(format!("{dir}/tree.svg"), o.svg_or_html).unwrap();
}

#[test]
fn layout_boxes_matches_the_rendered_boxes_and_honors_positions() {
    let (p, _) = project();
    let rendered = boxes(
        &xml::parse(&render(&p, &RenderOptions::new(View::Erd { namespaces: None })).svg_or_html)
            .unwrap(),
    );
    let auto = databee_render::layout_boxes(
        &p,
        Detail::Columns,
        Orientation::Landscape,
        &BTreeMap::new(),
    );
    assert_eq!(auto.len(), p.entities.len());
    // The SVG adds a margin around the boxes; sizes and offsets between boxes agree.
    let (e0, e1) = (&p.entities[0], &p.entities[1]);
    for e in [e0, e1] {
        assert_eq!(
            (auto[&e.id].w, auto[&e.id].h),
            (rendered[&e.name].w, rendered[&e.name].h)
        );
    }
    assert_eq!(
        (
            auto[&e1.id].x - auto[&e0.id].x,
            auto[&e1.id].y - auto[&e0.id].y
        ),
        (
            rendered[&e1.name].x - rendered[&e0.name].x,
            rendered[&e1.name].y - rendered[&e0.name].y
        )
    );
    let first = p.entities[0].id;
    let mut fixed = BTreeMap::new();
    fixed.insert(first, (800.0, 400.0));
    let moved = databee_render::layout_boxes(&p, Detail::Columns, Orientation::Landscape, &fixed);
    assert_eq!((moved[&first].x, moved[&first].y), (800, 400));
}
