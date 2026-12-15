use super::*;

/// Lets the probe get as far as both of its containers, and records how each one is disposed of.
#[derive(Default)]
struct ProbeEngine {
    disposals: StdMutex<Vec<String>>,
}

#[async_trait::async_trait]
impl DockerEngine for ProbeEngine {
    async fn create_and_start(&self, _: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        Ok(ContainerStartResult {
            container_id: "probe-source".into(),
            port_endpoints: HashMap::new(),
        })
    }
    async fn inspect(&self, _: &str) -> Result<InspectStatus, DockerError> {
        Err(refused("container"))
    }
    async fn kill(&self, id: &str) -> Result<(), DockerError> {
        locked(&self.disposals).push(format!("kill {id}"));
        Ok(())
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
        Ok(())
    }
    async fn start_from_checkpoint(&self, _: &str, _: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        Ok(())
    }
    async fn create_container_stopped(&self, _: ContainerRunSpec) -> Result<String, DockerError> {
        Ok("probe-restored".into())
    }
    async fn list_by_labels(&self, _: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        Err(refused("list"))
    }
    async fn remove(&self, id: &str) -> Result<(), DockerError> {
        locked(&self.disposals).push(format!("remove {id}"));
        Ok(())
    }
}

#[tokio::test]
async fn the_checkpoint_probe_kills_its_containers_before_removing_them() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let engine = Arc::new(ProbeEngine::default());
    let (mut provider, _) = provider_with(&api, nats.client().await, engine.clone()).await?;

    let probed = provider.probe_live_checkpoint().await;

    assert!(probed.is_err(), "the fixture refuses the namespace check");
    assert_eq!(
        *locked(&engine.disposals),
        [
            "kill probe-restored",
            "remove probe-restored",
            "kill probe-source",
            "remove probe-source",
        ]
    );
    api.shutdown().await
}
