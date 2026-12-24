use super::*;
use crate::checkpoint::{PROCESS_DIR, checkpoint_layer, filesystem, format::CheckpointFormat};
use bollard::models::ContainerConfig;
use bollard::query_parameters::{CommitContainerOptionsBuilder, RemoveImageOptionsBuilder};
use trogon_sandbox_providers::BoundedDocker;
use trogon_sandbox_providers::CheckpointCreateSpec;

use super::constants::THAW_ATTEMPTS;

/// The checkpoint source is still paused, so it can no longer run work.
#[derive(Debug, thiserror::Error)]
#[error("could not thaw checkpoint source {container}{}", capture_failure(.capture))]
pub(crate) struct SourceThawError {
    container: String,
    /// The capture failure that preceded the thaw, if there was one.
    capture: Option<anyhow::Error>,
    #[source]
    source: bollard::errors::Error,
}

fn capture_failure(capture: &Option<anyhow::Error>) -> String {
    capture
        .as_ref()
        .map(|error| format!(" after checkpoint failed: {error:#}"))
        .unwrap_or_default()
}

async fn thaw(docker: &bollard::Docker, container: &str) -> Result<(), bollard::errors::Error> {
    let mut attempt = 1;
    loop {
        match docker.bounded_unpause_container(container).await {
            Err(error) if attempt < THAW_ATTEMPTS => {
                tracing::warn!(%container, %error, attempt, "retrying checkpoint source thaw");
                tokio::time::sleep(std::time::Duration::from_millis(200 * u64::from(attempt))).await;
                attempt += 1;
            }
            result => return result,
        }
    }
}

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
            let source = docker.bounded_inspect_container(&container, None).await?;
            // An authority freeze already holds the source still. Capture it as is
            // and leave the thaw to that freeze's owner.
            let already_paused = source.state.and_then(|state| state.paused).unwrap_or(false);
            let parent = source.image.context("source container image")?;
            let parent = filesystem::checkpoint_parent(&docker, &parent).await?;
            if !already_paused {
                docker
                    .bounded_pause_container(&container)
                    .await
                    .context("freeze checkpoint source")?;
            }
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
                    .bounded_commit_container(options, ContainerConfig::default())
                    .await
                    .context("commit frozen filesystem")?;
                anyhow::Ok(image.id)
            }
            .await;
            let thawed = if already_paused {
                Ok(())
            } else {
                thaw(&docker, &container).await
            };
            drop(gate);
            let remove = |image: String| {
                let docker = docker.clone();
                async move {
                    let options = RemoveImageOptionsBuilder::new().noprune(true).build();
                    docker.bounded_remove_image(&image, Some(options), None).await
                }
            };
            let image = match (capture, thawed) {
                (capture, Ok(())) => capture?,
                (capture, Err(source)) => {
                    // Stop the source here so it cannot stay paused even if the
                    // requester is gone before its lease is retired.
                    if let Err(error) = engine.kill(&container).await {
                        tracing::warn!(%container, %error, "could not stop checkpoint source after failed thaw");
                    }
                    if let Ok(image) = &capture
                        && let Err(cleanup) = remove(image.clone()).await
                    {
                        tracing::warn!(%image, %cleanup, "failed to remove temporary checkpoint commit");
                    }
                    return Err(SourceThawError {
                        container,
                        capture: capture.err(),
                        source,
                    }
                    .into());
                }
            };
            let captured = filesystem::capture(&docker, parent, &image, dir.path()).await;
            // The capture already holds the layers, so a leftover commit must not
            // discard a consistent checkpoint.
            if let Err(cleanup) = remove(image.clone()).await {
                tracing::warn!(%image, %cleanup, "failed to remove temporary checkpoint commit");
            }
            captured?;
            anyhow::Ok((name, dir))
        })
        .await??;
        let keys = Arc::clone(&self.checkpoint_keys);
        let checkpoint = name.clone();
        let layer = tokio::task::spawn_blocking(move || {
            let mut layer = checkpoint_layer(gzip_checkpoint(&tar_checkpoint_dir(dir.path())?)?, &checkpoint);
            CheckpointFormat::WritableLayer.annotate(&mut layer.annotations);
            layer.data = keys.seal(std::mem::take(&mut layer.data), &mut layer.annotations)?;
            anyhow::Ok(layer)
        })
        .await??;
        let registry = if target.registry.is_empty() {
            self.default_registry.as_str()
        } else {
            target.registry.as_str()
        };
        let (artifact_ref, bytes) =
            crate::snapshot::push_checkpoint(&self.oci_client, registry, &target.repository, layer).await?;
        self.digest_cache.touch(artifact_ref.digest.clone());
        Ok(SnapshotReceipt {
            digest: artifact_ref.digest,
            bytes,
            artifact_type: ArtifactType::SandboxRootfsV1,
        })
    }
}
