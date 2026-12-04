use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use crate::{Compression, SparseDisk};
use serde::Deserialize;

use crate::{ArtifactError as HostError, read_limited};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: u32,
    total_bytes: u64,
    chunk_size: u32,
    compression: Codec,
    chunk_path_template: String,
    present_chunks: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Codec {
    Raw,
    Deflate,
    Lz4,
}

pub fn load(path: &Path) -> Result<SparseDisk, HostError> {
    let base = path.parent().ok_or(HostError::Disk)?;
    let manifest: Manifest = serde_json::from_slice(&read_limited(path, 8 << 20)?)?;
    if manifest.version != 1
        || manifest.chunk_path_template != "chunks/{idx}.bin"
        || !(4096..=4194304).contains(&manifest.chunk_size)
        || !manifest.chunk_size.is_power_of_two()
        || manifest.total_bytes == 0
        || !manifest.total_bytes.is_multiple_of(512)
    {
        return Err(HostError::Disk);
    }
    let count = manifest.total_bytes.div_ceil(u64::from(manifest.chunk_size));
    if count > 1 << 24 {
        return Err(HostError::Disk);
    }
    let mut chunks = BTreeMap::new();
    let mut loaded = 0_u64;
    for index in manifest.present_chunks {
        if u64::from(index) >= count || chunks.contains_key(&index) {
            return Err(HostError::Disk);
        }
        let bytes = read_limited(
            &base.join("chunks").join(format!("{index}.bin")),
            u64::from(manifest.chunk_size) * 2,
        )?;
        loaded += bytes.len() as u64;
        if loaded > 2 << 30 {
            return Err(HostError::Artifact(path.into()));
        }
        chunks.insert(index, Arc::from(bytes));
    }
    let compression = match manifest.compression {
        Codec::Raw => Compression::Raw,
        Codec::Lz4 => Compression::Lz4,
        Codec::Deflate => Compression::Deflate,
    };
    Ok(SparseDisk::new(
        manifest.total_bytes,
        manifest.chunk_size,
        compression,
        chunks,
    )?)
}

#[cfg(all(test, any(windows, target_os = "linux", target_vendor = "apple")))]
mod tests;
