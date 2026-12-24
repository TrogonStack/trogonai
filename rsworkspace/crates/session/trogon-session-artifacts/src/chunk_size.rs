use std::num::NonZeroU64;

/// Size of every chunk of an artifact but the last, which holds the remainder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkSize(NonZeroU64);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("chunk size must be greater than zero")]
pub struct ChunkSizeError;

impl ChunkSize {
    pub fn new(bytes: u64) -> Result<Self, ChunkSizeError> {
        NonZeroU64::new(bytes).map(Self).ok_or(ChunkSizeError)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }

    /// Number of chunks an artifact of `size_bytes` has.
    pub fn chunks_in(self, size_bytes: u64) -> u64 {
        size_bytes.div_ceil(self.get())
    }

    /// The first byte of the chunk that holds byte `offset`.
    pub fn floor(self, offset: u64) -> u64 {
        offset - offset % self.get()
    }

    /// Whether `start..end` covers whole chunks of an artifact of `size_bytes`, so that every byte
    /// in it falls under a chunk digest. Only the last chunk may be short.
    pub fn aligns(self, start: u64, end: u64, size_bytes: u64) -> bool {
        start.is_multiple_of(self.get()) && (end.is_multiple_of(self.get()) || end == size_bytes)
    }
}
