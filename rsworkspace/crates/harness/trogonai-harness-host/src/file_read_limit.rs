//! Byte limits for file acquisition that cannot fall back to whole-file reads.

/// The maximum bytes acquired by a file prefix or range read.
///
/// Zero requests empty content while preserving normal path and read errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileReadLimit(usize);

impl FileReadLimit {
    /// Establishes a byte acquisition limit, including zero.
    #[must_use]
    pub const fn new(max_bytes: usize) -> Self {
        Self(max_bytes)
    }

    /// The maximum number of bytes to acquire.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

#[cfg(test)]
#[path = "file_read_limit_tests.rs"]
mod tests;
