use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::GetChunkManifestResponse;
use trogonai_proto::session_contracts::trogonai::session::sessions::v1alpha1::{ContentChunks, Digest};

use crate::constants::{READ_BUFFER_BYTES, SHA256};
use crate::{ChunkSize, ChunkSizeError};

/// The ordered SHA-256 digests of an artifact's fixed-size chunks.
///
/// A manifest served by the artifact store proves nothing on its own. It becomes evidence when its
/// [`digest`](Self::digest) matches the manifest digest recorded on the event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkManifest {
    chunk_size: ChunkSize,
    size_bytes: u64,
    chunk_digests: Vec<[u8; 32]>,
}

#[derive(Debug, thiserror::Error)]
pub enum ChunkManifestError {
    #[error("unsupported chunk hash algorithm {0:?}")]
    UnsupportedAlgorithm(String),
    #[error(transparent)]
    ChunkSize(#[from] ChunkSizeError),
    #[error("chunk digest {index} has {len} bytes, not 32")]
    DigestLength { index: usize, len: usize },
    #[error("{size_bytes} bytes in chunks of {chunk_size} make {expected} chunks, but the manifest lists {actual}")]
    ChunkCount {
        size_bytes: u64,
        chunk_size: u64,
        expected: u64,
        actual: usize,
    },
    #[error("failed to read the artifact")]
    Read(#[from] std::io::Error),
}

impl ChunkManifest {
    /// Hashes an artifact as it is recorded. Memory use is one fixed read buffer, whatever the
    /// chunk size.
    pub async fn hash<R: AsyncRead + Unpin>(reader: &mut R, chunk_size: ChunkSize) -> Result<Self, ChunkManifestError> {
        let mut buffer = [0; READ_BUFFER_BYTES];
        let mut size_bytes = 0;
        let mut chunk_digests = Vec::new();
        let mut chunk = Sha256::new();
        let mut chunk_filled = 0;
        loop {
            let room = usize::try_from(chunk_size.get() - chunk_filled).unwrap_or(usize::MAX);
            let read = reader.read(&mut buffer[..room.min(READ_BUFFER_BYTES)]).await?;
            if read == 0 {
                break;
            }
            chunk.update(&buffer[..read]);
            chunk_filled += read as u64;
            size_bytes += read as u64;
            if chunk_filled == chunk_size.get() {
                chunk_digests.push(std::mem::take(&mut chunk).finalize().into());
                chunk_filled = 0;
            }
        }
        if chunk_filled > 0 {
            chunk_digests.push(chunk.finalize().into());
        }
        Ok(Self {
            chunk_size,
            size_bytes,
            chunk_digests,
        })
    }

    /// Reads a manifest served by the artifact store, checking only that it is well formed.
    pub fn from_wire(response: &GetChunkManifestResponse) -> Result<Self, ChunkManifestError> {
        if response.algorithm != SHA256 {
            return Err(ChunkManifestError::UnsupportedAlgorithm(response.algorithm.clone()));
        }
        let chunk_size = ChunkSize::new(response.chunk_size_bytes)?;
        let expected = chunk_size.chunks_in(response.size_bytes);
        if u64::try_from(response.chunk_digests.len()).ok() != Some(expected) {
            return Err(ChunkManifestError::ChunkCount {
                size_bytes: response.size_bytes,
                chunk_size: chunk_size.get(),
                expected,
                actual: response.chunk_digests.len(),
            });
        }
        let chunk_digests = response
            .chunk_digests
            .iter()
            .enumerate()
            .map(|(index, digest)| {
                <[u8; 32]>::try_from(digest.as_slice()).map_err(|_| ChunkManifestError::DigestLength {
                    index,
                    len: digest.len(),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            chunk_size,
            size_bytes: response.size_bytes,
            chunk_digests,
        })
    }

    pub fn to_wire(&self, artifact_id: impl Into<String>) -> GetChunkManifestResponse {
        GetChunkManifestResponse {
            artifact_id: artifact_id.into(),
            algorithm: SHA256.to_owned(),
            chunk_size_bytes: self.chunk_size.get(),
            size_bytes: self.size_bytes,
            chunk_digests: self.chunk_digests.iter().map(|digest| digest.to_vec()).collect(),
        }
    }

    /// SHA-256 over the ordered chunk digests concatenated: the value `ArtifactRecorded` puts on the log.
    pub fn digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        for chunk in &self.chunk_digests {
            hasher.update(chunk);
        }
        hasher.finalize().into()
    }

    /// The durable half recorded on `StoredArtifact.chunks`.
    pub fn content_chunks(&self) -> ContentChunks {
        ContentChunks {
            algorithm: SHA256.to_owned(),
            chunk_size_bytes: self.chunk_size.get(),
            manifest_digest: Digest {
                algorithm: SHA256.to_owned(),
                value: self.digest().to_vec(),
            }
            .into(),
        }
    }

    pub fn chunk_size(&self) -> ChunkSize {
        self.chunk_size
    }

    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    pub fn chunk_digests(&self) -> &[[u8; 32]] {
        &self.chunk_digests
    }
}
