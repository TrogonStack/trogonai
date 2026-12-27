mod support;

use std::collections::BTreeMap;

use support::{FakeRegistry, TestResult};
use trogon_sandbox_contract::ArtifactType;
use trogon_sandbox_oci::{Layer, OciMetrics, build_push_target};

fn layer(data: &[u8]) -> Layer {
    Layer {
        data: data.to_vec(),
        media_type: "application/octet-stream".into(),
        annotations: BTreeMap::new(),
    }
}

#[tokio::test]
async fn pushed_artifact_pulls_back_with_its_layers() -> TestResult {
    let registry = FakeRegistry::start().await?;
    let client = registry.client()?;
    let layers = vec![layer(b"first"), layer(b"second")];
    let mut annotations = BTreeMap::new();
    annotations.insert("fixture".to_string(), "value".to_string());
    let target = build_push_target(
        &registry.address,
        "snapshots/acme",
        ArtifactType::FirecrackerSnapshotV1,
        &layers,
        &annotations,
    )?;

    let receipt = client
        .push_artifact(&target, layers.clone(), annotations.clone())
        .await?;
    assert_eq!(receipt.manifest_digest, target.digest);
    assert_eq!(receipt.reference, target);

    let pulled = client.pull_artifact(&target).await?;
    assert_eq!(pulled.layers.len(), 2);
    assert_eq!(pulled.layers[0].data, b"first");
    assert_eq!(pulled.layers[1].data, b"second");
    assert_eq!(pulled.annotations, annotations);
    assert_eq!(pulled.manifest.digest, target.digest);
    assert_eq!(pulled.manifest.artifact_type, ArtifactType::FirecrackerSnapshotV1);
    Ok(())
}

#[tokio::test]
async fn a_manifest_read_once_pulls_a_layer_without_reading_it_again() -> TestResult {
    let registry = FakeRegistry::start().await?;
    let client = registry.client()?;
    let layers = vec![layer(b"payload")];
    let target = build_push_target(
        &registry.address,
        "snapshots/acme",
        ArtifactType::SandboxRootfsV1,
        &layers,
        &BTreeMap::new(),
    )?;
    client.push_artifact(&target, layers, BTreeMap::new()).await?;
    let manifest_reads = || {
        registry
            .requests()
            .into_iter()
            .filter(|request| request.starts_with("GET ") && request.contains("/manifests/"))
            .count()
    };
    let before = manifest_reads();

    let manifest = client.read_manifest(&target).await?;
    assert_eq!(manifest.summary().layer_annotations.len(), 1);
    let pulled = client.pull_layer(&manifest, 0).await?;

    assert_eq!(pulled.data, b"payload");
    assert_eq!(
        manifest_reads() - before,
        1,
        "the manifest was read again to pull a layer"
    );
    Ok(())
}

#[tokio::test]
async fn push_and_pull_record_metrics() -> TestResult {
    let registry = FakeRegistry::start().await?;
    let metrics = OciMetrics::new()?;
    let client = trogon_sandbox_oci::OciClient::with_metrics(
        trogon_sandbox_oci::OciClientConfig {
            insecure_registries: vec![registry.host()?],
            docker_config: trogon_sandbox_oci::DockerConfigSource::Disabled,
            ..Default::default()
        },
        Some(metrics.clone()),
    )?;
    let layers = vec![layer(b"payload")];
    let target = build_push_target(
        &registry.address,
        "metrics",
        ArtifactType::SandboxRootfsV1,
        &layers,
        &BTreeMap::new(),
    )?;
    client.push_artifact(&target, layers, BTreeMap::new()).await?;
    client.pull_artifact(&target).await?;
    let text = metrics.gather_text()?;
    assert!(text.contains("push_bytes_total"), "{text}");
    assert!(text.contains("pull_bytes_total"), "{text}");
    Ok(())
}

#[tokio::test]
async fn a_pushed_artifact_is_found_by_its_staging_tag_with_its_layer_annotations() -> TestResult {
    let registry = FakeRegistry::start().await?;
    let client = registry.client()?;
    let mut annotated = layer(b"checkpoint");
    annotated
        .annotations
        .insert("trogon.example.key-id".into(), "72cd6e8422c407fb".into());
    let layers = vec![layer(b"plain"), annotated];
    let target = build_push_target(
        &registry.address,
        "snapshots/acme",
        ArtifactType::SandboxRootfsV1,
        &layers,
        &BTreeMap::new(),
    )?;
    client.push_artifact(&target, layers, BTreeMap::new()).await?;

    let digests: Vec<_> = client
        .list_tags(&registry.host()?, "snapshots/acme")
        .await?
        .iter()
        .filter_map(|tag| trogon_sandbox_oci::digest_from_staging_tag(tag))
        .collect();
    assert_eq!(digests, std::slice::from_ref(&target.digest));

    let expected = vec![
        BTreeMap::new(),
        BTreeMap::from([("trogon.example.key-id".to_string(), "72cd6e8422c407fb".to_string())]),
    ];
    assert_eq!(client.head_manifest(&target).await?.layer_annotations, expected);
    assert_eq!(
        client.pull_artifact(&target).await?.manifest.layer_annotations,
        expected
    );
    Ok(())
}
