use super::*;

#[test]
fn config_blob_matches_the_wasm_image_shape() {
    let json = serde_json::to_value(WasmConfig {
        created: constants::CREATED,
        author: "a",
        architecture: "wasm",
        os: "wasip2",
        layer_digests: vec!["sha256:ab".to_string()],
        component: ComponentInfo {
            exports: vec![HANDLER_INTERFACE],
            imports: Vec::new(),
        },
    })
    .expect("serializes");
    assert_eq!(json["architecture"], "wasm");
    assert_eq!(json["layerDigests"][0], "sha256:ab");
    assert_eq!(json["component"]["exports"][0], "wasi:http/handler@0.3.0");
}
