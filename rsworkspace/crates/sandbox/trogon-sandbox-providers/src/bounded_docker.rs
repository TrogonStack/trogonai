//! bollard's unary calls, each failing instead of hanging when the daemon stops answering.
//!
//! bollard's client timeout ends when the response headers arrive, and it then collects the reply, or an error body,
//! with no deadline. It does so inside the crate, and its custom transport has to return hyper's own `Incoming`
//! body, so the deadline cannot be set on the client and is set on each call here instead. Call these in place of
//! the `Docker` method of the same name. A call that runs out of time, waiting for either the headers or the body,
//! fails with a `TimedOut` [`bollard::errors::Error::IOError`] that carries [`crate::DockerError::StreamStalled`],
//! which names the call and its deadline.

use std::future::Future;

use bollard::auth::DockerCredentials;
use bollard::container::{Checkpoint, CreateCheckpointOptions, ListCheckpointsOptions};
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{
    ContainerConfig, ContainerCreateBody, ContainerCreateResponse, ContainerInspectResponse, ContainerStatsResponse,
    ContainerSummary, ExecConfig, ExecInspectResponse, FilesystemChange, IdResponse, ImageDeleteResponseItem,
    ImageInspect, ImageSummary, SystemInfo, Volume, VolumeCreateRequest, VolumeListResponse,
};
use bollard::query_parameters::{
    CommitContainerOptions, CreateContainerOptions, InspectContainerOptions, KillContainerOptions,
    ListContainersOptions, ListImagesOptions, ListVolumesOptions, RemoveContainerOptions, RemoveImageOptions,
    RemoveVolumeOptions, ResizeExecOptions, StartContainerOptions, StatsOptionsBuilder, UploadToContainerOptions,
};
use bollard::{Docker, body_full};
use bytes::Bytes;
use futures::StreamExt;

use crate::DockerError;
use crate::idle_deadline::within_idle;

type Reply<T> = Result<T, Error>;

/// One idle period for the response headers, which bollard enforces itself, and one for the body.
async fn reply<T>(docker: &Docker, operation: &'static str, call: impl Future<Output = Reply<T>>) -> Reply<T> {
    let stalled = match within_idle(call, operation, docker.timeout() * 2).await {
        // bollard's own timeout on the headers names neither the call nor the deadline.
        Ok(Err(Error::RequestTimeoutError)) => DockerError::StreamStalled {
            operation,
            idle: docker.timeout(),
        },
        Ok(reply) => return reply,
        Err(stalled) => stalled,
    };
    Err(Error::IOError {
        err: std::io::Error::new(std::io::ErrorKind::TimedOut, stalled),
    })
}

/// See the [module](self) docs.
pub trait BoundedDocker {
    fn bounded_commit_container(
        &self,
        options: CommitContainerOptions,
        config: ContainerConfig,
    ) -> impl Future<Output = Reply<IdResponse>> + Send;
    fn bounded_container_changes(
        &self,
        container: &str,
    ) -> impl Future<Output = Reply<Option<Vec<FilesystemChange>>>> + Send;
    fn bounded_create_checkpoint(
        &self,
        container: &str,
        options: CreateCheckpointOptions,
    ) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_create_container(
        &self,
        options: Option<CreateContainerOptions>,
        config: ContainerCreateBody,
    ) -> impl Future<Output = Reply<ContainerCreateResponse>> + Send;
    fn bounded_create_exec(
        &self,
        container: &str,
        config: impl Into<ExecConfig> + Send,
    ) -> impl Future<Output = Reply<CreateExecResults>> + Send;
    fn bounded_create_volume(&self, config: VolumeCreateRequest) -> impl Future<Output = Reply<Volume>> + Send;
    fn bounded_info(&self) -> impl Future<Output = Reply<SystemInfo>> + Send;
    fn bounded_inspect_container(
        &self,
        container: &str,
        options: Option<InspectContainerOptions>,
    ) -> impl Future<Output = Reply<ContainerInspectResponse>> + Send;
    fn bounded_inspect_exec(&self, exec: &str) -> impl Future<Output = Reply<ExecInspectResponse>> + Send;
    fn bounded_inspect_image(&self, image: &str) -> impl Future<Output = Reply<ImageInspect>> + Send;
    fn bounded_inspect_volume(&self, volume: &str) -> impl Future<Output = Reply<Volume>> + Send;
    fn bounded_kill_container(
        &self,
        container: &str,
        options: Option<KillContainerOptions>,
    ) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_list_checkpoints(
        &self,
        container: &str,
        options: Option<ListCheckpointsOptions>,
    ) -> impl Future<Output = Reply<Vec<Checkpoint>>> + Send;
    fn bounded_list_containers(
        &self,
        options: Option<ListContainersOptions>,
    ) -> impl Future<Output = Reply<Vec<ContainerSummary>>> + Send;
    fn bounded_list_images(
        &self,
        options: Option<ListImagesOptions>,
    ) -> impl Future<Output = Reply<Vec<ImageSummary>>> + Send;
    fn bounded_list_volumes(
        &self,
        options: Option<ListVolumesOptions>,
    ) -> impl Future<Output = Reply<VolumeListResponse>> + Send;
    fn bounded_negotiate_version(&self) -> impl Future<Output = Reply<Docker>> + Send;
    fn bounded_pause_container(&self, container: &str) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_remove_container(
        &self,
        container: &str,
        options: Option<RemoveContainerOptions>,
    ) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_remove_image(
        &self,
        image: &str,
        options: Option<RemoveImageOptions>,
        credentials: Option<DockerCredentials>,
    ) -> impl Future<Output = Reply<Vec<ImageDeleteResponseItem>>> + Send;
    fn bounded_remove_volume(
        &self,
        volume: &str,
        options: Option<RemoveVolumeOptions>,
    ) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_resize_exec(
        &self,
        exec: &str,
        options: impl Into<ResizeExecOptions> + Send,
    ) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_start_container(
        &self,
        container: &str,
        options: Option<StartContainerOptions>,
    ) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_start_exec(
        &self,
        exec: &str,
        options: Option<StartExecOptions>,
    ) -> impl Future<Output = Reply<StartExecResults>> + Send;
    fn bounded_unpause_container(&self, container: &str) -> impl Future<Output = Reply<()>> + Send;
    fn bounded_upload_to_container(
        &self,
        container: &str,
        options: Option<UploadToContainerOptions>,
        tar: Bytes,
    ) -> impl Future<Output = Reply<()>> + Send;
    /// One sample of a container's resource use, or `None` when the daemon sends none.
    fn bounded_one_shot_stats(
        &self,
        container: &str,
    ) -> impl Future<Output = Reply<Option<ContainerStatsResponse>>> + Send;
}

#[allow(clippy::disallowed_methods, reason = "each call here runs under a deadline")]
impl BoundedDocker for Docker {
    fn bounded_commit_container(
        &self,
        options: CommitContainerOptions,
        config: ContainerConfig,
    ) -> impl Future<Output = Reply<IdResponse>> + Send {
        reply(self, "commit container", self.commit_container(options, config))
    }

    fn bounded_container_changes(
        &self,
        container: &str,
    ) -> impl Future<Output = Reply<Option<Vec<FilesystemChange>>>> + Send {
        reply(self, "container changes", self.container_changes(container))
    }

    fn bounded_create_checkpoint(
        &self,
        container: &str,
        options: CreateCheckpointOptions,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "create checkpoint", self.create_checkpoint(container, options))
    }

    fn bounded_create_container(
        &self,
        options: Option<CreateContainerOptions>,
        config: ContainerCreateBody,
    ) -> impl Future<Output = Reply<ContainerCreateResponse>> + Send {
        reply(self, "create container", self.create_container(options, config))
    }

    fn bounded_create_exec(
        &self,
        container: &str,
        config: impl Into<ExecConfig> + Send,
    ) -> impl Future<Output = Reply<CreateExecResults>> + Send {
        reply(self, "create exec", self.create_exec(container, config))
    }

    fn bounded_create_volume(&self, config: VolumeCreateRequest) -> impl Future<Output = Reply<Volume>> + Send {
        reply(self, "create volume", self.create_volume(config))
    }

    fn bounded_info(&self) -> impl Future<Output = Reply<SystemInfo>> + Send {
        reply(self, "info", self.info())
    }

    fn bounded_inspect_container(
        &self,
        container: &str,
        options: Option<InspectContainerOptions>,
    ) -> impl Future<Output = Reply<ContainerInspectResponse>> + Send {
        reply(self, "inspect container", self.inspect_container(container, options))
    }

    fn bounded_inspect_exec(&self, exec: &str) -> impl Future<Output = Reply<ExecInspectResponse>> + Send {
        reply(self, "inspect exec", self.inspect_exec(exec))
    }

    fn bounded_inspect_image(&self, image: &str) -> impl Future<Output = Reply<ImageInspect>> + Send {
        reply(self, "inspect image", self.inspect_image(image))
    }

    fn bounded_inspect_volume(&self, volume: &str) -> impl Future<Output = Reply<Volume>> + Send {
        reply(self, "inspect volume", self.inspect_volume(volume))
    }

    fn bounded_kill_container(
        &self,
        container: &str,
        options: Option<KillContainerOptions>,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "kill container", self.kill_container(container, options))
    }

    fn bounded_list_checkpoints(
        &self,
        container: &str,
        options: Option<ListCheckpointsOptions>,
    ) -> impl Future<Output = Reply<Vec<Checkpoint>>> + Send {
        reply(self, "list checkpoints", self.list_checkpoints(container, options))
    }

    fn bounded_list_containers(
        &self,
        options: Option<ListContainersOptions>,
    ) -> impl Future<Output = Reply<Vec<ContainerSummary>>> + Send {
        reply(self, "list containers", self.list_containers(options))
    }

    fn bounded_list_images(
        &self,
        options: Option<ListImagesOptions>,
    ) -> impl Future<Output = Reply<Vec<ImageSummary>>> + Send {
        reply(self, "list images", self.list_images(options))
    }

    fn bounded_list_volumes(
        &self,
        options: Option<ListVolumesOptions>,
    ) -> impl Future<Output = Reply<VolumeListResponse>> + Send {
        reply(self, "list volumes", self.list_volumes(options))
    }

    fn bounded_negotiate_version(&self) -> impl Future<Output = Reply<Docker>> + Send {
        reply(self, "negotiate version", self.clone().negotiate_version())
    }

    fn bounded_pause_container(&self, container: &str) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "pause container", self.pause_container(container))
    }

    fn bounded_remove_container(
        &self,
        container: &str,
        options: Option<RemoveContainerOptions>,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "remove container", self.remove_container(container, options))
    }

    fn bounded_remove_image(
        &self,
        image: &str,
        options: Option<RemoveImageOptions>,
        credentials: Option<DockerCredentials>,
    ) -> impl Future<Output = Reply<Vec<ImageDeleteResponseItem>>> + Send {
        reply(self, "remove image", self.remove_image(image, options, credentials))
    }

    fn bounded_remove_volume(
        &self,
        volume: &str,
        options: Option<RemoveVolumeOptions>,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "remove volume", self.remove_volume(volume, options))
    }

    fn bounded_resize_exec(
        &self,
        exec: &str,
        options: impl Into<ResizeExecOptions> + Send,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "resize exec", self.resize_exec(exec, options))
    }

    fn bounded_start_container(
        &self,
        container: &str,
        options: Option<StartContainerOptions>,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "start container", self.start_container(container, options))
    }

    fn bounded_start_exec(
        &self,
        exec: &str,
        options: Option<StartExecOptions>,
    ) -> impl Future<Output = Reply<StartExecResults>> + Send {
        reply(self, "start exec", self.start_exec(exec, options))
    }

    fn bounded_unpause_container(&self, container: &str) -> impl Future<Output = Reply<()>> + Send {
        reply(self, "unpause container", self.unpause_container(container))
    }

    fn bounded_upload_to_container(
        &self,
        container: &str,
        options: Option<UploadToContainerOptions>,
        tar: Bytes,
    ) -> impl Future<Output = Reply<()>> + Send {
        reply(
            self,
            "upload to container",
            self.upload_to_container(container, options, body_full(tar)),
        )
    }

    fn bounded_one_shot_stats(
        &self,
        container: &str,
    ) -> impl Future<Output = Reply<Option<ContainerStatsResponse>>> + Send {
        let options = StatsOptionsBuilder::default().stream(false).one_shot(true).build();
        let mut samples = self.stats(container, Some(options));
        reply(self, "one-shot stats", async move { samples.next().await.transpose() })
    }
}

#[cfg(test)]
mod tests;
