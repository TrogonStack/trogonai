//! A throwaway OCI registry container, shared by the tests that push to and pull from a real registry.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::process::Command;
use trogon_sandbox_contract::{ArtifactType, OciArtifactRef};
use trogon_sandbox_oci::{Layer, OciClient, OciClientConfig, RegistryHost, build_push_target};
use trogon_std::{ContainerFixtureError, DockerContainer};

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

const IMAGE: &str = "ghcr.io/project-zot/zot:v2.1.8";
const PORT: u16 = 5000;

/// A registry container that is removed when dropped, even when the test fails.
pub struct Registry {
    _container: DockerContainer,
    pub address: String,
}

impl Registry {
    pub async fn start() -> Result<Self, ContainerFixtureError> {
        let started = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--publish",
                &format!("127.0.0.1::{PORT}"),
                IMAGE,
            ])
            .output()
            .await;
        let container = DockerContainer::from_run("the registry", started)?;
        let address = container.published_address(PORT)?;
        let client = reqwest::Client::new();
        for _ in 0..240 {
            if let Ok(response) = client.get(format!("http://{address}/v2/")).send().await
                && response.status().is_success()
            {
                return Ok(Self {
                    _container: container,
                    address,
                });
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(ContainerFixtureError::new(format_args!(
            "the registry did not become ready at {address}"
        )))
    }

    pub fn host(&self) -> Boxed<RegistryHost> {
        Ok(RegistryHost::new(self.address.as_str())?)
    }

    pub fn client(&self) -> Boxed<OciClient> {
        Ok(OciClient::new(OciClientConfig {
            insecure_registries: vec![self.host()?],
            ..Default::default()
        })?)
    }

    /// Pushes a rootfs snapshot whose manifest carries `annotations`, as a worker export would.
    pub async fn push_snapshot(
        &self,
        repository: &str,
        annotations: &BTreeMap<String, String>,
    ) -> Boxed<OciArtifactRef> {
        let layers = vec![Layer {
            data: b"fixture snapshot payload".to_vec(),
            media_type: ArtifactType::SandboxRootfsV1.media_type().to_string(),
            annotations: Default::default(),
        }];
        let subject = build_push_target(
            &self.address,
            repository,
            ArtifactType::SandboxRootfsV1,
            &layers,
            annotations,
        )?;
        self.client()?
            .push_artifact(&subject, layers, annotations.clone())
            .await?;
        Ok(subject)
    }
}
