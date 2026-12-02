//! Placement of boxes (layered, Sugiyama style) and orthogonal routing of edges.
//!
//! Everything is integer arithmetic on a grid and every tie is broken by index, so the same
//! diagram always gets the same geometry. Boxes sit on multiples of 8 px; edges run on grid
//! lines 4 px off those, 8 px apart.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use databee_model::Id;

use crate::diagram::Diagram;
use crate::geom::{HEADER, Rect, box_height, box_width, port_y, row_height, slot_height};
use crate::{Detail, Orientation};

/// Gap between layers (room for edge tracks), between wrapped sub-columns, and between boxes.
const LAYER_GAP: i32 = 112;
const SUB_GAP: i32 = 56;
const STACK_GAP_LANDSCAPE: i32 = 40;
const STACK_GAP_PORTRAIT: i32 = 56;
const BAND_GAP: i32 = 96;
/// Boxes of one layer and group per column (landscape) or row (portrait).
const CHUNK_LANDSCAPE: usize = 12;
const CHUNK_PORTRAIT: usize = 6;
const FRAME_SIDE: i32 = 16;
const FRAME_TOP: i32 = 32;
const FRAME_BOTTOM: i32 = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub group: usize,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub(crate) struct Placement {
    pub boxes: Vec<Rect>,
    pub frames: Vec<Frame>,
}

#[derive(Clone, Debug)]
pub(crate) struct Routed {
    pub points: Vec<(i32, i32)>,
    /// False if no way around the boxes was found and the edge is drawn straight.
    pub ok: bool,
}

pub(crate) struct Params<'a> {
    pub detail: Detail,
    pub orientation: Orientation,
    pub positions: &'a BTreeMap<Id, (f64, f64)>,
}

fn snap(v: f64) -> i32 {
    if v.is_finite() {
        ((v / 8.0).round() as i32).clamp(-1_000_000, 1_000_000) * 8
    } else {
        0
    }
}

pub(crate) fn place(d: &Diagram, p: &Params) -> Placement {
    let w = box_width(p.detail, d.overview);
    let mut boxes: Vec<Option<Rect>> = vec![None; d.nodes.len()];
    for (i, n) in d.nodes.iter().enumerate() {
        if let Some(&(x, y)) = p.positions.get(&n.id) {
            boxes[i] = Some(Rect {
                x: snap(x),
                y: snap(y),
                w,
                h: box_height(n, p.detail, d.overview),
            });
        }
    }
    let auto: Vec<usize> = (0..d.nodes.len()).filter(|i| boxes[*i].is_none()).collect();
    let fixed: Vec<Rect> = boxes.iter().flatten().copied().collect();
    // Entities without a position go next to the positioned ones.
    let (ox, oy) = if fixed.is_empty() {
        (0, 0)
    } else {
        match p.orientation {
            Orientation::Landscape => (
                fixed.iter().map(Rect::right).max().unwrap_or(0) + LAYER_GAP,
                fixed.iter().map(|r| r.y).min().unwrap_or(0),
            ),
            Orientation::Portrait => (
                fixed.iter().map(|r| r.x).min().unwrap_or(0),
                fixed.iter().map(Rect::bottom).max().unwrap_or(0) + LAYER_GAP,
            ),
        }
    };
    for (i, x, y) in layered(d, &auto, p) {
        boxes[i] = Some(Rect {
            x: x + ox,
            y: y + oy,
            w,
            h: box_height(&d.nodes[i], p.detail, d.overview),
        });
    }
    let boxes: Vec<Rect> = boxes
        .into_iter()
        .map(|b| b.expect("every box is placed"))
        .collect();

    let mut frames = Vec::new();
    if d.groups.len() >= 2 {
        for g in 0..d.groups.len() {
            let members: Vec<&Rect> = d
                .nodes
                .iter()
                .zip(&boxes)
                .filter(|(n, _)| n.group == g)
                .map(|(_, r)| r)
                .collect();
            if members.is_empty() {
                continue;
            }
            let x0 = members.iter().map(|r| r.x).min().unwrap_or(0);
            let y0 = members.iter().map(|r| r.y).min().unwrap_or(0);
            let x1 = members.iter().map(|r| r.right()).max().unwrap_or(0);
            let y1 = members.iter().map(|r| r.bottom()).max().unwrap_or(0);
            frames.push(Frame {
                group: g,
                rect: Rect {
                    x: x0 - FRAME_SIDE,
                    y: y0 - FRAME_TOP,
                    w: x1 - x0 + 2 * FRAME_SIDE,
                    h: y1 - y0 + FRAME_TOP + FRAME_BOTTOM,
                },
            });
        }
    }
    Placement { boxes, frames }
}

// ---------------------------------------------------------------------------------------------
// Layering

/// Layers, ordered within each layer; real vertices come first, dummies for long edges follow.
struct Layered {
    layers: Vec<Vec<usize>>,
}

fn layered(d: &Diagram, auto: &[usize], p: &Params) -> Vec<(usize, i32, i32)> {
    let m = auto.len();
    if m == 0 {
        return Vec::new();
    }
    let local: BTreeMap<usize, usize> = auto.iter().enumerate().map(|(l, g)| (*g, l)).collect();
    // Foreign keys as (child, parent) pairs; self references do not take part.
    let mut fks: BTreeSet<(usize, usize)> = BTreeSet::new();
    for e in &d.edges {
        if let (Some(&c), Some(&pa)) = (local.get(&e.child), local.get(&e.parent))
            && c != pa
        {
            fks.insert((c, pa));
        }
    }
    let dag = break_cycles(m, &fks);
    let layer_of = assign_layers(m, &dag);
    let group: Vec<usize> = auto.iter().map(|i| d.nodes[*i].group).collect();
    let lay = order_layers(m, &dag, &layer_of, &group);

    // Cells: one stack per layer, group and wrapped sub-column.
    let landscape = p.orientation == Orientation::Landscape;
    let chunk = if landscape {
        CHUNK_LANDSCAPE
    } else {
        CHUNK_PORTRAIT
    };
    let w = box_width(p.detail, d.overview);
    let cross_of = |v: usize| {
        if landscape {
            slot_height(&d.nodes[auto[v]], p.detail, d.overview)
        } else {
            w
        }
    };
    let main_of = |v: usize| {
        if landscape {
            w
        } else {
            slot_height(&d.nodes[auto[v]], p.detail, d.overview)
        }
    };
    let stack_gap = if landscape {
        STACK_GAP_LANDSCAPE
    } else {
        STACK_GAP_PORTRAIT
    };
    let group_count = d.groups.len().max(1);

    // cells[layer][sub][group] = vertices in order
    let mut cells: Vec<Vec<Vec<Vec<usize>>>> = Vec::new();
    for layer in &lay.layers {
        let mut per_group: Vec<Vec<usize>> = vec![Vec::new(); group_count];
        for &v in layer.iter().filter(|v| **v < m) {
            per_group[group[v]].push(v);
        }
        let subs = per_group
            .iter()
            .map(|g| g.len().div_ceil(chunk))
            .max()
            .unwrap_or(0);
        let mut sub_cells = vec![vec![Vec::new(); group_count]; subs];
        for (g, vs) in per_group.iter().enumerate() {
            for (k, c) in vs.chunks(chunk).enumerate() {
                sub_cells[k][g] = c.to_vec();
            }
        }
        cells.push(sub_cells);
    }
    // Band extent per group along the cross axis.
    let mut band = vec![0i32; group_count];
    for sub in cells.iter().flatten() {
        for (g, vs) in sub.iter().enumerate() {
            let len: i32 = vs.iter().map(|v| cross_of(*v)).sum::<i32>()
                + stack_gap * vs.len().saturating_sub(1) as i32;
            band[g] = band[g].max(len);
        }
    }
    let mut band_start = vec![0i32; group_count];
    let mut cursor = 0;
    for g in 0..group_count {
        band_start[g] = cursor;
        if band[g] > 0 {
            cursor += band[g] + BAND_GAP;
        }
    }
    let mut out = Vec::new();
    let mut main = 0;
    for sub in &cells {
        for (k, per_group) in sub.iter().enumerate() {
            let extent = per_group
                .iter()
                .flatten()
                .map(|v| main_of(*v))
                .max()
                .unwrap_or(0);
            for (g, vs) in per_group.iter().enumerate() {
                let mut cross = band_start[g];
                for &v in vs {
                    let (x, y) = if landscape {
                        (main, cross)
                    } else {
                        (cross, main)
                    };
                    out.push((auto[v], x, y));
                    cross += cross_of(v) + stack_gap;
                }
            }
            main += extent
                + if k + 1 == sub.len() {
                    LAYER_GAP
                } else {
                    SUB_GAP
                };
        }
    }
    out
}

/// Foreign keys (child, parent) as acyclic edges `(upper, lower)` with the parent above: edges
/// that close a cycle in a depth first search are turned around.
fn break_cycles(m: usize, fks: &BTreeSet<(usize, usize)>) -> BTreeSet<(usize, usize)> {
    let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); m];
    for &(c, p) in fks {
        out_edges[c].push(p);
    }
    let mut state = vec![0u8; m];
    let mut back: BTreeSet<(usize, usize)> = BTreeSet::new();
    for s in 0..m {
        if state[s] != 0 {
            continue;
        }
        state[s] = 1;
        let mut stack = vec![(s, 0usize)];
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            if let Some(&u) = out_edges[v].get(*next) {
                *next += 1;
                match state[u] {
                    0 => {
                        state[u] = 1;
                        stack.push((u, 0));
                    }
                    1 => {
                        back.insert((v, u));
                    }
                    _ => {}
                }
            } else {
                state[v] = 2;
                stack.pop();
            }
        }
    }
    fks.iter()
        .map(|&(c, p)| {
            if back.contains(&(c, p)) {
                (c, p)
            } else {
                (p, c)
            }
        })
        .collect()
}

/// Longest path layering; sources move next to their nearest child.
fn assign_layers(m: usize, dag: &BTreeSet<(usize, usize)>) -> Vec<usize> {
    let mut indeg = vec![0usize; m];
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); m];
    for &(u, v) in dag {
        indeg[v] += 1;
        succ[u].push(v);
    }
    let sources: Vec<bool> = indeg.iter().map(|d| *d == 0).collect();
    let mut layer = vec![0usize; m];
    let mut ready: BTreeSet<usize> = (0..m).filter(|v| indeg[*v] == 0).collect();
    while let Some(&u) = ready.iter().next() {
        ready.remove(&u);
        for &v in &succ[u] {
            layer[v] = layer[v].max(layer[u] + 1);
            indeg[v] -= 1;
            if indeg[v] == 0 {
                ready.insert(v);
            }
        }
    }
    for v in 0..m {
        if sources[v]
            && let Some(min) = succ[v].iter().map(|s| layer[*s]).min()
        {
            layer[v] = min - 1;
        }
    }
    layer
}

fn order_layers(
    m: usize,
    dag: &BTreeSet<(usize, usize)>,
    layer_of: &[usize],
    group: &[usize],
) -> Layered {
    let layer_count = layer_of.iter().max().map_or(0, |l| l + 1);
    let mut vertex_layer: Vec<usize> = layer_of.to_vec();
    let mut vertex_group: Vec<usize> = group.to_vec();
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); m];
    let mut up: Vec<Vec<usize>> = vec![Vec::new(); m];
    let link = |a: usize, b: usize, down: &mut Vec<Vec<usize>>, up: &mut Vec<Vec<usize>>| {
        down[a].push(b);
        up[b].push(a);
    };
    for &(u, v) in dag {
        let mut prev = u;
        for l in layer_of[u] + 1..layer_of[v] {
            let dummy = vertex_layer.len();
            vertex_layer.push(l);
            vertex_group.push(group[v]);
            down.push(Vec::new());
            up.push(Vec::new());
            link(prev, dummy, &mut down, &mut up);
            prev = dummy;
        }
        link(prev, v, &mut down, &mut up);
    }
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); layer_count];
    for (v, l) in vertex_layer.iter().enumerate() {
        layers[*l].push(v);
    }
    for layer in &mut layers {
        layer.sort_by_key(|v| (vertex_group[*v], *v));
    }
    let mut pos = vec![0usize; vertex_layer.len()];
    let set_pos = |layers: &[Vec<usize>], pos: &mut [usize]| {
        for layer in layers {
            for (i, v) in layer.iter().enumerate() {
                pos[*v] = i;
            }
        }
    };
    set_pos(&layers, &mut pos);

    let reorder =
        |layers: &mut Vec<Vec<usize>>, pos: &mut Vec<usize>, l: usize, nbrs: &[Vec<usize>]| {
            let mut keyed: Vec<(usize, i64, usize, usize)> = layers[l]
                .iter()
                .map(|&v| {
                    let mut ps: Vec<usize> = nbrs[v].iter().map(|u| pos[*u]).collect();
                    ps.sort_unstable();
                    let key = match ps.len() {
                        0 => 2 * pos[v] as i64,
                        n if n % 2 == 1 => 2 * ps[n / 2] as i64,
                        n => (ps[n / 2 - 1] + ps[n / 2]) as i64,
                    };
                    (vertex_group[v], key, pos[v], v)
                })
                .collect();
            keyed.sort_unstable();
            layers[l] = keyed.into_iter().map(|k| k.3).collect();
            for (i, v) in layers[l].iter().enumerate() {
                pos[*v] = i;
            }
        };

    let mut best = layers.clone();
    let mut best_crossings = count_crossings(&layers, &down, &pos);
    let mut stale = 0;
    for _ in 0..24 {
        if best_crossings == 0 {
            break;
        }
        for l in 1..layer_count {
            reorder(&mut layers, &mut pos, l, &up);
        }
        for l in (0..layer_count.saturating_sub(1)).rev() {
            reorder(&mut layers, &mut pos, l, &down);
        }
        let c = count_crossings(&layers, &down, &pos);
        if c < best_crossings {
            best_crossings = c;
            best = layers.clone();
            stale = 0;
        } else {
            stale += 1;
            if stale >= 4 {
                break;
            }
        }
    }
    Layered { layers: best }
}

/// Crossings between consecutive layers, by counting inversions with a Fenwick tree.
fn count_crossings(layers: &[Vec<usize>], down: &[Vec<usize>], pos: &[usize]) -> usize {
    let mut total = 0;
    for layer in layers {
        let mut edges: Vec<(usize, usize)> = layer
            .iter()
            .flat_map(|&u| down[u].iter().map(move |&v| (u, v)))
            .map(|(u, v)| (pos[u], pos[v]))
            .collect();
        if edges.len() < 2 {
            continue;
        }
        edges.sort_unstable();
        let width = edges.iter().map(|e| e.1).max().unwrap_or(0) + 2;
        let mut tree = vec![0usize; width + 1];
        for (seen, &(_, v)) in edges.iter().enumerate() {
            // edges seen before with a larger target position cross this one
            let mut le = 0;
            let mut i = v + 1;
            while i > 0 {
                le += tree[i];
                i -= i & i.wrapping_neg();
            }
            total += seen - le;
            let mut i = v + 1;
            while i <= width {
                tree[i] += 1;
                i += i & i.wrapping_neg();
            }
        }
    }
    total
}

// ---------------------------------------------------------------------------------------------
// Routing

const PITCH: i32 = 8;
const OFFSET: i32 = 4;
/// Clearance kept between a track and a box.
const CLEAR: i32 = 8;
/// Length of the stub that leaves a box.
const STUB: i32 = 12;
/// Distance between the ports of edges that meet at one row.
const SLOT: i32 = 16;
const BEND: i32 = 24;
const OVERLAP: i32 = 32;
const CROSS: i32 = 96;
/// Passes that rip up and reroute edges which cross others.
const REROUTE_PASSES: usize = 3;
/// Free space around all boxes that edges may use; the canvas margin is larger.
pub(crate) const GRID_MARGIN: i32 = 48;
const MAX_EXPANSIONS: usize = 400_000;

struct Grid {
    ox: i32,
    oy: i32,
    nx: i32,
    ny: i32,
    blocked: Vec<bool>,
    /// Stub cells of the edges; other edges keep off them.
    reserved: Vec<u8>,
    /// Whether searches keep off the reserved cells.
    keep_off: bool,
    /// Tracks through each cell: horizontal and vertical ones.
    used: Vec<[u8; 2]>,
    /// Search scratch per state (cell and axis), valid where `seen` equals `epoch`.
    cost: Vec<i32>,
    from: Vec<u32>,
    seen: Vec<u32>,
    epoch: u32,
    /// Tracks may not run along a cell another track already uses in the same direction.
    strict: bool,
}

/// Grids with more cells than this are not searched; the edges are drawn straight.
const MAX_CELLS: i64 = 16_000_000;

impl Grid {
    fn new(boxes: &[Rect]) -> Option<Grid> {
        let margin = GRID_MARGIN;
        let minx = boxes.iter().map(|r| r.x).min().unwrap_or(0) - margin;
        let miny = boxes.iter().map(|r| r.y).min().unwrap_or(0) - margin;
        let maxx = boxes.iter().map(Rect::right).max().unwrap_or(0) + margin;
        let maxy = boxes.iter().map(Rect::bottom).max().unwrap_or(0) + margin;
        let ox = minx.div_euclid(8) * 8;
        let oy = miny.div_euclid(8) * 8;
        let nx = (maxx - ox) / PITCH + 2;
        let ny = (maxy - oy) / PITCH + 2;
        if i64::from(nx) * i64::from(ny) > MAX_CELLS {
            return None;
        }
        let cells = (nx * ny) as usize;
        let mut g = Grid {
            ox,
            oy,
            nx,
            ny,
            blocked: vec![false; cells],
            reserved: vec![0; cells],
            keep_off: true,
            used: vec![[0; 2]; cells],
            cost: vec![0; cells * 2],
            from: vec![0; cells * 2],
            seen: vec![0; cells * 2],
            epoch: 0,
            strict: true,
        };
        for r in boxes {
            // cells strictly inside the box grown by CLEAR
            let (gx0, gx1) = (g.gx(r.x - CLEAR), g.gx(r.right() + CLEAR));
            let (gy0, gy1) = (g.gy(r.y - CLEAR), g.gy(r.bottom() + CLEAR));
            for gy in gy0.max(0)..=gy1.min(ny - 1) {
                for gx in gx0.max(0)..=gx1.min(nx - 1) {
                    let (px, py) = g.px(gx, gy);
                    if px > r.x - CLEAR
                        && px < r.right() + CLEAR
                        && py > r.y - CLEAR
                        && py < r.bottom() + CLEAR
                    {
                        g.blocked[(gy * nx + gx) as usize] = true;
                    }
                }
            }
        }
        Some(g)
    }

    fn gx(&self, px: i32) -> i32 {
        (px - self.ox - OFFSET).div_euclid(PITCH)
    }

    fn gy(&self, py: i32) -> i32 {
        (py - self.oy - OFFSET).div_euclid(PITCH)
    }

    fn px(&self, gx: i32, gy: i32) -> (i32, i32) {
        (self.ox + OFFSET + gx * PITCH, self.oy + OFFSET + gy * PITCH)
    }

    fn idx(&self, gx: i32, gy: i32) -> usize {
        (gy * self.nx + gx) as usize
    }

    fn inside(&self, gx: i32, gy: i32) -> bool {
        gx >= 0 && gy >= 0 && gx < self.nx && gy < self.ny
    }

    /// Cheapest track from `start` to `goal` (grid cells) within `margin` cells around them
    /// (everywhere if negative); `None` if there is none.
    fn search(
        &mut self,
        start: (i32, i32),
        goal: (i32, i32),
        margin: i32,
    ) -> Option<Vec<(i32, i32)>> {
        if !self.inside(start.0, start.1)
            || !self.inside(goal.0, goal.1)
            || self.blocked[self.idx(start.0, start.1)]
            || self.blocked[self.idx(goal.0, goal.1)]
        {
            return None;
        }
        let (wx0, wx1, wy0, wy1) = if margin < 0 {
            (0, self.nx - 1, 0, self.ny - 1)
        } else {
            (
                (start.0.min(goal.0) - margin).max(0),
                (start.0.max(goal.0) + margin).min(self.nx - 1),
                (start.1.min(goal.1) - margin).max(0),
                (start.1.max(goal.1) + margin).min(self.ny - 1),
            )
        };
        self.epoch += 1;
        let epoch = self.epoch;
        let state = |g: &Grid, x: i32, y: i32, axis: usize| (g.idx(x, y) * 2 + axis) as u32;
        let h = |x: i32, y: i32| i64::from(((x - goal.0).abs() + (y - goal.1).abs()) * PITCH);
        let mut heap: BinaryHeap<Reverse<(i64, u32, i32, u32)>> = BinaryHeap::new();
        let mut seq = 0u32;
        let s0 = state(self, start.0, start.1, 0);
        self.seen[s0 as usize] = epoch;
        self.cost[s0 as usize] = 0;
        self.from[s0 as usize] = u32::MAX;
        heap.push(Reverse((h(start.0, start.1), seq, 0, s0)));
        let mut expansions = 0;
        while let Some(Reverse((_, _, g, st))) = heap.pop() {
            if self.cost[st as usize] < g {
                continue;
            }
            let (cell, axis) = ((st / 2) as i32, (st % 2) as usize);
            let (x, y) = (cell % self.nx, cell / self.nx);
            if (x, y) == goal {
                let mut cells = vec![(x, y)];
                let mut k = st;
                while self.from[k as usize] != u32::MAX {
                    k = self.from[k as usize];
                    let c = (k / 2) as i32;
                    cells.push((c % self.nx, c / self.nx));
                }
                cells.reverse();
                return Some(cells);
            }
            expansions += 1;
            if expansions > MAX_EXPANSIONS {
                return None;
            }
            for (dx, dy, a) in [(1, 0, 0), (-1, 0, 0), (0, 1, 1), (0, -1, 1)] {
                let (nx, ny) = (x + dx, y + dy);
                if nx < wx0 || nx > wx1 || ny < wy0 || ny > wy1 || self.blocked[self.idx(nx, ny)] {
                    continue;
                }
                if self.keep_off && self.reserved[self.idx(nx, ny)] > 0 {
                    continue;
                }
                let used = self.used[self.idx(nx, ny)];
                if self.strict && used[a] > 0 {
                    continue;
                }
                let mut cost = PITCH;
                if a != axis {
                    cost += BEND;
                }
                if used[a] > 0 {
                    cost += OVERLAP;
                } else if used[1 - a] > 0 {
                    cost += CROSS;
                }
                let ng = g + cost;
                let k = state(self, nx, ny, a) as usize;
                if self.seen[k] != epoch || ng < self.cost[k] {
                    self.seen[k] = epoch;
                    self.cost[k] = ng;
                    self.from[k] = st;
                    seq += 1;
                    heap.push(Reverse((i64::from(ng) + h(nx, ny), seq, ng, k as u32)));
                }
            }
        }
        None
    }

    /// Reserves a stub cell for its edge (`add`) or releases it.
    fn reserve(&mut self, cell: (i32, i32), add: bool) {
        if self.inside(cell.0, cell.1) {
            let i = self.idx(cell.0, cell.1);
            self.reserved[i] = if add {
                self.reserved[i].saturating_add(1)
            } else {
                self.reserved[i].saturating_sub(1)
            };
        }
    }

    fn mark(&mut self, cells: &[(i32, i32)], add: bool) {
        for w in cells.windows(2) {
            let axis = if w[0].1 == w[1].1 { 0 } else { 1 };
            for c in w {
                let i = self.idx(c.0, c.1);
                let n = &mut self.used[i][axis];
                *n = if add {
                    n.saturating_add(1)
                } else {
                    n.saturating_sub(1)
                };
            }
        }
    }
}

/// Drops repeated points and points in the middle of a straight run.
fn simplify(points: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    let mut out: Vec<(i32, i32)> = Vec::new();
    for p in points {
        if out.last() == Some(&p) {
            continue;
        }
        while out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            let straight = (a.0 == b.0 && b.0 == p.0) || (a.1 == b.1 && b.1 == p.1);
            if straight {
                out.pop();
            } else {
                break;
            }
        }
        out.push(p);
    }
    out
}

fn segments(points: &[(i32, i32)]) -> impl Iterator<Item = ((i32, i32), (i32, i32))> + '_ {
    points.windows(2).map(|w| (w[0], w[1]))
}

/// Proper crossings between two polylines.
fn crossings_between(a: &[(i32, i32)], b: &[(i32, i32)]) -> usize {
    let mut total = 0;
    for (a1, a2) in segments(a) {
        for (b1, b2) in segments(b) {
            let (h, v) = if a1.1 == a2.1 && b1.0 == b2.0 {
                ((a1, a2), (b1, b2))
            } else if b1.1 == b2.1 && a1.0 == a2.0 {
                ((b1, b2), (a1, a2))
            } else {
                continue;
            };
            let (hx0, hx1) = (h.0.0.min(h.1.0), h.0.0.max(h.1.0));
            let (vy0, vy1) = (v.0.1.min(v.1.1), v.0.1.max(v.1.1));
            if hx0 < v.0.0 && v.0.0 < hx1 && vy0 < h.0.1 && h.0.1 < vy1 {
                total += 1;
            }
        }
    }
    total
}

fn bounds(points: &[(i32, i32)]) -> (i32, i32, i32, i32) {
    let xs = points.iter().map(|p| p.0);
    let ys = points.iter().map(|p| p.1);
    (
        xs.clone().min().unwrap_or(0),
        ys.clone().min().unwrap_or(0),
        xs.max().unwrap_or(0),
        ys.max().unwrap_or(0),
    )
}

/// Crossings of each route with all others.
fn crossings_per_route(routes: &[Routed]) -> Vec<usize> {
    let boxes: Vec<_> = routes.iter().map(|r| bounds(&r.points)).collect();
    let mut counts = vec![0; routes.len()];
    for i in 0..routes.len() {
        for j in i + 1..routes.len() {
            let (a, b) = (boxes[i], boxes[j]);
            if a.0 > b.2 || b.0 > a.2 || a.1 > b.3 || b.1 > a.3 {
                continue;
            }
            let c = crossings_between(&routes[i].points, &routes[j].points);
            counts[i] += c;
            counts[j] += c;
        }
    }
    counts
}

/// Crossings between the routes.
pub(crate) fn count_crossings_of(routes: &[Routed]) -> usize {
    crossings_per_route(routes).iter().sum::<usize>() / 2
}

type Ports = [(i32, i32); 2];

#[derive(Clone, Copy)]
struct Slot {
    /// Offset of the port from the middle of its row.
    port: i32,
    /// Offset of the stub; differs from `port` only if the port is off the grid.
    stub: i32,
    /// How far from the box the jog between them runs.
    jog: i32,
}

/// The two corners between a port and the grid height of its stub.
fn jog(port: (i32, i32), stub_y: i32, dx: i32, side: Side) -> Vec<(i32, i32)> {
    if port.1 == stub_y {
        return Vec::new();
    }
    let x = if side == Side::Right {
        port.0 + dx
    } else {
        port.0 - dx
    };
    vec![(x, port.1), (x, stub_y)]
}

/// Box, right side, row: where edges meet.
type PortKey = (usize, bool, i32);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// An edge between two box ports, with the port heights already worked out.
struct Link {
    child: usize,
    parent: usize,
    /// Port heights (middle of the row or header the edge meets).
    y: [i32; 2],
    /// Heights of those rows; the ports of edges meeting there stay strictly inside.
    span: [i32; 2],
}

/// Routes every foreign key from its column to the target column. Returns the routes and the
/// number of crossings between them.
pub(crate) fn route(d: &Diagram, pl: &Placement, p: &Params) -> (Vec<Routed>, usize) {
    let span = |row: Option<usize>| {
        if row.is_some() {
            row_height(p.detail)
        } else {
            HEADER
        }
    };
    let links: Vec<Link> = d
        .edges
        .iter()
        .map(|e| Link {
            child: e.child,
            parent: e.parent,
            y: [
                port_y(pl.boxes[e.child].y, e.child_row, p.detail),
                port_y(pl.boxes[e.parent].y, e.parent_row, p.detail),
            ],
            span: [span(e.child_row), span(e.parent_row)],
        })
        .collect();
    route_links(&pl.boxes, &links)
}

/// A box for [`route_edges`], in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// A foreign key for [`route_edges`]: from a port in the child box to a port in the parent box.
/// `child == parent` is a self-reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteEdge {
    pub child: usize,
    pub parent: usize,
    /// Absolute height of the port in the child box (the middle of its row).
    pub child_y: i32,
    /// Absolute height of the port in the parent box.
    pub parent_y: i32,
    /// Height of the row the child port sits in. Edges that meet one row (same box, same
    /// `child_y`) get ports of their own inside it.
    pub child_span: i32,
    pub parent_span: i32,
}

/// One edge routed by [`route_edges`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteLine {
    /// Corner points from the child port to the parent port; the segments are orthogonal.
    pub points: Vec<(i32, i32)>,
    /// False if no way around the boxes was found and the edge is drawn as a bracket that may
    /// cross boxes.
    pub ok: bool,
}

/// Routes edges between boxes from geometry alone: the same router as the SVG renderer
/// (orthogonal, own lanes for parallel edges, around the boxes), without a model.
///
/// The router works on a grid, so the caller has to respect it for the lines to start exactly
/// at the boxes and run clear of them:
/// - `x`, `y`, `w` and `h` of every box are multiples of 8 (the left, right, top and bottom
///   edges then lie on multiples of 8);
/// - port heights (`child_y`, `parent_y`) are 4 modulo 8, as the middle of a row of height 24
///   or 40 below a header of 40 is, and lie strictly inside the box;
/// - spans are the height of that row (24, 40 or the header's 40).
///
/// Ports leave a box on its left or right side. The result has one line per edge, in input
/// order, and ends on the box edges at the port heights (spread a little where several edges
/// meet one row). Pure and deterministic. Edges with an index outside `boxes` are not allowed.
pub fn route_edges(boxes: &[RouteBox], edges: &[RouteEdge]) -> Vec<RouteLine> {
    let boxes: Vec<Rect> = boxes
        .iter()
        .map(|b| Rect {
            x: b.x,
            y: b.y,
            w: b.w,
            h: b.h,
        })
        .collect();
    let links: Vec<Link> = edges
        .iter()
        .map(|e| Link {
            child: e.child,
            parent: e.parent,
            y: [e.child_y, e.parent_y],
            span: [e.child_span, e.parent_span],
        })
        .collect();
    route_links(&boxes, &links)
        .0
        .into_iter()
        .map(|r| RouteLine {
            points: r.points,
            ok: r.ok,
        })
        .collect()
}

fn route_links(boxes: &[Rect], links: &[Link]) -> (Vec<Routed>, usize) {
    let mut grid = Grid::new(boxes);
    let stub_x = |r: &Rect, s: Side| match s {
        Side::Left => r.x - STUB,
        Side::Right => r.right() + STUB,
    };
    let edge_x = |r: &Rect, s: Side| match s {
        Side::Left => r.x,
        Side::Right => r.right(),
    };

    struct Job {
        index: usize,
        ports: [(i32, i32); 2],
        stubs: [(i32, i32); 2],
        /// Points from each port to the height of its stub, if they differ.
        jogs: [Vec<(i32, i32)>; 2],
    }
    struct Pick {
        index: usize,
        sides: [Side; 2],
        y: [i32; 2],
    }
    let mut picks = Vec::new();
    for (index, e) in links.iter().enumerate() {
        let (c, t) = (boxes[e.child], boxes[e.parent]);
        let (cy, ty) = (e.y[0], e.y[1]);
        let options: &[(Side, Side)] = if e.child == e.parent {
            &[(Side::Right, Side::Right)]
        } else {
            &[
                (Side::Left, Side::Right),
                (Side::Right, Side::Left),
                (Side::Right, Side::Right),
                (Side::Left, Side::Left),
            ]
        };
        let (sc, st) = *options
            .iter()
            .min_by_key(|(sc, st)| {
                let (cx, tx) = (stub_x(&c, *sc), stub_x(&t, *st));
                // Leaving a box towards its own side is better than a loop around it.
                (cx - tx).abs() + (cy - ty).abs()
            })
            .expect("options are not empty");
        picks.push(Pick {
            index,
            sides: [sc, st],
            y: [cy, ty],
        });
    }
    // Edges that meet one row on one side get ports of their own, SLOT apart (so their
    // markers do not overlap), ordered by where the other end lies (so they do not cross).
    let mut groups: BTreeMap<PortKey, Vec<(i32, usize, usize)>> = BTreeMap::new();
    for pk in &picks {
        let e = &links[pk.index];
        for end in 0..2 {
            let (node, row) = if end == 0 {
                (e.child, e.y[0])
            } else {
                (e.parent, e.y[1])
            };
            // A loop takes the slot nearest to its other end, so it encloses no other port.
            let key = if e.child != e.parent {
                pk.y[1 - end]
            } else if pk.y[1 - end] > pk.y[end] {
                i32::MAX
            } else {
                i32::MIN
            };
            groups
                .entry((node, pk.sides[end] == Side::Right, row))
                .or_default()
                .push((key, pk.index, end));
        }
    }
    // Offsets of the ports from the middle of the row: always strictly inside the row. On the
    // routing grid if they fit there, else spread evenly with a small jog to the grid.
    let mut offset: BTreeMap<(usize, usize), Slot> = BTreeMap::new();
    for members in groups.values_mut() {
        members.sort();
        let n = members.len() as i32;
        let rh = {
            let (_, index, end) = members[0];
            links[index].span[end]
        };
        let pitch = [SLOT, 8].into_iter().find(|p| (n - 1) * p < rh - 1);
        for (i, &(_, index, end)) in members.iter().enumerate() {
            let i = i as i32;
            let slot = match pitch {
                Some(pitch) => {
                    let o = i * pitch - (n - 1) * pitch / 2;
                    Slot {
                        port: o,
                        stub: o,
                        jog: 0,
                    }
                }
                None => Slot {
                    port: (i + 1) * rh / (n + 1) - rh / 2,
                    stub: i * 8 - (n - 1) / 2 * 8,
                    jog: (2 * (i + 1)).min(STUB - 2),
                },
            };
            offset.insert((index, end), slot);
        }
    }
    // The stubs of other edges stay outside the lanes of loops at the same box.
    let mut loop_count: BTreeMap<usize, i32> = BTreeMap::new();
    for e in links.iter().filter(|e| e.child == e.parent) {
        *loop_count.entry(e.child).or_insert(0) += 1;
    }
    let pad = |node: usize, side: Side| match side {
        Side::Right => SLOT * loop_count.get(&node).copied().unwrap_or(0),
        Side::Left => 0,
    };
    let mut jobs = Vec::new();
    let mut loops: Vec<(usize, Ports, i32)> = Vec::new();
    let mut loops_at: BTreeMap<usize, i32> = BTreeMap::new();
    for pk in &picks {
        let e = &links[pk.index];
        let (c, t) = (boxes[e.child], boxes[e.parent]);
        let (s0, s1) = (offset[&(pk.index, 0)], offset[&(pk.index, 1)]);
        let (cy, ty) = (pk.y[0] + s0.port, pk.y[1] + s1.port);
        let ports = [(edge_x(&c, pk.sides[0]), cy), (edge_x(&t, pk.sides[1]), ty)];
        if e.child == e.parent {
            // A loop has a lane of its own beyond the stubs of the other edges.
            let k = loops_at.entry(e.child).or_insert(0);
            let lane = c.right() + STUB + *k * SLOT;
            *k += 1;
            loops.push((pk.index, ports, lane));
            continue;
        }
        jobs.push(Job {
            index: pk.index,
            ports,
            stubs: [
                (
                    stub_x(&c, pk.sides[0]) + pad(e.child, pk.sides[0]),
                    pk.y[0] + s0.stub,
                ),
                (
                    stub_x(&t, pk.sides[1]) + pad(e.parent, pk.sides[1]),
                    pk.y[1] + s1.stub,
                ),
            ],
            jogs: [
                jog(ports[0], pk.y[0] + s0.stub, s0.jog, pk.sides[0]),
                jog(ports[1], pk.y[1] + s1.stub, s1.jog, pk.sides[1]),
            ],
        });
    }
    // Short edges first: they keep to the direct tracks; long ones go around.
    jobs.sort_by_key(|j| {
        let (a, b) = (j.stubs[0], j.stubs[1]);
        (Reverse((a.0 - b.0).abs() + (a.1 - b.1).abs()), j.index)
    });

    let mut routes: Vec<Option<Routed>> = vec![None; links.len()];
    let mut tracks: Vec<Option<Vec<(i32, i32)>>> = vec![None; links.len()];
    let cell = |grid: &Option<Grid>, q: (i32, i32)| {
        grid.as_ref().map_or((0, 0), |gr| (gr.gx(q.0), gr.gy(q.1)))
    };
    let find = |grid: &mut Option<Grid>, job: &Job| {
        let (start, goal) = (cell(grid, job.stubs[0]), cell(grid, job.stubs[1]));
        grid.as_mut().and_then(|g| {
            // The own stubs are free for this edge, the others' stay reserved.
            g.reserve(start, false);
            g.reserve(goal, false);
            // Keeping off the other stubs is a preference: routability comes first.
            let found = [(true, true), (true, false), (false, false)]
                .into_iter()
                .find_map(|(strict, keep_off)| {
                    g.strict = strict;
                    g.keep_off = keep_off;
                    [16, 64, -1]
                        .into_iter()
                        .find_map(|margin| g.search(start, goal, margin))
                });
            g.reserve(start, true);
            g.reserve(goal, true);
            found
        })
    };
    let build = |grid: &Option<Grid>, job: &Job, found: Option<&Vec<(i32, i32)>>| match found {
        Some(cells) => {
            let gr = grid.as_ref().expect("a path needs a grid");
            let mut pts = vec![job.ports[0]];
            pts.extend(job.jogs[0].iter().copied());
            pts.extend(cells.iter().map(|c| gr.px(c.0, c.1)));
            pts.extend(job.jogs[1].iter().rev().copied());
            pts.push(job.ports[1]);
            Routed {
                points: simplify(pts),
                ok: true,
            }
        }
        None => {
            let (s, g) = (job.stubs[0], job.stubs[1]);
            Routed {
                points: simplify(
                    [job.ports[0]]
                        .into_iter()
                        .chain(job.jogs[0].iter().copied())
                        .chain([s, (s.0, g.1), g])
                        .chain(job.jogs[1].iter().rev().copied())
                        .chain([job.ports[1]])
                        .collect(),
                ),
                ok: false,
            }
        }
    };
    if let Some(gr) = grid.as_mut() {
        for job in &jobs {
            for stub in job.stubs {
                let c = (gr.gx(stub.0), gr.gy(stub.1));
                gr.reserve(c, true);
            }
        }
    }
    for (index, ports, lane) in &loops {
        let points = vec![ports[0], (*lane, ports[0].1), (*lane, ports[1].1), ports[1]];
        if let Some(gr) = grid.as_mut() {
            let cells: Vec<(i32, i32)> = points.iter().map(|q| (gr.gx(q.0), gr.gy(q.1))).collect();
            let mut path = vec![cells[1]];
            let (a, b) = (cells[1], cells[2]);
            let step = (b.1 - a.1).signum();
            let mut y = a.1;
            while y != b.1 {
                y += step;
                path.push((a.0, y));
            }
            gr.mark(&path, true);
        }
        routes[*index] = Some(Routed {
            points: simplify(points),
            ok: true,
        });
    }
    for job in &jobs {
        let found = find(&mut grid, job);
        if let (Some(gr), Some(cells)) = (grid.as_mut(), &found) {
            gr.mark(cells, true);
        }
        routes[job.index] = Some(build(&grid, job, found.as_ref()));
        tracks[job.index] = found;
    }
    let mut routes: Vec<Routed> = routes
        .into_iter()
        .map(|r| r.expect("every edge is routed"))
        .collect();

    // Rip up the edges that cross others and route them again around the rest.
    for _ in 0..REROUTE_PASSES {
        let counts = crossings_per_route(&routes);
        let mut order: Vec<usize> = (0..routes.len()).filter(|i| counts[*i] > 0).collect();
        if order.is_empty() {
            break;
        }
        order.sort_by_key(|i| (Reverse(counts[*i]), *i));
        let mut improved = false;
        for i in order {
            let Some(old) = tracks[i].take() else {
                continue;
            };
            let job = jobs.iter().find(|j| j.index == i).expect("job exists");
            let others = |routes: &[Routed], candidate: &Routed| -> usize {
                routes
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .map(|(_, r)| crossings_between(&candidate.points, &r.points))
                    .sum()
            };
            let before = others(&routes, &routes[i]);
            if let Some(gr) = grid.as_mut() {
                gr.mark(&old, false);
            }
            let found = find(&mut grid, job);
            let candidate = build(&grid, job, found.as_ref());
            if found.is_some() && candidate.ok && others(&routes, &candidate) < before {
                if let (Some(gr), Some(cells)) = (grid.as_mut(), &found) {
                    gr.mark(cells, true);
                }
                routes[i] = candidate;
                tracks[i] = found;
                improved = true;
            } else {
                if let Some(gr) = grid.as_mut() {
                    gr.mark(&old, true);
                }
                tracks[i] = Some(old);
            }
        }
        if !improved {
            break;
        }
    }
    let crossings = count_crossings_of(&routes);
    (routes, crossings)
}

#[cfg(test)]
mod route_tests {
    use super::*;

    fn bx(x: i32, y: i32) -> RouteBox {
        RouteBox {
            x,
            y,
            w: 304,
            h: 128,
        }
    }

    fn edge(child: usize, parent: usize, cy: i32, ty: i32) -> RouteEdge {
        RouteEdge {
            child,
            parent,
            child_y: cy,
            parent_y: ty,
            child_span: 24,
            parent_span: 24,
        }
    }

    fn orthogonal(l: &RouteLine) -> bool {
        l.points
            .windows(2)
            .all(|w| w[0].0 == w[1].0 || w[0].1 == w[1].1)
    }

    /// Whether a segment passes through the inside of a box.
    fn hits(l: &RouteLine, b: &RouteBox) -> bool {
        l.points.windows(2).any(|w| {
            let (x0, x1) = (w[0].0.min(w[1].0), w[0].0.max(w[1].0));
            let (y0, y1) = (w[0].1.min(w[1].1), w[0].1.max(w[1].1));
            x1 > b.x && x0 < b.x + b.w && y1 > b.y && y0 < b.y + b.h
        })
    }

    #[test]
    fn two_boxes_side_by_side() {
        let boxes = [bx(0, 0), bx(480, 0)];
        let out = route_edges(&boxes, &[edge(0, 1, 52, 76)]);
        let l = &out[0];
        assert!(l.ok && orthogonal(l));
        assert_eq!(l.points.first(), Some(&(304, 52)));
        assert_eq!(l.points.last(), Some(&(480, 76)));
    }

    #[test]
    fn avoids_a_box_in_between() {
        let boxes = [bx(0, 0), bx(960, 0), bx(480, 0)];
        let out = route_edges(&boxes, &[edge(0, 1, 52, 52)]);
        let l = &out[0];
        assert!(l.ok && orthogonal(l));
        assert!(!hits(l, &boxes[2]));
        assert!(l.points.len() > 2);
    }

    #[test]
    fn self_reference_leaves_and_returns_on_the_right() {
        let boxes = [bx(0, 0)];
        let out = route_edges(&boxes, &[edge(0, 0, 52, 76)]);
        let l = &out[0];
        assert!(l.ok && orthogonal(l));
        assert_eq!(l.points.first(), Some(&(304, 52)));
        assert_eq!(l.points.last(), Some(&(304, 76)));
        assert!(l.points.iter().any(|p| p.0 > 304));
    }

    #[test]
    fn parallel_edges_get_separate_lanes() {
        let boxes = [bx(0, 0), bx(480, 0)];
        let out = route_edges(&boxes, &[edge(0, 1, 52, 52), edge(0, 1, 52, 52)]);
        assert_ne!(out[0].points, out[1].points);
        assert_ne!(out[0].points[0], out[1].points[0]);
        assert_ne!(out[0].points.last(), out[1].points.last());
    }

    /// The studio's default layout of `tests/fixtures/orders_pg_model`: (x, y, columns).
    const SHOP: [(i32, i32, i32); 7] = [
        (416, 680, 3), // 0 customer_profiles
        (0, 448, 4),   // 1 customers
        (832, 448, 5), // 2 order_items
        (416, 448, 5), // 3 orders
        (416, 0, 2),   // 4 product_tags
        (0, 160, 4),   // 5 products
        (0, 0, 2),     // 6 tags
    ];

    fn shop() -> (Vec<RouteBox>, Vec<RouteEdge>) {
        let boxes: Vec<RouteBox> = SHOP
            .iter()
            .map(|&(x, y, n)| RouteBox {
                x,
                y,
                w: 304,
                h: 40 + 24 * n + 8,
            })
            .collect();
        let row = |b: usize, i: i32| boxes[b].y + 40 + 24 * i + 12;
        let fk = |c: usize, ci: i32, p: usize, pi: i32| edge(c, p, row(c, ci), row(p, pi));
        let edges = vec![
            fk(0, 0, 1, 0), // customer_profiles.customer_id -> customers.id
            fk(2, 0, 3, 0), // order_items.order_id -> orders.id
            fk(2, 2, 5, 0), // order_items.product_id -> products.id
            fk(3, 1, 1, 0), // orders.customer_id -> customers.id
            fk(4, 0, 5, 0), // product_tags.product_id -> products.id
            fk(4, 1, 6, 0), // product_tags.tag_id -> tags.id
        ];
        (boxes, edges)
    }

    #[test]
    fn shop_layout_routes_around_every_box() {
        let (boxes, edges) = shop();
        let out = route_edges(&boxes, &edges);
        for (i, l) in out.iter().enumerate() {
            assert!(l.ok && orthogonal(l), "edge {i} not routed: {l:?}");
            for (k, b) in boxes.iter().enumerate() {
                if k != edges[i].child && k != edges[i].parent {
                    assert!(!hits(l, b), "edge {i} runs through box {k}: {l:?}");
                }
            }
        }
    }

    /// Whether two lines share a stretch or touch at a corner (plain crossings are fine).
    fn merges(a: &RouteLine, b: &RouteLine) -> bool {
        let on = |p: (i32, i32), w: &[(i32, i32)]| {
            p.0 >= w[0].0.min(w[1].0)
                && p.0 <= w[0].0.max(w[1].0)
                && p.1 >= w[0].1.min(w[1].1)
                && p.1 <= w[0].1.max(w[1].1)
        };
        let corners = |l: &RouteLine| l.points[1..l.points.len() - 1].to_vec();
        let touch = corners(a)
            .iter()
            .any(|p| b.points.windows(2).any(|w| on(*p, w)))
            || corners(b)
                .iter()
                .any(|p| a.points.windows(2).any(|w| on(*p, w)));
        let shared = a.points.windows(2).any(|s| {
            b.points.windows(2).any(|t| {
                let (sv, tv) = (s[0].0 == s[1].0, t[0].0 == t[1].0);
                if sv != tv {
                    return false;
                }
                let (sa, sb) = (s[0], s[1]);
                let (ta, tb) = (t[0], t[1]);
                let (c, d) = if sv { (sa.0, ta.0) } else { (sa.1, ta.1) };
                let (s0, s1, t0, t1) = if sv {
                    (
                        sa.1.min(sb.1),
                        sa.1.max(sb.1),
                        ta.1.min(tb.1),
                        ta.1.max(tb.1),
                    )
                } else {
                    (
                        sa.0.min(sb.0),
                        sa.0.max(sb.0),
                        ta.0.min(tb.0),
                        ta.0.max(tb.0),
                    )
                };
                c == d && s1.min(t1) > s0.max(t0)
            })
        });
        touch || shared
    }

    #[test]
    fn shop_edges_do_not_merge() {
        let (boxes, edges) = shop();
        let out = route_edges(&boxes, &edges);
        for i in 0..out.len() {
            for j in i + 1..out.len() {
                assert!(
                    !merges(&out[i], &out[j]),
                    "{i} and {j}: {:?} {:?}",
                    out[i],
                    out[j]
                );
            }
        }
    }
}
