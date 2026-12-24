use super::*;
use serde_json::json;

#[test]
fn model_projection_sanitizes_nested_strings_without_masking_secrets() {
    let value = json!({
        "content": [
            "plain",
            {"token": "TOKEN=secret-value", "binary": "bad\0value"}
        ],
        "count": 3,
        "ready": true,
        "missing": null
    });
    let mut rendered = String::new();

    write_json_projection(&mut rendered, &value, false);

    let projected: Value = serde_json::from_str(&rendered).expect("projection is valid JSON");
    assert_eq!(projected["content"][0], "plain");
    assert_eq!(projected["content"][1]["token"], "TOKEN=secret-value");
    assert_eq!(
        projected["content"][1]["binary"],
        "binary or non-utf8 tool output omitted (9 bytes)"
    );
    assert_eq!(projected["count"], 3);
    assert_eq!(projected["ready"], true);
    assert_eq!(projected["missing"], Value::Null);
}

#[test]
fn diagnostic_projection_masks_string_values_but_not_object_keys() {
    let value = json!({
        "TOKEN=key-name": {
            "nested": ["TOKEN=secret-value"]
        }
    });
    let mut rendered = String::new();

    write_json_projection(&mut rendered, &value, true);

    let projected: Value = serde_json::from_str(&rendered).expect("projection is valid JSON");
    assert_eq!(projected["TOKEN=key-name"]["nested"][0], "TOKEN=[redacted]");
    assert!(projected.get("TOKEN=key-name").is_some());
}
