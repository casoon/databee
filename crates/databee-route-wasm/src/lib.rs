//! WebAssembly binding of `databee_render::route_edges`: JSON in, JSON out.
//!
//! Input: `{"boxes": [{"x","y","w","h"}], "edges": [{"child","parent","child_y","parent_y",
//! "child_span","parent_span"}]}`. Output: `[{"points": [[x, y], ...], "ok": bool}]`, one per
//! edge. See `route_edges` for what the coordinates have to satisfy.

use databee_render::{RouteBox, RouteEdge, route_edges};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

#[derive(Deserialize)]
struct Box_ {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Deserialize)]
struct Edge {
    child: usize,
    parent: usize,
    child_y: i32,
    parent_y: i32,
    child_span: i32,
    parent_span: i32,
}

#[derive(Deserialize)]
struct Input {
    boxes: Vec<Box_>,
    edges: Vec<Edge>,
}

#[derive(Serialize)]
struct Line {
    points: Vec<(i32, i32)>,
    ok: bool,
}

/// Routes the edges of a JSON request; the error is the text of the failed parse or check.
pub fn route_json(input: &str) -> Result<String, String> {
    let input: Input = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let n = input.boxes.len();
    if let Some(e) = input.edges.iter().find(|e| e.child >= n || e.parent >= n) {
        return Err(format!(
            "edge {} -> {} names a box outside 0..{n}",
            e.child, e.parent
        ));
    }
    let boxes: Vec<RouteBox> = input
        .boxes
        .iter()
        .map(|b| RouteBox {
            x: b.x,
            y: b.y,
            w: b.w,
            h: b.h,
        })
        .collect();
    let edges: Vec<RouteEdge> = input
        .edges
        .iter()
        .map(|e| RouteEdge {
            child: e.child,
            parent: e.parent,
            child_y: e.child_y,
            parent_y: e.parent_y,
            child_span: e.child_span,
            parent_span: e.parent_span,
        })
        .collect();
    let lines: Vec<Line> = route_edges(&boxes, &edges)
        .into_iter()
        .map(|l| Line {
            points: l.points,
            ok: l.ok,
        })
        .collect();
    serde_json::to_string(&lines).map_err(|e| e.to_string())
}

/// Routes the edges of a JSON request (see the crate docs); throws on malformed input.
#[wasm_bindgen]
pub fn route(input: &str) -> Result<String, JsError> {
    route_json(input).map_err(|e| JsError::new(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: &str = r#"{
        "boxes": [{"x":0,"y":0,"w":304,"h":128},{"x":480,"y":0,"w":304,"h":128}],
        "edges": [{"child":0,"parent":1,"child_y":52,"parent_y":76,"child_span":24,"parent_span":24}]
    }"#;

    #[test]
    fn routes_between_two_boxes() {
        let out: serde_json::Value = serde_json::from_str(&route_json(REQUEST).unwrap()).unwrap();
        assert_eq!(out[0]["ok"], true);
        let pts = out[0]["points"].as_array().unwrap();
        assert_eq!(pts[0], serde_json::json!([304, 52]));
        assert_eq!(pts[pts.len() - 1], serde_json::json!([480, 76]));
    }

    #[test]
    fn rejects_malformed_and_out_of_range_input() {
        assert!(route_json("{").is_err());
        let bad = REQUEST.replace("\"parent\":1", "\"parent\":2");
        assert!(route_json(&bad).unwrap_err().contains("outside"));
    }
}
