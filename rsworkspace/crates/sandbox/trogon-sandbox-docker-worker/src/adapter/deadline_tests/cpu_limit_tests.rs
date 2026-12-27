use super::*;
use trogon_sandbox_contract::SandboxSpec;
use trogon_sandbox_protocol::{ResourceUnsupportedError, SizedResource};

use crate::support_tests::{lease_request_with, spec_parts};

/// A daemon that says it can set a CPU limit, and counts every container it is asked to create. A lease is refused by
/// the sizes the worker advertises, never by asking the daemon again.
#[derive(Default)]
pub(super) struct CountingEngine {
    pub(super) creates: AtomicUsize,
}

#[async_trait::async_trait]
impl DockerEngine for CountingEngine {
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        Ok(Some(image.to_owned()))
    }
    async fn create_and_start(&self, _: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        self.creates.fetch_add(1, Ordering::SeqCst);
        Err(refused("allocation"))
    }
    async fn inspect(&self, _: &str) -> Result<InspectStatus, DockerError> {
        Err(refused("container"))
    }
    async fn kill(&self, _: &str) -> Result<(), DockerError> {
        Err(refused("kill"))
    }
    async fn commit(&self, _: &str, _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("commit"))
    }
    async fn export_rootfs(&self, _: &str) -> Result<Vec<u8>, DockerError> {
        Err(refused("export"))
    }
    async fn import_rootfs(&self, _: &[u8], _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("import"))
    }
    async fn create_checkpoint_leave_running(&self, _: &str, _: &CheckpointCreateSpec) -> Result<(), DockerError> {
        Err(refused("checkpoint"))
    }
    async fn start_from_checkpoint(&self, _: &str, _: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        Err(refused("restore"))
    }
    async fn create_container_stopped(&self, _: ContainerRunSpec) -> Result<String, DockerError> {
        self.creates.fetch_add(1, Ordering::SeqCst);
        Err(refused("create"))
    }
    async fn list_by_labels(&self, _: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        Err(refused("list"))
    }
    async fn remove(&self, _: &str) -> Result<(), DockerError> {
        Err(refused("remove"))
    }
}

/// Leases a 1000 vCPU-millis spec on a worker that advertises `resources`, or the static profile when `None`.
async fn sized_lease(
    resources: Option<trogon_sandbox_contract::ResourceCapability>,
) -> Result<(anyhow::Error, usize), Box<dyn Error>> {
    let nats = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let engine = Arc::new(CountingEngine::default());
    let (mut provider, _) = provider_with(&api, nats.client().await, engine.clone()).await?;
    if let Some(resources) = resources {
        provider = provider.with_resources(resources);
    }
    let mut parts = spec_parts()?;
    parts.vcpu_millis = Some(1000);
    let req = lease_request_with("sized-lease", SandboxSpec::new(parts)?)?;
    let refused = provider
        .lease_locked(&req, &LeaseId::new("sized-lease"))
        .await
        .err()
        .ok_or("a sized lease must be refused")?;
    api.shutdown().await?;
    Ok((refused, engine.creates.load(Ordering::SeqCst)))
}

fn resource_refusal(error: &anyhow::Error) -> Option<SizedResource> {
    error
        .downcast_ref::<ResourceUnsupportedError>()
        .map(ResourceUnsupportedError::resource)
}

#[tokio::test]
async fn a_sized_lease_is_refused_when_the_worker_advertises_no_cpu_size() -> TestResult {
    for resources in [None, Some(crate::profile::resources(4, None, false))] {
        let (refused, creates) = sized_lease(resources).await?;
        assert_eq!(
            resource_refusal(&refused),
            Some(SizedResource::VcpuMillis),
            "{refused:#}"
        );
        assert_eq!(creates, 0, "nothing is created for a refused lease");
    }
    Ok(())
}
