mod support;

use serde_json::{Value, json};
use support::{FakeRegistry, OCI_INDEX, OCI_MANIFEST, TestResult, amd64_config, image_ref, limits, put_image, sha256};
use trogon_sandbox_oci::OciError;

const REPOSITORY: &str = "acme/app";
const WASM_LAYER: &str = "application/wasm";
const GZIP_LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

fn platform_entry(digest: &str, size: usize, os: &str, architecture: &str) -> Value {
    json!({"mediaType": OCI_MANIFEST, "digest": digest, "size": size,
        "platform": {"os": os, "architecture": architecture}})
}

fn put_index(registry: &FakeRegistry, tag: &str, entries: Vec<Value>) -> TestResult {
    let raw = serde_json::to_vec(&json!({"schemaVersion": 2, "mediaType": OCI_INDEX, "manifests": entries}))?;
    registry.put_manifest(REPOSITORY, tag, OCI_INDEX, &raw);
    Ok(())
}

/// Stores a one-layer component image under `tag` and returns its manifest digest and size.
fn put_component(
    registry: &FakeRegistry,
    tag: &str,
    component: &[u8],
) -> Result<(String, usize), Box<dyn std::error::Error>> {
    let config = json!({"architecture": "wasm", "os": "wasip2", "rootfs": {"type": "layers", "diff_ids": []}});
    let (digest, raw) = put_image(registry, REPOSITORY, tag, &config, &[(WASM_LAYER, component)])?;
    Ok((digest, raw.len()))
}

#[tokio::test]
async fn an_index_resolves_to_its_wasm_entry_not_linux_amd64() -> TestResult {
    let registry = FakeRegistry::start().await?;
    let component = b"\0asm component bytes";
    let (linux, linux_size) = {
        let (digest, raw) = put_image(&registry, REPOSITORY, "linux", &amd64_config(), &[(GZIP_LAYER, b"tar")])?;
        (digest, raw.len())
    };
    let (wasm, wasm_size) = put_component(&registry, "wasm", component)?;
    put_index(
        &registry,
        "v1",
        vec![
            platform_entry(&linux, linux_size, "linux", "amd64"),
            platform_entry(&wasm, wasm_size, "wasip2", "wasm"),
        ],
    )?;

    let (bytes, digest) = registry
        .client()?
        .pull_wasm_component(&image_ref(&registry.address, "v1"), limits())
        .await?;

    assert_eq!(bytes, component);
    assert_eq!(digest.as_str(), wasm);
    assert_eq!(sha256(&bytes), sha256(component));
    Ok(())
}

#[tokio::test]
async fn an_index_without_a_wasm_entry_is_refused_by_name() -> TestResult {
    let registry = FakeRegistry::start().await?;
    let (linux, linux_size) = put_component(&registry, "linux", b"\0asm")?;
    put_index(
        &registry,
        "v1",
        vec![platform_entry(&linux, linux_size, "linux", "amd64")],
    )?;

    let result = registry
        .client()?
        .pull_wasm_component(&image_ref(&registry.address, "v1"), limits())
        .await;

    match result {
        Err(OciError::Config(message)) => assert!(message.contains("wasm"), "{message}"),
        other => return Err(format!("expected a config error naming wasm, got {other:?}").into()),
    }
    Ok(())
}
