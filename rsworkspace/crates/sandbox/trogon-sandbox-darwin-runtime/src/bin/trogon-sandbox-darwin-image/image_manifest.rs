use crate::image_artifact::ImageArtifact;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::num::NonZeroU32;
use trogon_sandbox_contract::{Digest, OciImageRef};
use trogon_sandbox_darwin_runtime::{ColdDiskSnapshots, GitRelay, ModelRelay, WorkspaceShare};

#[derive(Serialize)]
pub(crate) struct ImageManifest {
    pub(crate) image: OciImageRef,
    pub(crate) host: ImageArtifact,
    pub(crate) disk: ImageArtifact,
    pub(crate) kernel: ImageArtifact,
    pub(crate) initrd: ImageArtifact,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) module: Option<ImageArtifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ram_template: Option<ImageArtifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) packed_disk_digest: Option<Digest>,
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

impl ImageManifest {
    pub(crate) fn validate_wasm(&self) -> Result<()> {
        ensure!(
            self.module.is_some() == self.packed_disk_digest.is_some(),
            "Wasm requires a packed disk content digest"
        );
        if let Some(template) = &self.ram_template {
            trogon_sandbox_darwin_runtime::validate_ram_template(&template.path, &self.boot_args)?;
        }
        if self.module.is_none() {
            return Ok(());
        }
        ensure!(
            self.max_cpus.get() == 1 && self.max_memory_mib.get() <= 2048,
            "Wasm supports one CPU and at most 2048 MiB"
        );
        ensure!(
            self.shares.as_ref().is_none_or(Vec::is_empty),
            "Wasm does not support workspace shares"
        );
        ensure!(!self.metal.unwrap_or(false), "Wasm does not support Metal");
        ensure!(self.model_relay.is_none(), "Wasm does not support the model relay");
        ensure!(self.git_relay.is_none(), "Wasm does not support the Git relay");
        Ok(())
    }
}
