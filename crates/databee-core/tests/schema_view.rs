//! `schema_get` on the imported MongoDB design: nested fields and dotted paths.

use std::path::Path;

use databee_core::layout::auto_layout;
use databee_core::schema_get;
use serde_json::Value;

fn by_name<'a>(list: &'a Value, name: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}`"))
}

#[test]
fn nested_fields_appear_with_types_and_dotted_paths() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/shop_mongodb_model");
    let schema = serde_json::to_value(schema_get(&dir).unwrap()).unwrap();
    assert_eq!(schema["dialect"], "mongodb");
    let orders = by_name(&schema["entities"], "orders");
    let fields = &orders["fields"];
    assert_eq!(by_name(fields, "_id")["type_text"], "objectId");
    assert_eq!(by_name(fields, "total")["type_text"], "decimal|double|int");
    assert!(by_name(fields, "_id").get("children").is_none());

    let items = by_name(fields, "items");
    assert_eq!(items["type_text"], "object[]");
    assert_eq!(
        by_name(&items["children"], "product_id")["type_text"],
        "objectId"
    );

    let shipping = by_name(fields, "shipping");
    assert_eq!(shipping["optional"], true);
    let address = by_name(&shipping["children"], "address");
    assert_eq!(by_name(&address["children"], "city")["type_text"], "text");

    let fk = by_name(&orders["foreign_keys"], "ref_orders_items_product_id");
    assert_eq!(fk["fields"], serde_json::json!(["items.product_id"]));
    assert_eq!(fk["target_entity"], "shop.products");
    assert_eq!(fk["target_fields"], serde_json::json!(["_id"]));
    assert_eq!(fk["meta"]["origin"], "inferred");

    // Room for the header and one row per field, nested ones included.
    let id = orders["id"].as_str().unwrap();
    let boxes = auto_layout(&dir).unwrap();
    let b = boxes.iter().find(|b| b.id.to_string() == id).unwrap();
    assert!(b.h >= 40 + 24 * 14 + 8, "{b:?}");
}
