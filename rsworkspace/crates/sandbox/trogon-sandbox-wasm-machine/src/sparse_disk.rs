use std::collections::BTreeMap;
use std::sync::Arc;

use sha2::{Digest as _, Sha256};

use crate::{Compression, MachineError};

#[derive(Clone)]
pub struct SparseDisk {
    pub(crate) size: u64,
    pub(crate) chunk_bytes: u32,
    pub(crate) compression: Compression,
    pub(crate) bitmap: Arc<[u8]>,
    pub(crate) chunks: Arc<BTreeMap<u32, Arc<[u8]>>>,
    pub(crate) digest: [u8; 32],
}

impl SparseDisk {
    pub fn new(
        size: u64,
        chunk_bytes: u32,
        compression: Compression,
        chunks: BTreeMap<u32, Arc<[u8]>>,
    ) -> Result<Self, MachineError> {
        let count = chunk_count(size, chunk_bytes)?;
        let mut bitmap = vec![0_u8; count.div_ceil(8) as usize];
        let mut identities = Vec::with_capacity(chunks.len());
        for (&index, chunk) in &chunks {
            if u64::from(index) >= count || chunk.is_empty() || chunk.len() > chunk_bytes as usize * 2 {
                return Err(MachineError::DiskChunk(index));
            }
            bitmap[index as usize / 8] |= 1 << (index % 8);
            identities.push((index, hex::encode(Sha256::digest(chunk))));
        }
        Ok(Self {
            size,
            chunk_bytes,
            compression,
            bitmap: bitmap.into(),
            chunks: Arc::new(chunks),
            digest: content_digest(size, chunk_bytes, compression, &identities)?,
        })
    }

    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }
}

pub(crate) fn chunk_count(size: u64, chunk_bytes: u32) -> Result<u64, MachineError> {
    if size == 0
        || !size.is_multiple_of(512)
        || !(4096..=4194304).contains(&chunk_bytes)
        || !chunk_bytes.is_power_of_two()
    {
        return Err(MachineError::DiskGeometry);
    }
    let count = size.div_ceil(u64::from(chunk_bytes));
    if count > 1 << 24 {
        return Err(MachineError::DiskGeometry);
    }
    Ok(count)
}

pub(crate) fn content_digest(
    size: u64,
    chunk_bytes: u32,
    compression: Compression,
    identities: &[(u32, String)],
) -> Result<[u8; 32], serde_json::Error> {
    let manifest = serde_json::to_vec(&(1, size, chunk_bytes, compression.name(), identities))?;
    Ok(Sha256::digest(manifest).into())
}
