//! Writes the fixture of the browser mock (`pnpm dev:mock`) from a real databee project:
//! the order design, built through changesets and read through the Studio session.
//!
//! `cargo run --example gen_fixture > ../ui/src/lib/mock/fixture.json`

use databee_core::{Changeset, init};
use databee_studio_lib::session::Session;
use serde_json::{Value, json};

fn int(bits: u32) -> Value {
    json!({"kind": "int", "bits": bits})
}

fn main() {
    let tmp = std::env::temp_dir().join(format!("databee-studio-fixture-{}", std::process::id()));
    let dir = tmp.join("orders");
    init(&dir, Some("orders")).expect("init");
    let session = Session::default();
    let info = session.open(&dir, |_| {}).expect("open");
    let ops = json!([
        {"op": "add_namespace", "name": "public", "ref": "ns"},
        {"op": "add_enum", "namespace": "@ns", "name": "order_status",
         "values": ["new", "paid", "shipped", "cancelled"], "ref": "status"},
        {"op": "add_entity", "namespace": "@ns", "name": "customer", "ref": "customer",
         "fields": [
            {"name": "id", "type": int(64)},
            {"name": "email", "type": {"kind": "text", "max_len": 254}},
            {"name": "name", "type": {"kind": "text"}, "nullable": true},
            {"name": "created_at", "type": {"kind": "timestamp", "tz": true}, "default": "now()"}],
         "primary_key": ["id"]},
        {"op": "add_unique", "entity": "@customer", "fields": ["email"]},
        {"op": "add_entity", "namespace": "@ns", "name": "product", "ref": "product",
         "fields": [
            {"name": "id", "type": int(64)},
            {"name": "sku", "type": {"kind": "text", "max_len": 32}},
            {"name": "name", "type": {"kind": "text"}},
            {"name": "price", "type": {"kind": "decimal", "precision": 10, "scale": 2}}],
         "primary_key": ["id"]},
        {"op": "add_unique", "entity": "@product", "fields": ["sku"]},
        {"op": "add_entity", "namespace": "@ns", "name": "order", "ref": "order",
         "fields": [
            {"name": "id", "type": int(64)},
            {"name": "customer_id", "type": int(64)},
            {"name": "status", "type": {"kind": "enum", "type_id": "@status"}, "default": "'new'"},
            {"name": "placed_at", "type": {"kind": "timestamp", "tz": true}, "default": "now()"}],
         "primary_key": ["id"]},
        {"op": "add_foreign_key", "entity": "@order", "fields": ["customer_id"],
         "target_entity": "@customer"},
        {"op": "add_entity", "namespace": "@ns", "name": "order_item", "ref": "item",
         "fields": [
            {"name": "order_id", "type": int(64)},
            {"name": "line_no", "type": int(32)},
            {"name": "product_id", "type": int(64)},
            {"name": "quantity", "type": int(32)}],
         "primary_key": ["order_id", "line_no"]},
        {"op": "add_foreign_key", "entity": "@item", "fields": ["order_id"], "target_entity": "@order"},
        {"op": "add_foreign_key", "entity": "@item", "fields": ["product_id"], "target_entity": "@product"},
        // Without primary key and with a free-form column: gives the diagram findings to show.
        {"op": "add_entity", "namespace": "@ns", "name": "audit_log",
         "fields": [
            {"name": "at", "type": {"kind": "timestamp", "tz": true}},
            {"name": "message", "type": {"kind": "text"}}]}
    ]);
    let changeset: Changeset =
        serde_json::from_value(json!({"base_revision": info.revision, "ops": ops}))
            .expect("changeset");
    let report = session.apply_changeset(changeset).expect("apply");
    assert!(report.applied, "{:?}", report.diagnostics);

    let info = session.open(&dir, |_| {}).expect("reopen");
    let out = json!({
        "project": {"path": "/mock/orders", "name": info.name, "revision": info.revision},
        "schema": session.schema_get().expect("schema"),
        "lint": session.lint().expect("lint").diagnostics,
        "layout": session.layout_get().expect("layout"),
        "auto": session.layout_auto().expect("auto"),
    });
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
    let _ = std::fs::remove_dir_all(&tmp);
}
