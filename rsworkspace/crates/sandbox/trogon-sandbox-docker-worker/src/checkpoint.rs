use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::Context;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use trogon_sandbox_oci::Layer;

use crate::snapshot::ROOTFS_LAYER_MEDIA_TYPE;

pub mod checkpoint_key;
pub mod checkpoint_key_error;
pub mod checkpoint_policy;
mod constants;
pub mod encryption;
pub(crate) mod filesystem;
pub(crate) mod format;
pub(crate) mod images;
pub mod key_inventory;
pub(crate) use constants::PROCESS_DIR;
pub use constants::{CHECKPOINT_LAYER_ANNOTATION, CHECKPOINT_NAME_ANNOTATION};

pub fn is_checkpoint_layer(annotations: &BTreeMap<String, String>) -> bool {
    annotations
        .get(CHECKPOINT_LAYER_ANNOTATION)
        .is_some_and(|v| v == "true")
}

pub fn checkpoint_name_from_annotations(annotations: &BTreeMap<String, String>) -> Option<String> {
    annotations.get(CHECKPOINT_NAME_ANNOTATION).cloned()
}

pub fn tar_checkpoint_dir(dir: &Path) -> anyhow::Result<Vec<u8>> {
    let mut encoder = tar::Builder::new(Vec::new());
    encoder
        .append_dir_all(".", dir)
        .with_context(|| format!("tar checkpoint dir {}", dir.display()))?;
    encoder.into_inner().context("finish checkpoint tar failed")
}

pub fn untar_checkpoint(gz: &[u8], dest: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dest)?;
    let mut archive = tar::Archive::new(GzDecoder::new(gz));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        anyhow::ensure!(
            path.components()
                .all(|part| matches!(part, Component::CurDir | Component::Normal(_))),
            "invalid path in Docker checkpoint"
        );
        let kind = entry.header().entry_type();
        anyhow::ensure!(
            kind.is_dir() || kind.is_file(),
            "unsupported file type in Docker checkpoint"
        );
        entry.set_mask(0o077);
        anyhow::ensure!(
            entry.unpack_in(dest)?,
            "checkpoint entry escaped the extraction directory"
        );
    }
    std::io::copy(&mut archive.into_inner(), &mut std::io::sink()).context("verify checkpoint gzip trailer")?;
    Ok(())
}

pub(crate) fn checkpoint_scratch_dir() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("trogon-docker-checkpoint-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
}

pub fn gzip_checkpoint(raw_tar: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw_tar).context("gzip checkpoint tar failed")?;
    encoder.finish().context("gzip finish checkpoint failed")
}

pub fn checkpoint_layer(gz_tar: Vec<u8>, checkpoint_name: &str) -> Layer {
    let mut annotations = BTreeMap::new();
    annotations.insert(CHECKPOINT_LAYER_ANNOTATION.to_string(), "true".to_string());
    annotations.insert(CHECKPOINT_NAME_ANNOTATION.to_string(), checkpoint_name.to_string());
    Layer {
        data: gz_tar,
        media_type: ROOTFS_LAYER_MEDIA_TYPE.to_string(),
        annotations,
    }
}

pub fn checkpoint_storage_dir(container_id: &str, checkpoint_name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "trogon-docker-checkpoint-{container_id}-{checkpoint_name}-{}",
        crate::fresh_id::fresh_id()
    ))
}

#[cfg(test)]
mod tests;
