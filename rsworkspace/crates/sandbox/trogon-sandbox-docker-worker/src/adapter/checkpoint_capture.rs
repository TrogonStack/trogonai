use super::*;
use crate::checkpoint::{PROCESS_DIR, filesystem, format::CheckpointFormat};
use bollard::models::ContainerConfig;
use bollard::query_parameters::{CommitContainerOptionsBuilder, RemoveImageOptionsBuilder};
use trogon_sandbox_providers::CheckpointCreateSpec;

impl DockerWorkerProvider {
    pub(crate) async fn checkpoint_container(
        &self,
        container: String,
        target: &SnapshotPushTarget,
        gate: tokio::sync::OwnedMutexGuard<()>,
    ) -> anyhow::Result<SnapshotReceipt> {
        self.require_live_checkpoint()?;
        let docker = self.docker.clone();
        let engine = self.inner.engine();
        // Finish thaw and cleanup even if the requesting task is cancelled. The
        // lease gate stays with the capture until the parent is running again.
        let (name, dir) = tokio::spawn(async move {
            let dir = crate::checkpoint::checkpoint_scratch_dir()?;
            let name = format!("trogon-chk-{}", crate::fresh_id::fresh_id());
            let process = dir.path().join(PROCESS_DIR);
            let spec = CheckpointCreateSpec {
                checkpoint_id: name.clone(),
                checkpoint_dir: process.to_str().context("invalid checkpoint directory")?.to_owned(),
            };
            let parent = docker
                .inspect_container(&container, None)
                .await?
                .image
                .context("source container image")?;
            let parent = docker.inspect_image(&parent).await?.id.context("source image ID")?;
            let parent = Digest::new(parent)?;
            docker
                .pause_container(&container)
                .await
                .context("freeze checkpoint source")?;
            let capture = async {
                engine
                    .create_checkpoint_leave_running(&container, &spec)
                    .await
                    .context("capture frozen processes")?;
                let options = CommitContainerOptionsBuilder::new()
                    .container(&container)
                    .pause(false)
                    .build();
                let image = docker
                    .commit_container(options, ContainerConfig::default())
                    .await
                    .context("commit frozen filesystem")?;
                anyhow::Ok(image.id)
            }
            .await;
            let thaw = docker
                .unpause_container(&container)
                .await
                .context("thaw checkpoint source");
            drop(gate);
            let image = match capture {
                Ok(image) => image,
                Err(error) => {
                    thaw.with_context(|| format!("checkpoint failed ({error:#}) and source thaw failed"))?;
                    return Err(error);
                }
            };
            let captured = async {
                thaw?;
                filesystem::capture(&docker, parent, &image, dir.path()).await
            }
            .await;
            let options = RemoveImageOptionsBuilder::new().noprune(true).build();
            let cleanup = docker.remove_image(&image, Some(options), None).await;
            if let Err(error) = captured {
                if let Err(cleanup) = cleanup {
                    tracing::warn!(%image, %cleanup, "failed to remove temporary checkpoint commit");
                }
                return Err(error);
            }
            cleanup.context("remove temporary checkpoint commit")?;
            anyhow::Ok((name, dir))
        })
        .await??;
        let data = tokio::task::spawn_blocking(move || gzip_checkpoint(&tar_checkpoint_dir(dir.path())?)).await??;
        let registry = if target.registry.is_empty() {
            self.default_registry.as_str()
        } else {
            target.registry.as_str()
        };
        let (artifact_ref, bytes) = crate::snapshot::push_checkpoint(
            &self.oci_client,
            registry,
            &target.repository,
            data,
            &name,
            CheckpointFormat::WritableLayer,
        )
        .await?;
        self.digest_cache.touch(artifact_ref.digest.clone());
        Ok(SnapshotReceipt {
            digest: artifact_ref.digest,
            bytes,
            artifact_type: ArtifactType::SandboxRootfsV1,
        })
    }
}
