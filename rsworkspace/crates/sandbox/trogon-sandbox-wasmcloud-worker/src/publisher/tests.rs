use oci_client::errors::OciDistributionError;
use tokio::net::TcpListener;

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

#[tokio::test]
async fn a_push_to_a_silent_registry_fails_once_it_is_idle() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let registry = listener.local_addr().expect("has an address").to_string();
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((connection, _)) = listener.accept().await {
            held.push(connection);
        }
    });
    let publisher = Publisher::with_idle_timeout(registry, Duration::from_secs(1));
    let component = ComposedComponent::from_validated(b"component".to_vec());

    let published = tokio::time::timeout(Duration::from_secs(20), publisher.publish("repo", &component)).await;
    silent.abort();

    let error = published
        .expect("the push gives up on its own")
        .expect_err("nothing was published");
    assert!(
        matches!(&error, PublishError::Push(OciDistributionError::RequestError(source)) if source.is_timeout()),
        "{error:?}"
    );
}
