use super::*;
use tokio::task::JoinHandle;
use trogon_sandbox_contract::SnapshotExportError;
use trogon_sandbox_providers::BoundedDocker;
use trogon_sandbox_providers::{DockerEngine, DockerError};

/// Podman's forced removal waits out the 10 s stop timeout for a PID 1 that ignores SIGTERM, as the
/// probe's `sleep` does, so kill it first.
async fn remove_probe_container(engine: &dyn DockerEngine, id: &str) -> Result<(), DockerError> {
    // A failed kill leaves the forced removal to stop the container and report.
    let _ = engine.kill(id).await;
    engine.remove(id).await
}

/// What a live checkpoint probe result advertises.
pub(crate) fn capability_support(passed: bool) -> CapabilitySupport {
    if passed {
        CapabilitySupport::Supported
    } else {
        CapabilitySupport::Unsupported
    }
}

impl DockerWorkerProvider {
    pub fn live_checkpoint_support(&self) -> CapabilitySupport {
        capability_support(*self.live_checkpoint.borrow())
    }

    /// Follows the live checkpoint probe result, so a heartbeat can advertise a change as soon as it happens.
    pub fn watch_live_checkpoint(&self) -> tokio::sync::watch::Receiver<bool> {
        self.live_checkpoint.subscribe()
    }

    /// Records the probe result, waking watchers only when it changes.
    fn set_live_checkpoint(&self, passed: bool) {
        self.live_checkpoint
            .send_if_modified(|current| std::mem::replace(current, passed) != passed);
    }

    pub(super) fn require_live_checkpoint(&self) -> anyhow::Result<()> {
        if !self.live_checkpoint_support().is_supported() {
            return Err(SnapshotExportError::Unsupported {
                message: "this Docker worker has not passed its live checkpoint restore probe".into(),
            }
            .into());
        }
        Ok(())
    }

    /// Runs the live checkpoint probe without making the caller wait for it. The worker serves, and its heartbeat
    /// reports no live checkpoint support, until the probe passes. Live forks are refused until then.
    pub fn spawn_live_checkpoint_probe(self: &Arc<Self>) -> JoinHandle<()> {
        let provider = Arc::clone(self);
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            match provider.probe_live_checkpoint().await {
                Ok(()) => info!(
                    elapsed = ?started.elapsed(),
                    supported = provider.live_checkpoint_support().is_supported(),
                    "Docker live checkpoint probe finished"
                ),
                Err(error) => warn!(error = %format!("{error:#}"), "Docker live checkpoint unavailable"),
            }
        })
    }

    /// Exercise the configured runtime and hardening before offering live forks.
    pub async fn probe_live_checkpoint(&self) -> anyhow::Result<()> {
        self.set_live_checkpoint(false);
        if self.docker.bounded_info().await?.experimental_build != Some(true) {
            return Ok(());
        }

        let dir = crate::checkpoint::checkpoint_scratch_dir()?;
        let checkpoint_dir = dir.path().to_str().context("checkpoint probe path is not UTF-8")?;
        let name = format!("trogon-checkpoint-probe-{}", crate::fresh_id::fresh_id());
        let hardening = self.inner.hardening().clone();
        let (cap_add, cap_drop) = hardening.capability_sets(&[]);
        let mut spec = ContainerRunSpec {
            name: name.clone(),
            image: self.default_image.clone(),
            memory_mib: 128,
            cpu: 1.0,
            disk_mib: None,
            env: vec![],
            binds: vec![],
            network_mode: "none".into(),
            entrypoint_override: Some(vec!["sleep".into()]),
            cmd_override: Some(vec!["inf".into()]),
            working_dir: None,
            user: self.inner.default_user().map(String::from),
            cap_add,
            cap_drop,
            exposed_ports: vec![],
            hardening,
            labels: self.inner.owner_labels("checkpoint-probe", None, None),
        };
        let engine = self.inner.engine();
        // The Engine API never pulls on a create, and the operator chose this image, so fetch it the way the warm
        // pool does. Otherwise a daemon that has not run the image yet fails the probe until the worker restarts.
        engine
            .ensure_image(&spec.image)
            .await
            .context("checkpoint probe image pull failed")?;
        let source = engine.create_and_start(spec.clone()).await?.container_id;
        // A cold start of the target cannot pass the PID 1 check.
        spec.name.push_str("-restore");
        spec.entrypoint_override = Some(vec!["false".into()]);
        let result = async {
            self.inner.checkpoint_running(&source, &name, checkpoint_dir).await?;
            let restored = self.inner.restore_from_checkpoint(spec, &name, checkpoint_dir).await?;
            let verification = async {
                let source_ns = self.probe_process_namespace(&source).await?;
                let restored_ns = self.probe_process_namespace(&restored).await?;
                anyhow::ensure!(
                    source_ns != restored_ns,
                    "restored container shares the source network namespace"
                );
                Ok::<(), anyhow::Error>(())
            }
            .await;
            remove_probe_container(engine.as_ref(), &restored).await?;
            verification
        }
        .await;
        remove_probe_container(engine.as_ref(), &source).await?;
        result?;
        self.set_live_checkpoint(true);
        Ok(())
    }

    async fn probe_process_namespace(&self, container: &str) -> anyhow::Result<Vec<u8>> {
        let command =
            r#"test "$(cat /proc/1/comm)" = sleep && test "$(ls /sys/class/net)" = lo && readlink /proc/1/ns/net"#;
        let out = Self::exec_collect(
            &self.docker,
            container,
            vec!["sh".into(), "-c".into(), command.into()],
            None,
            &Default::default(),
            ExecStdin::None,
            None,
            None,
            None,
            OutputRetention::Buffer,
        )
        .await?;
        anyhow::ensure!(
            out.exit_code == 0 && !out.stdout.is_empty(),
            "checkpoint probe could not verify PID 1 and its offline network namespace"
        );
        Ok(out.stdout)
    }
}
