//! The referential closure of a subset. Pure: no I/O, no database.
//!
//! The caller reads the rows of the roots (the tables with `where` or `sample`) and feeds
//! them in; the closure then asks for more rows, one batch of lookups at a time
//! ([`Closure::next_request`]), until nothing new is asked for (the fixpoint):
//!
//! - **Up:** the rows a selected row references by a foreign key are always taken, and the
//!   rows they reference in turn.
//! - **Down:** the rows that reference a row of a root with `include_children`, and the rows
//!   that reference those, are taken (they inherit the flag).
//!
//! Every lookup is a set of key tuples to find in some columns, so the live part only has to
//! run `SELECT … WHERE (columns) IN (…)`. Self references and cycles end because a tuple is
//! asked for only once. Keys are kept in memory; [`MAX_KEYS`] bounds them.

use std::collections::{BTreeMap, BTreeSet};

/// Lookups per request.
pub const BATCH: usize = 500;
/// The most rows a closure keeps; beyond it the closure stops with [`ClosureError::Limit`].
pub const MAX_KEYS: usize = 1_000_000;

/// One value of a key tuple. Integers compare as numbers, everything else as text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    Int(i128),
    Text(String),
}

impl Part {
    /// The value read from a column; `int` says the column holds integers.
    pub fn parse(text: &str, int: bool) -> Result<Part, ClosureError> {
        if int {
            text.parse()
                .map(Part::Int)
                .map_err(|_| ClosureError::BadKey)
        } else {
            Ok(Part::Text(text.to_owned()))
        }
    }

    pub fn text(&self) -> String {
        match self {
            Part::Int(n) => n.to_string(),
            Part::Text(t) => t.clone(),
        }
    }
}

pub type Tuple = Vec<Part>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClosureError {
    /// More than [`MAX_KEYS`] rows.
    Limit,
    /// A key column holds NULL or text that is not what its type says.
    BadKey,
}

#[derive(Clone, Debug)]
pub struct Node {
    /// The qualified name, for messages.
    pub name: String,
    /// The primary key columns (at least one).
    pub pk: Vec<String>,
    /// Per key column: it holds integers.
    pub pk_int: Vec<bool>,
}

#[derive(Clone, Debug)]
pub struct Edge {
    pub child: usize,
    pub parent: usize,
    pub child_cols: Vec<String>,
    pub parent_cols: Vec<String>,
    /// Per parent column: it holds integers (the child's text is read the same way).
    pub parent_int: Vec<bool>,
    /// Whether the rows a child references are pulled in. False for a nullable key that
    /// `dangling = "null"` cuts instead.
    pub follow_up: bool,
}

/// Why a row is selected; the strongest reason counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// Referenced by a selected row.
    Parent,
    /// References a selected row of a root with `include_children`.
    Child,
    /// A row of a root.
    Root,
}

/// A batch of rows to find: those of `node` whose `columns` equal one of `tuples`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub node: usize,
    pub columns: Vec<String>,
    pub tuples: Vec<Tuple>,
    /// The rows found are children of a selected row (they go down further).
    pub down: bool,
}

struct Row {
    origin: Origin,
    down: bool,
    /// Per outgoing edge: the referenced tuple (`None`: a NULL part).
    out: Vec<Option<Tuple>>,
    /// Per incoming edge: this row's values in the referenced columns.
    provides: Vec<Option<Tuple>>,
}

struct Layout {
    columns: Vec<String>,
    /// Edges where the node is the child, and the offset of their columns in `columns`.
    outs: Vec<(usize, usize)>,
    /// Edges where the node is the parent, and the offset of their columns.
    ins: Vec<(usize, usize)>,
}

pub struct Closure {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    layout: Vec<Layout>,
    rows: Vec<BTreeMap<Tuple, Row>>,
    provided: Vec<BTreeSet<Tuple>>,
    asked_up: Vec<BTreeSet<Tuple>>,
    asked_down: Vec<BTreeSet<Tuple>>,
    pending_up: Vec<BTreeSet<Tuple>>,
    pending_down: Vec<BTreeSet<Tuple>>,
    total: usize,
}

impl Closure {
    pub fn new(nodes: Vec<Node>, edges: Vec<Edge>) -> Self {
        let layout = (0..nodes.len())
            .map(|n| {
                let mut columns = nodes[n].pk.clone();
                let mut outs = Vec::new();
                let mut ins = Vec::new();
                for (e, edge) in edges.iter().enumerate() {
                    if edge.child == n {
                        outs.push((e, columns.len()));
                        columns.extend(edge.child_cols.iter().cloned());
                    }
                }
                for (e, edge) in edges.iter().enumerate() {
                    if edge.parent == n {
                        ins.push((e, columns.len()));
                        columns.extend(edge.parent_cols.iter().cloned());
                    }
                }
                Layout { columns, outs, ins }
            })
            .collect();
        let per_edge = || vec![BTreeSet::new(); edges.len()];
        Closure {
            rows: (0..nodes.len()).map(|_| BTreeMap::new()).collect(),
            provided: per_edge(),
            asked_up: per_edge(),
            asked_down: per_edge(),
            pending_up: per_edge(),
            pending_down: per_edge(),
            layout,
            nodes,
            edges,
            total: 0,
        }
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// The columns to read for the rows of `node`, in the order [`add_row`](Self::add_row)
    /// expects them: the key, then the columns of its foreign keys, then the columns other
    /// tables reference.
    pub fn probe_columns(&self, node: usize) -> &[String] {
        &self.layout[node].columns
    }

    /// The nodes that must be restricted to the subset: every node connected to a root
    /// through foreign keys (in either direction).
    pub fn constrained(&self, roots: &[usize]) -> Vec<bool> {
        let mut reached = vec![false; self.nodes.len()];
        let mut stack: Vec<usize> = roots.to_vec();
        while let Some(n) = stack.pop() {
            if std::mem::replace(&mut reached[n], true) {
                continue;
            }
            for e in &self.edges {
                if e.child == n {
                    stack.push(e.parent);
                }
                if e.parent == n {
                    stack.push(e.child);
                }
            }
        }
        reached
    }

    /// Adds a row of `node`, read with [`probe_columns`](Self::probe_columns). `down`: the
    /// rows that reference it are taken too.
    pub fn add_row(
        &mut self,
        node: usize,
        values: &[Option<&str>],
        origin: Origin,
        down: bool,
    ) -> Result<(), ClosureError> {
        let n = &self.nodes[node];
        let mut key = Tuple::new();
        for (i, int) in n.pk_int.iter().enumerate() {
            let v = values[i].ok_or(ClosureError::BadKey)?;
            key.push(Part::parse(v, *int)?);
        }
        if let Some(row) = self.rows[node].get_mut(&key) {
            row.origin = row.origin.max(origin);
            if down && !row.down {
                row.down = true;
                let provides = row.provides.clone();
                for (slot, tuple) in provides.into_iter().enumerate() {
                    let e = self.layout[node].ins[slot].0;
                    if let Some(t) = tuple {
                        self.want_down(e, t);
                    }
                }
            }
            return Ok(());
        }
        if self.total >= MAX_KEYS {
            return Err(ClosureError::Limit);
        }
        self.total += 1;
        let mut out = Vec::new();
        for &(e, offset) in &self.layout[node].outs {
            let edge = &self.edges[e];
            out.push(tuple_at(
                values,
                offset,
                edge.child_cols.len(),
                &edge.parent_int,
            )?);
        }
        let mut provides = Vec::new();
        for &(e, offset) in &self.layout[node].ins {
            let edge = &self.edges[e];
            provides.push(tuple_at(
                values,
                offset,
                edge.parent_cols.len(),
                &edge.parent_int,
            )?);
        }
        for (slot, t) in provides.iter().enumerate() {
            if let Some(t) = t {
                self.provided[self.layout[node].ins[slot].0].insert(t.clone());
            }
        }
        for (slot, t) in out.iter().enumerate() {
            let e = self.layout[node].outs[slot].0;
            if let Some(t) = t
                && self.edges[e].follow_up
                && !self.provided[e].contains(t)
                && !self.asked_up[e].contains(t)
            {
                self.pending_up[e].insert(t.clone());
            }
        }
        if down {
            for (slot, t) in provides.iter().enumerate() {
                if let Some(t) = t {
                    let e = self.layout[node].ins[slot].0;
                    self.want_down(e, t.clone());
                }
            }
        }
        self.rows[node].insert(
            key,
            Row {
                origin,
                down,
                out,
                provides,
            },
        );
        Ok(())
    }

    fn want_down(&mut self, edge: usize, tuple: Tuple) {
        if !self.asked_down[edge].contains(&tuple) {
            self.pending_down[edge].insert(tuple);
        }
    }

    /// The next batch of rows to find, or `None` at the fixpoint. Answer it with
    /// [`add_row`](Self::add_row) for every row found (`Origin::Child` and `down` for a
    /// request with `down`, else `Origin::Parent` and not `down`).
    pub fn next_request(&mut self) -> Option<Request> {
        for e in 0..self.edges.len() {
            // Tuples that were found since they were wanted need no lookup.
            let provided = &self.provided[e];
            self.pending_up[e].retain(|t| !provided.contains(t));
            if !self.pending_up[e].is_empty() {
                let tuples: Vec<Tuple> = self.pending_up[e].iter().take(BATCH).cloned().collect();
                for t in &tuples {
                    self.pending_up[e].remove(t);
                    self.asked_up[e].insert(t.clone());
                }
                let edge = &self.edges[e];
                return Some(Request {
                    node: edge.parent,
                    columns: edge.parent_cols.clone(),
                    tuples,
                    down: false,
                });
            }
            if !self.pending_down[e].is_empty() {
                let tuples: Vec<Tuple> = self.pending_down[e].iter().take(BATCH).cloned().collect();
                for t in &tuples {
                    self.pending_down[e].remove(t);
                    self.asked_down[e].insert(t.clone());
                }
                let edge = &self.edges[e];
                return Some(Request {
                    node: edge.child,
                    columns: edge.child_cols.clone(),
                    tuples,
                    down: true,
                });
            }
        }
        None
    }

    /// The keys selected in `node`, in key order.
    pub fn selected(&self, node: usize) -> Vec<&Tuple> {
        self.rows[node].keys().collect()
    }

    /// `(selected, pulled)`: rows chosen by a root or as children, and rows that were only
    /// taken because a selected row references them.
    pub fn stats(&self, node: usize) -> (usize, usize) {
        let pulled = self.rows[node]
            .values()
            .filter(|r| r.origin == Origin::Parent)
            .count();
        (self.rows[node].len() - pulled, pulled)
    }

    /// Whether some selected row of the parent of `edge` has these values in the referenced
    /// columns: the key resolves inside the subset.
    pub fn resolves(&self, edge: usize, tuple: &Tuple) -> bool {
        self.provided[edge].contains(tuple)
    }

    /// The tuples the row `key` of `node` references, per outgoing edge `(edge, tuple)`.
    pub fn references(&self, node: usize, key: &Tuple) -> Vec<(usize, Option<&Tuple>)> {
        match self.rows[node].get(key) {
            Some(row) => self.layout[node]
                .outs
                .iter()
                .zip(&row.out)
                .map(|(&(e, _), t)| (e, t.as_ref()))
                .collect(),
            None => Vec::new(),
        }
    }
}

fn tuple_at(
    values: &[Option<&str>],
    offset: usize,
    len: usize,
    int: &[bool],
) -> Result<Option<Tuple>, ClosureError> {
    let mut tuple = Tuple::new();
    for i in 0..len {
        match values[offset + i] {
            Some(v) => tuple.push(Part::parse(v, int[i])?),
            None => return Ok(None),
        }
    }
    Ok(Some(tuple))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// customers <- orders <- items -> products; orders also -> a nullable `agent` (customers).
    struct Db {
        customers: Vec<(i64, Option<i64>)>, // id, referred_by (self reference)
        orders: Vec<(i64, i64)>,            // id, customer_id
        items: Vec<(i64, i64, i64)>,        // id, order_id, product_id
        products: Vec<i64>,
    }

    fn node(name: &str, pk: &[&str]) -> Node {
        Node {
            name: name.into(),
            pk: pk.iter().map(|s| (*s).into()).collect(),
            pk_int: vec![true; pk.len()],
        }
    }

    fn edge(child: usize, parent: usize, c: &str, p: &str) -> Edge {
        Edge {
            child,
            parent,
            child_cols: vec![c.into()],
            parent_cols: vec![p.into()],
            parent_int: vec![true],
            follow_up: true,
        }
    }

    fn s(v: i64) -> String {
        v.to_string()
    }

    fn refs(v: &[Option<String>]) -> Vec<Option<&str>> {
        v.iter().map(|x| x.as_deref()).collect()
    }

    fn opt(v: Option<i64>) -> Option<String> {
        v.map(s)
    }

    /// Runs the closure against `db`; nodes 0 customers, 1 orders, 2 items, 3 products.
    fn run(db: &Db, roots: &[i64], down: bool) -> Vec<Vec<i64>> {
        let mut c = Closure::new(
            vec![
                node("customers", &["id"]),
                node("orders", &["id"]),
                node("items", &["id"]),
                node("products", &["id"]),
            ],
            vec![
                edge(1, 0, "customer_id", "id"),
                edge(2, 1, "order_id", "id"),
                edge(2, 3, "product_id", "id"),
                edge(0, 0, "referred_by", "id"),
            ],
        );
        // Probe layouts: customers: id, referred_by (out), id (in orders), id (in self);
        // orders: id, customer_id, id (in items); items: id, order_id, product_id;
        // products: id, id.
        let row = |node: usize, id: i64, c: &Db| -> Vec<Option<String>> {
            match node {
                0 => {
                    let r = c.customers.iter().find(|r| r.0 == id).unwrap();
                    vec![opt(Some(r.0)), opt(r.1), opt(Some(r.0)), opt(Some(r.0))]
                }
                1 => {
                    let r = c.orders.iter().find(|r| r.0 == id).unwrap();
                    vec![opt(Some(r.0)), opt(Some(r.1)), opt(Some(r.0))]
                }
                2 => {
                    let r = c.items.iter().find(|r| r.0 == id).unwrap();
                    vec![opt(Some(r.0)), opt(Some(r.1)), opt(Some(r.2))]
                }
                _ => vec![opt(Some(id)), opt(Some(id))],
            }
        };
        for &id in roots {
            let r = row(0, id, db);
            c.add_row(0, &refs(&r), Origin::Root, down).unwrap();
        }
        while let Some(req) = c.next_request() {
            let col = req.columns[0].as_str();
            let want = |p: &Part| match p {
                Part::Int(n) => *n as i64,
                _ => unreachable!(),
            };
            let tuples: Vec<i64> = req.tuples.iter().map(|t| want(&t[0])).collect();
            let ids: Vec<i64> = match (req.node, col) {
                (0, "id") => db
                    .customers
                    .iter()
                    .filter(|r| tuples.contains(&r.0))
                    .map(|r| r.0)
                    .collect(),
                (1, "id") => db
                    .orders
                    .iter()
                    .filter(|r| tuples.contains(&r.0))
                    .map(|r| r.0)
                    .collect(),
                (3, "id") => db
                    .products
                    .iter()
                    .copied()
                    .filter(|p| tuples.contains(p))
                    .collect(),
                (1, "customer_id") => db
                    .orders
                    .iter()
                    .filter(|r| tuples.contains(&r.1))
                    .map(|r| r.0)
                    .collect(),
                (2, "order_id") => db
                    .items
                    .iter()
                    .filter(|r| tuples.contains(&r.1))
                    .map(|r| r.0)
                    .collect(),
                (0, "referred_by") => db
                    .customers
                    .iter()
                    .filter(|r| r.1.is_some_and(|x| tuples.contains(&x)))
                    .map(|r| r.0)
                    .collect(),
                other => panic!("unexpected lookup {other:?}"),
            };
            for id in ids {
                let r = row(req.node, id, db);
                let origin = if req.down {
                    Origin::Child
                } else {
                    Origin::Parent
                };
                c.add_row(req.node, &refs(&r), origin, req.down).unwrap();
            }
        }
        (0..4)
            .map(|n| {
                c.selected(n)
                    .iter()
                    .map(|t| match &t[0] {
                        Part::Int(i) => *i as i64,
                        _ => unreachable!(),
                    })
                    .collect()
            })
            .collect()
    }

    fn db() -> Db {
        Db {
            customers: vec![
                (1, None),
                (2, Some(1)),
                (3, Some(2)),
                (4, None),
                (5, Some(4)),
            ],
            orders: vec![(10, 1), (11, 2), (12, 3), (13, 4), (14, 4)],
            items: vec![
                (100, 10, 7),
                (101, 10, 8),
                (102, 11, 7),
                (103, 12, 9),
                (104, 13, 9),
            ],
            products: vec![7, 8, 9, 10],
        }
    }

    #[test]
    fn parents_come_along_transitively_and_children_only_on_request() {
        // Customer 3 refers to 2, which refers to 1 (a chain through the self reference).
        let up = run(&db(), &[3], false);
        assert_eq!(up, vec![vec![1, 2, 3], vec![], vec![], vec![]]);
        let with_children = run(&db(), &[3], true);
        assert_eq!(
            with_children,
            vec![vec![1, 2, 3], vec![12], vec![103], vec![9],]
        );
    }

    #[test]
    fn children_of_children_and_their_other_parents_are_taken() {
        // Root 1 with children: customers that refer to it (2, then 3), their orders and items,
        // and the products the items reference.
        let all = run(&db(), &[1], true);
        assert_eq!(all[0], vec![1, 2, 3]);
        assert_eq!(all[1], vec![10, 11, 12]);
        assert_eq!(all[2], vec![100, 101, 102, 103]);
        assert_eq!(all[3], vec![7, 8, 9]);
    }

    #[test]
    fn every_reference_of_a_selected_row_resolves() {
        let d = db();
        let all = run(&d, &[4], true);
        for (id, customer) in &d.orders {
            if all[1].contains(id) {
                assert!(all[0].contains(customer));
            }
        }
        for (id, order, product) in &d.items {
            if all[2].contains(id) {
                assert!(all[1].contains(order) && all[3].contains(product));
            }
        }
    }

    #[test]
    fn a_cut_edge_is_not_followed_up() {
        let mut c = Closure::new(
            vec![node("t", &["id"])],
            vec![Edge {
                follow_up: false,
                ..edge(0, 0, "ref", "id")
            }],
        );
        c.add_row(0, &[Some("1"), Some("2"), Some("1")], Origin::Root, false)
            .unwrap();
        assert_eq!(c.next_request(), None);
        let (selected, pulled) = c.stats(0);
        assert_eq!((selected, pulled), (1, 0));
        assert!(!c.resolves(0, &vec![Part::Int(2)]));
        assert!(c.resolves(0, &vec![Part::Int(1)]));
    }

    #[test]
    fn the_limit_stops_a_closure() {
        let mut c = Closure::new(vec![node("t", &["id"])], vec![]);
        c.total = MAX_KEYS;
        assert_eq!(
            c.add_row(0, &[Some("1")], Origin::Root, false),
            Err(ClosureError::Limit)
        );
    }

    #[test]
    fn components_decide_what_is_constrained() {
        let c = Closure::new(
            vec![
                node("a", &["id"]),
                node("b", &["id"]),
                node("lonely", &["id"]),
            ],
            vec![edge(1, 0, "a_id", "id")],
        );
        assert_eq!(c.constrained(&[0]), vec![true, true, false]);
        assert_eq!(c.constrained(&[1]), vec![true, true, false]);
    }
}
