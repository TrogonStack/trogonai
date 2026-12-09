//! Runs a registry container through Docker, so it is ignored by default:
//!
//! ```text
//! cargo test -p trogon-sandbox-snapshot-builder --lib security::attach -- --ignored
//! ```

use std::net::TcpListener;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use trogon_sandbox_contract::{ArtifactType, OciArtifactRef};
use trogon_sandbox_oci::{Layer, OciClient, OciClientConfig, RegistryHost, build_push_target};

use super::{attach_sbom, attach_scan_report};

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

const REGISTRY_IMAGE: &str = "ghcr.io/project-zot/zot:v2.1.8";
const REPOSITORY: &str = "snapshots/security/attach";

/// A registry container that is removed when dropped, even when the test fails.
struct Registry {
    container: String,
    address: String,
}

impl Registry {
    async fn start() -> Boxed<Self> {
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let output = Command::new("docker")
            .args(["run", "-d", "--rm", "-p", &format!("{port}:5000"), REGISTRY_IMAGE])
            .output()
            .await?;
        if !output.status.success() {
            return Err(format!("docker run failed: {}", String::from_utf8_lossy(&output.stderr)).into());
        }
        let registry = Self {
            container: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            address: format!("127.0.0.1:{port}"),
        };
        let probe = reqwest::Client::new();
        for _ in 0..240 {
            if let Ok(response) = probe.get(format!("http://{}/v2/", registry.address)).send().await
                && response.status().is_success()
            {
                return Ok(registry);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(format!("the registry did not become ready at {}", registry.address).into())
    }

    fn client(&self) -> Boxed<OciClient> {
        Ok(OciClient::new(OciClientConfig {
            insecure_registries: vec![RegistryHost::new(self.address.as_str())?],
            ..Default::default()
        })?)
    }

    async fn push_snapshot(&self, oci: &OciClient) -> Boxed<OciArtifactRef> {
        let layers = vec![Layer {
            data: b"fixture snapshot payload".to_vec(),
            media_type: ArtifactType::SandboxRootfsV1.media_type().to_string(),
            annotations: Default::default(),
        }];
        let subject = build_push_target(
            &self.address,
            REPOSITORY,
            ArtifactType::SandboxRootfsV1,
            &layers,
            &Default::default(),
        )?;
        oci.push_artifact(&subject, layers, Default::default()).await?;
        Ok(subject)
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.container])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[tokio::test]
#[ignore = "requires docker to run a registry container"]
async fn a_rerun_pipeline_attaches_each_report_once() -> Boxed<()> {
    let registry = Registry::start().await?;
    let oci = registry.client()?;
    let subject = registry.push_snapshot(&oci).await?;

    // A release delivered again reruns the pipeline, and each run's reports differ.
    attach_scan_report(&oci, &subject, br#"{"run":1}"#).await?;
    attach_sbom(&oci, &subject, br#"{"run":1}"#).await?;
    attach_scan_report(&oci, &subject, br#"{"run":2}"#).await?;
    attach_sbom(&oci, &subject, br#"{"run":2}"#).await?;

    let mut kinds: Vec<_> = oci
        .list_referrers(&subject)
        .await?
        .into_iter()
        .map(|referrer| referrer.artifact_type.media_type().to_string())
        .collect();
    kinds.sort();
    let mut expected = vec![
        ArtifactType::ScanReportV1.media_type().to_string(),
        ArtifactType::SbomV1.media_type().to_string(),
    ];
    expected.sort();
    assert_eq!(kinds, expected);
    Ok(())
}
