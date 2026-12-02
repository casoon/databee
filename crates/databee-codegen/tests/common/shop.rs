//! The order management design (customers, products, orders, invoices in another namespace).
#![allow(dead_code)]

use databee_changeset::{Changeset, apply_ops};
use databee_model::{Project, SeqIdGen};

pub const CHANGESET: &str = include_str!("../data/shop.changeset.json");

pub fn shop() -> Project {
    let changeset: Changeset = serde_json::from_str(CHANGESET).expect("shop changeset");
    let applied = apply_ops(&Project::new("shop"), &changeset.ops, &mut SeqIdGen::new())
        .unwrap_or_else(|d| panic!("{d:?}"));
    let mut project = applied.project;
    project.canonicalize();
    project
}
