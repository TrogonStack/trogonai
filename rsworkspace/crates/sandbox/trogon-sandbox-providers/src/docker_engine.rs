use async_trait::async_trait;

use crate::{
    CheckpointCreateSpec, CheckpointRestoreSpec, ContainerRunSpec, ContainerStartResult, DockerError, InspectStatus,
};

#[async_trait]
pub trait DockerEngine: Send + Sync {
    /// Makes sure the daemon has `image`, pulling it when it does not.
    ///
    /// The Engine API never pulls on a create. Only callers that have already decided the image may run
    /// (admission and policy happen before the worker is asked to create anything) should call this,
    /// because it fetches from a registry. The default does nothing.
    async fn ensure_image(&self, _image: &str) -> Result<(), DockerError> {
        Ok(())
    }
    /// The daemon's immutable identity (`sha256:...`) for `image` under that exact
    /// reference, or `None` when the daemon does not have it. Unlike
    /// [`DockerEngine::ensure_image`], this never pulls: a local-only reference (an
    /// imported snapshot rootfs, for example) is served by no registry, so a missing
    /// answer must not fall back to one. An engine that cannot answer returns an error
    /// rather than guessing, so callers never mistake an engine failure for a missing
    /// image.
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError>;
    /// Whether the daemon can apply a CPU limit to the containers it creates. A daemon without the CPU CFS scheduler
    /// or the cgroup `cpu` controller (common on rootless Docker) refuses one, so its containers run without a limit
    /// and a caller must refuse work that asks for one. The default is `true`.
    async fn enforces_cpu_limit(&self) -> Result<bool, DockerError> {
        Ok(true)
    }
    async fn create_and_start(&self, spec: ContainerRunSpec) -> Result<ContainerStartResult, DockerError>;
    async fn inspect(&self, container_id: &str) -> Result<InspectStatus, DockerError>;
    /// Kills one container by id. A container that is gone or no longer running is not an error.
    async fn kill(&self, container_id: &str) -> Result<(), DockerError>;
    async fn commit(&self, container_id: &str, repo: &str, tag: &str) -> Result<String, DockerError>;
    async fn export_rootfs(&self, container_id: &str) -> Result<Vec<u8>, DockerError>;
    async fn import_rootfs(&self, tar: &[u8], repo: &str, tag: &str) -> Result<String, DockerError>;
    async fn create_checkpoint_leave_running(
        &self,
        container_id: &str,
        spec: &CheckpointCreateSpec,
    ) -> Result<(), DockerError>;
    async fn start_from_checkpoint(&self, container_id: &str, spec: &CheckpointRestoreSpec) -> Result<(), DockerError>;
    async fn create_container_stopped(&self, spec: ContainerRunSpec) -> Result<String, DockerError>;
    /// Creates the target for a live restore, including any runtime-specific offline mounts.
    async fn create_checkpoint_target(&self, spec: ContainerRunSpec) -> Result<String, DockerError> {
        self.create_container_stopped(spec).await
    }
    /// Ids of every container, running or not, whose label `key` equals `value`.
    async fn list_by_label(&self, key: &str, value: &str) -> Result<Vec<String>, DockerError> {
        self.list_by_labels(&[(key, value)]).await
    }
    /// Ids of every container, running or not, that carries every one of `labels` with its value.
    async fn list_by_labels(&self, labels: &[(&str, &str)]) -> Result<Vec<String>, DockerError>;
    /// Ids of every container matching `labels` before `deadline`.
    ///
    /// Callers with a reply budget pass their deadline so a slow listing cannot outlive it. The default bounds the
    /// listing call; engines that list in several requests bound each request by what is left of the deadline.
    async fn list_by_labels_until(
        &self,
        labels: &[(&str, &str)],
        deadline: tokio::time::Instant,
    ) -> Result<Vec<String>, DockerError> {
        tokio::time::timeout_at(deadline, self.list_by_labels(labels))
            .await
            .map_err(|_| DockerError::Api {
                operation: "list_containers",
                source: bollard::errors::Error::IOError {
                    err: std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "listing containers exceeded the cleanup deadline",
                    ),
                },
            })?
    }
    /// Force-removes one container by id. A container that is already gone is not an error.
    async fn remove(&self, container_id: &str) -> Result<(), DockerError>;
}
