use crate::image_artifact::ImageArtifact;
use serde::Serialize;
use std::num::NonZeroU32;
use trogon_sandbox_contract::OciImageRef;
use trogon_sandbox_darwin_runtime::{ColdDiskSnapshots, GitRelay, ModelRelay, WorkspaceShare};

#[derive(Serialize)]
pub(crate) struct ImageManifest {
    pub(crate) image: OciImageRef,
    pub(crate) host: ImageArtifact,
    pub(crate) disk: ImageArtifact,
    pub(crate) kernel: ImageArtifact,
    pub(crate) initrd: ImageArtifact,
    pub(crate) boot_args: String,
    pub(crate) max_cpus: NonZeroU32,
    pub(crate) max_memory_mib: NonZeroU32,
    pub(crate) startup_seconds: NonZeroU32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) shares: Option<Vec<WorkspaceShare>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) structured_file_ops: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) application_preview: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) model_relay: Option<ModelRelay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) git_relay: Option<GitRelay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) metal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cold_disk_snapshots: Option<ColdDiskSnapshots>,
}
