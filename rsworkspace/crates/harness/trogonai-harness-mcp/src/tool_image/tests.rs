use super::*;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

#[test]
fn a_malformed_image_beside_a_good_one_is_withheld_while_the_good_one_still_goes_out() {
    let content = vec![
        serde_json::json!({
            "type": "image",
            "data": "not-base64-at-all",
            "mimeType": "image/png"
        }),
        serde_json::json!({
            "type": "image",
            "data": PNG,
            "mimeType": "image/png"
        }),
    ];
    let images = extract(&content);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].data, PNG);
    assert_eq!(images[0].mime_type, "image/png");
}

#[test]
fn a_declared_type_that_does_not_match_the_bytes_is_withheld_beside_a_good_resource() {
    let content = vec![
        serde_json::json!({
            "type": "image",
            "data": PNG,
            "mimeType": "image/jpeg"
        }),
        serde_json::json!({
            "type": "resource",
            "resource": {
                "blob": PNG,
                "mimeType": "image/png"
            }
        }),
    ];
    let images = extract(&content);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime_type, "image/png");
}

#[test]
fn every_image_withheld_still_returns_an_empty_list_rather_than_failing() {
    let content = vec![serde_json::json!({
        "type": "image",
        "data": "not-base64-at-all",
        "mimeType": "image/png"
    })];
    assert!(extract(&content).is_empty());
}
