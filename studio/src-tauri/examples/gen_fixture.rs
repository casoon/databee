//! Writes the fixture of the browser mock (`pnpm dev:mock`) from a real databee project:
//! the order design, built through changesets and read through the Studio session. With the
//! argument `mongodb` it writes the fixture of the imported MongoDB design instead.
//!
//! `cargo run --example gen_fixture > ../ui/src/lib/mock/fixture.json`
//! `cargo run --example gen_fixture mongodb > ../ui/src/lib/mock/fixture-mongodb.json`

use std::path::Path;

use databee_core::{Changeset, init};
use databee_studio_lib::session::Session;
use serde_json::{Value, json};

fn int(bits: u32) -> Value {
    json!({"kind": "int", "bits": bits})
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create directory");
    for entry in std::fs::read_dir(from).expect("read directory") {
        let path = entry.expect("directory entry").path();
        let target = to.join(path.file_name().expect("file name"));
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, target).expect("copy");
        }
    }
}

/// Prints what the mock serves for the project in `dir`.
/// `ddl` adds the generated script, for the dialect the mock's stand-in core cannot write.
fn print(session: &Session, dir: &Path, path: &str, ddl: bool) {
    let info = session.open(dir, |_| {}).expect("open");
    let mut out = json!({
        "project": {"path": path, "name": info.name, "revision": info.revision},
        "schema": session.schema_get().expect("schema"),
        "lint": session.lint().expect("lint").diagnostics,
        "layout": session.layout_get().expect("layout"),
        "auto": session.layout_auto().expect("auto"),
    });
    if ddl {
        out["ddl"] = json!(session.generate_ddl().expect("ddl"));
    }
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
}

fn main() {
    let tmp = std::env::temp_dir().join(format!("databee-studio-fixture-{}", std::process::id()));
    if std::env::args().nth(1).as_deref() == Some("mongodb") {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mongodb_model");
        let dir = tmp.join("shop-mongodb");
        copy(&fixture, &dir);
        print(&Session::default(), &dir, "/mock/shop-mongodb", true);
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    }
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

    print(&session, &dir, "/mock/orders", false);
    let _ = std::fs::remove_dir_all(&tmp);
}
