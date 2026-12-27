use std::path::PathBuf;

use crate::{EgressRulesError, ProxyUidWorkloadError, VaultBindingError, VolumeCacheError};

/// Failures of the Docker engine adapter and the local Docker provider.
#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error("failed to connect to Docker socket")]
    Connect(#[source] bollard::errors::Error),
    #[error("{operation} failed")]
    Api {
        operation: &'static str,
        #[source]
        source: bollard::errors::Error,
    },
    #[error("{operation} sent no data for {idle:?}")]
    StreamStalled {
        operation: &'static str,
        idle: std::time::Duration,
    },
    #[error("container state missing")]
    ContainerStateMissing,
    #[error("wait_container returned no result")]
    WaitReturnedNothing,
    #[error("create checkpoint dir {dir}")]
    CheckpointDir {
        dir: String,
        #[source]
        source: std::io::Error,
    },
    #[error("checkpoint {checkpoint_id} not visible after create")]
    CheckpointNotVisible { checkpoint_id: String },
    #[error("live checkpoints require a local Docker unix socket and a shared daemon filesystem")]
    CheckpointDaemonNotLocal,
    #[error("Docker did not report an absolute data root")]
    CheckpointDataRoot,
    #[error("invalid container ID or checkpoint name")]
    CheckpointIdentifier,
    #[error("prepare offline network files for checkpoint restore")]
    CheckpointNetworkFiles(#[source] std::io::Error),
    #[error("stage checkpoint files for restore")]
    CheckpointStage(#[source] std::io::Error),
    #[error("checkpoint staging task failed")]
    CheckpointStageTask(#[source] tokio::task::JoinError),
    #[error("could not lock Docker checkpoint start")]
    CheckpointStartLock(#[source] std::io::Error),
    #[error("could not enable loopback in restored Docker network namespace")]
    CheckpointLoopback(#[source] std::io::Error),
    #[error("encode checkpoint start query")]
    CheckpointQuery(#[source] serde_urlencoded::ser::Error),
    #[error("build checkpoint start request")]
    CheckpointRequestBuild(#[source] http::Error),
    #[error("timed out starting container from checkpoint")]
    CheckpointTimeout(#[source] tokio::time::error::Elapsed),
    #[error("checkpoint start request failed")]
    CheckpointRequest(#[source] hyper_util::client::legacy::Error),
    #[error("checkpoint start failed ({status}): {body}")]
    CheckpointRejected { status: http::StatusCode, body: String },
    #[error("sandbox spec cannot set both clone and host_mount")]
    CloneAndHostMount,
    #[error("privileged workloads require K8sMicroVm or KubeVirt; LocalDocker only provides Container-tier isolation")]
    PrivilegedUnsupported,
    #[error("NatsKv SecretRef is not supported in LocalDockerProvider; use Literal for local testing")]
    NatsKvSecretUnsupported,
    #[error("clone_url must contain ://")]
    CloneUrlMissingScheme,
    #[error("git {command} failed")]
    GitSpawn {
        command: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("git {command} failed: {stderr}")]
    GitFailed { command: &'static str, stderr: String },
    #[error("{what} path is not valid utf-8: {path:?}")]
    NonUtf8Path { what: &'static str, path: PathBuf },
    #[error("create egress ca file {path:?}")]
    EgressCaFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("egress sidecar readiness marker {path:?}")]
    EgressReadyMarker {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The sidecar never confirmed its firewall, so the sandbox was torn down rather than left with open egress.
    #[error("egress sidecar {sidecar_id} did not install its firewall")]
    EgressRulesNotInstalled {
        sidecar_id: String,
        #[source]
        cause: EgressRulesError,
    },
    #[error("serialize network policy to json")]
    PolicySerialize(#[source] serde_json::Error),
    #[error("write egress policy file {path:?}")]
    PolicyWrite {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("policy file path has no file name: {path:?}")]
    PolicyPathHasNoName { path: PathBuf },
    #[error("rename egress policy temp file {from:?} onto {to:?}")]
    PolicyRename {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("image {image} is named by its local content identity and is not on this daemon; no registry can serve it")]
    LocalImageAbsent { image: String },
    #[error("the daemon reported no image identity for {image}")]
    ImageIdentityMissing { image: String },
    /// A multi-step operation failed; `source` is the underlying cause.
    #[error("{operation}")]
    Stage {
        operation: &'static str,
        #[source]
        source: Box<DockerError>,
    },
    #[error(transparent)]
    ProxyUidWorkload(#[from] ProxyUidWorkloadError),
    #[error(transparent)]
    VaultBinding(#[from] VaultBindingError),
    #[error(transparent)]
    VolumeCache(#[from] VolumeCacheError),
}

impl DockerError {
    /// Wraps a bollard failure with the Engine API call that produced it.
    pub(crate) fn api(operation: &'static str) -> impl FnOnce(bollard::errors::Error) -> Self {
        move |source| Self::Api { operation, source }
    }

    /// Wraps this error as the cause of a failed higher-level operation.
    pub(crate) fn during(self, operation: &'static str) -> Self {
        Self::Stage {
            operation,
            source: Box::new(self),
        }
    }
}
