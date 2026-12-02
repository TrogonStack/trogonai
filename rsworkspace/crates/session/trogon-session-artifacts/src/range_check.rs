use sha2::{Digest as _, Sha256};

use crate::TrustedManifest;

#[derive(Debug, thiserror::Error)]
pub enum RangeCheckError {
    #[error("the served range {start}..{end} does not cover whole chunks")]
    NotAligned { start: u64, end: u64 },
    #[error("the served range ends at byte {end}, past the artifact's {size_bytes} bytes")]
    PastEnd { end: u64, size_bytes: u64 },
    /// The store served bytes that do not match the established manifest.
    #[error("chunk {index} does not match its digest in the manifest")]
    ChunkMismatch { index: u64 },
}

/// Step 3 of the caller's check: each chunk in `content`, served from byte `offset`, must match its
/// digest in a manifest already established against the event log.
///
/// Its cost is proportional to the bytes read, not to the artifact.
pub fn check_range(manifest: &TrustedManifest, offset: u64, content: &[u8]) -> Result<(), RangeCheckError> {
    let manifest = manifest.manifest();
    let chunk_size = manifest.chunk_size();
    let size_bytes = manifest.size_bytes();
    let end = offset.saturating_add(content.len() as u64);
    if end > size_bytes {
        return Err(RangeCheckError::PastEnd { end, size_bytes });
    }
    if !chunk_size.aligns(offset, end, size_bytes) {
        return Err(RangeCheckError::NotAligned { start: offset, end });
    }
    // A chunk too large to address in memory is larger than any content held in memory.
    let step = usize::try_from(chunk_size.get()).unwrap_or(usize::MAX);
    let first = offset / chunk_size.get();
    for (index, bytes) in (first..).zip(content.chunks(step)) {
        let expected = usize::try_from(index)
            .ok()
            .and_then(|index| manifest.chunk_digests().get(index));
        if expected.map(<[u8; 32]>::as_slice) != Some(Sha256::digest(bytes).as_slice()) {
            return Err(RangeCheckError::ChunkMismatch { index });
        }
    }
    Ok(())
}
