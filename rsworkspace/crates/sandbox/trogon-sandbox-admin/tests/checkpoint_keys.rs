//! `snapshot checkpoint-keys` against a registry that serves tag lists and manifests.

use std::error::Error;

use serde_json::json;
use sha2::{Digest as _, Sha256};
use trogon_sandbox_admin::Console;
use trogon_sandbox_admin::snapshot::{CheckpointKeysRequest, checkpoint_key_report, checkpoint_keys};
use trogon_sandbox_contract::{ArtifactType, Digest, OciArtifactRef, TenantId};
use trogon_sandbox_docker_worker::{
    CHECKPOINT_LAYER_ANNOTATION, CheckpointKey, CheckpointKeyInventory, CheckpointSeal,
};
use trogon_sandbox_oci::{DockerConfigSource, OciClient, OciClientConfig, RegistryHost};
use trogon_sandbox_protocol::snapshot_repository_for_tenant;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn Error>>;

const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// A checkpoint manifest whose one layer was sealed under `key_id`.
fn checkpoint_manifest(key_id: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "artifactType": ArtifactType::SandboxRootfsV1.media_type(),
        "config": {
            "mediaType": "application/vnd.oci.empty.v1+json",
            "digest": sha256(b"{}"),
            "size": 2,
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
            "digest": sha256(b"sealed"),
            "size": 6,
            "annotations": {
                CHECKPOINT_LAYER_ANNOTATION: "true",
                "trogon.docker.checkpoint.encryption": "hkdf-sha256-aes-256-gcm-v1",
                "trogon.docker.checkpoint.key-id": key_id,
            },
        }],
    }))?)
}

#[tokio::test]
async fn checkpoints_are_listed_under_the_key_that_sealed_them() -> TestResult {
    let server = MockServer::start().await;
    let tenant: TenantId = "acme".parse()?;
    let repository = snapshot_repository_for_tenant(&tenant);
    let key = CheckpointKey::from_bytes(Zeroizing::new([1; 32]));
    let manifest = checkpoint_manifest(key.id())?;
    let digest = sha256(&manifest);
    let staging_tag = format!("sandbox-artifact-{}", digest.replace(':', "-"));

    Mock::given(method("GET"))
        .and(path(format!("/v2/{repository}/tags/list")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": repository,
            "tags": [staging_tag, "latest"],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v2/{repository}/manifests/{digest}")))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", OCI_MANIFEST)
                .insert_header("docker-content-digest", digest.as_str())
                .set_body_bytes(manifest),
        )
        .mount(&server)
        .await;
    // The tenant's legacy repository was never pushed to.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir()?;
    let key_file = dir.path().join("checkpoint.key");
    std::fs::write(&key_file, hex::encode([1u8; 32]))?;
    let registry: RegistryHost = server.address().to_string().parse()?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    {
        let mut console = Console::new(&mut out, &mut err);
        let client = OciClient::new(OciClientConfig {
            insecure_registries: vec![registry.clone()],
            docker_config: DockerConfigSource::Disabled,
            ..Default::default()
        })?;
        checkpoint_keys(
            &client,
            CheckpointKeysRequest {
                registry: registry.clone(),
                tenants: vec![tenant],
                repositories: Vec::new(),
                sealing_key_file: Some(key_file),
                decrypt_key_files: Vec::new(),
            },
            &mut console,
        )
        .await?;
    }

    let listed = String::from_utf8(out)?;
    assert_eq!(
        listed,
        format!(
            "key {} (sealing key, hkdf-sha256-aes-256-gcm-v1): 1 checkpoint(s)\n  {registry}/{repository}@{digest}\n",
            key.id()
        )
    );
    Ok(())
}

fn listed(hex: char) -> Result<OciArtifactRef, Box<dyn Error>> {
    Ok(OciArtifactRef {
        registry: "registry.test".to_owned(),
        repository: "snapshots/acme".to_owned(),
        digest: Digest::new(format!("sha256:{}", hex.to_string().repeat(64)))?,
        artifact_type: ArtifactType::SandboxRootfsV1,
    })
}

fn sealed(id: &str) -> CheckpointSeal {
    CheckpointSeal::Sealed {
        algorithm: "hkdf-sha256-aes-256-gcm-v1".to_owned(),
        key_id: Some(id.to_owned()),
    }
}

#[test]
fn each_key_id_is_named_for_the_role_the_workers_give_it() -> TestResult {
    let inventory = CheckpointKeyInventory {
        checkpoints: [
            (CheckpointSeal::Unencrypted, vec![listed('a')?]),
            (sealed("new"), vec![listed('b')?]),
            (sealed("old"), vec![listed('c')?]),
            (sealed("lost"), vec![listed('d')?]),
        ]
        .into_iter()
        .collect(),
        unreadable: vec![(listed('e')?, "manifest unknown".to_owned())],
    };

    let report = checkpoint_key_report(&inventory, Some("new"), &["old".to_owned()]);

    for line in [
        "unencrypted: 1 checkpoint(s)",
        "key new (sealing key, hkdf-sha256-aes-256-gcm-v1): 1 checkpoint(s)",
        "key old (decrypt-only key, hkdf-sha256-aes-256-gcm-v1): 1 checkpoint(s)",
        "key lost (key not configured, hkdf-sha256-aes-256-gcm-v1): 1 checkpoint(s)",
        "unreadable: 1 artifact(s), which may be checkpoints",
    ] {
        assert!(
            report.iter().any(|listed| listed == line),
            "{line} missing from {report:?}"
        );
    }
    assert!(report.contains(&format!("  {}: manifest unknown", listed('e')?.allowlist_string())));
    Ok(())
}

#[test]
fn an_empty_registry_says_so() {
    assert_eq!(
        checkpoint_key_report(&CheckpointKeyInventory::default(), None, &[]),
        ["no checkpoints found"]
    );
}
