//! Trusted content acquisition allowances shared by search and its annotations.

use std::future::{Future, poll_fn};
use std::num::NonZeroUsize;
use std::path::Path;
use std::task::Poll;

use trogonai_harness_host::{CancelToken, FileReadLimit, FileSystem, FsError};

/// Finite content policy chosen by the embedding application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchContentLimits {
    per_file: NonZeroUsize,
    operation: NonZeroUsize,
}

impl SearchContentLimits {
    /// Establishes a per-file scan ceiling and a shared acquisition allowance.
    #[must_use]
    pub const fn new(per_file: NonZeroUsize, operation: NonZeroUsize) -> Self {
        Self { per_file, operation }
    }

    /// The most content one file may contain before its matches are omitted.
    #[must_use]
    pub const fn file_bytes(self) -> usize {
        self.per_file.get()
    }

    /// Acquisition bytes shared by scans, lookahead and context reads.
    #[must_use]
    pub const fn operation_bytes(self) -> usize {
        self.operation.get()
    }
}

impl Default for SearchContentLimits {
    fn default() -> Self {
        Self::new(
            const { NonZeroUsize::new(10 * 1024 * 1024).unwrap() },
            const { NonZeroUsize::new(160 * 1024 * 1024).unwrap() },
        )
    }
}

/// Why content could not contribute a complete result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchContentGap {
    /// A file contained more bytes than the trusted scan ceiling.
    FileByteLimit,
    /// The operation could not acquire enough bytes to finish a file or context.
    AcquisitionBudget,
    /// A host returned more bytes than the bounded request permitted.
    HostReplyLimit,
    /// A discovered file was excluded by its actual target policy.
    Unauthorized,
}

impl SearchContentGap {
    const fn index(self) -> usize {
        match self {
            Self::FileByteLimit => 0,
            Self::AcquisitionBudget => 1,
            Self::HostReplyLimit => 2,
            Self::Unauthorized => 3,
        }
    }
}

/// Independent, bounded occurrence counts for content omissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchContentCoverage {
    counts: [u32; 4],
}

impl SearchContentCoverage {
    /// Records an omission without retaining a host-controlled name.
    pub fn record(&mut self, gap: SearchContentGap) {
        let count = &mut self.counts[gap.index()];
        *count = count.saturating_add(1);
    }

    /// How often this cause occurred, saturating at `u32::MAX`.
    #[must_use]
    pub const fn count(self, gap: SearchContentGap) -> u32 {
        self.counts[gap.index()]
    }

    /// Combines independently observed content omissions.
    pub fn merge(&mut self, other: Self) {
        for (count, incoming) in self.counts.iter_mut().zip(other.counts) {
            *count = count.saturating_add(incoming);
        }
    }

    /// Whether any requested content remains unknown.
    #[must_use]
    pub fn incomplete(self) -> bool {
        self.counts.iter().any(|count| *count != 0)
    }
}

/// A bounded content acquisition that could not complete.
#[derive(Debug, thiserror::Error)]
pub enum SearchContentError {
    /// The caller cancelled the operation.
    #[error("the search was cancelled")]
    Cancelled,
    /// The host refused the requested content.
    #[error(transparent)]
    Host(#[from] FsError),
    /// Content acquisition exceeded a trusted allowance.
    #[error("search content acquisition was limited: {0:?}")]
    Limit(SearchContentGap),
}

/// The acquisition ledger retained across a search and its context reads.
#[derive(Debug)]
pub struct SearchContentBudget {
    limits: SearchContentLimits,
    used: usize,
}

impl SearchContentBudget {
    /// Starts a fresh operation under a trusted content policy.
    #[must_use]
    pub const fn new(limits: SearchContentLimits) -> Self {
        Self { limits, used: 0 }
    }

    /// The trusted policy governing this operation.
    #[must_use]
    pub const fn limits(&self) -> SearchContentLimits {
        self.limits
    }

    /// Charged bytes, including failed and cancelled acquisition reservations.
    #[must_use]
    pub const fn used(&self) -> usize {
        self.used
    }

    /// Bytes still available for content acquisition.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.limits.operation_bytes() - self.used
    }

    /// Acquires an exact bounded prefix reservation before contacting the host.
    ///
    /// # Errors
    ///
    /// Returns cancellation, host refusal or a content limit. Failed, cancelled
    /// and oversized replies retain their entire reservation.
    pub async fn read_prefix(
        &mut self,
        files: &dyn FileSystem,
        path: &Path,
        limit: FileReadLimit,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, SearchContentError> {
        self.reserve(limit, cancel)?;
        let bytes = while_active(cancel, files.read_prefix_bounded(path, limit)).await?;
        self.finish(limit, Ok(bytes), cancel)
    }

    /// Acquires an exact bounded range reservation before contacting the host.
    ///
    /// # Errors
    ///
    /// The same as [`SearchContentBudget::read_prefix`].
    pub async fn read_range(
        &mut self,
        files: &dyn FileSystem,
        path: &Path,
        offset: u64,
        limit: FileReadLimit,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, SearchContentError> {
        self.reserve(limit, cancel)?;
        let bytes = while_active(cancel, files.read_range_bounded(path, offset, limit)).await?;
        self.finish(limit, Ok(bytes), cancel)
    }

    /// Acquires a bounded range from an already authorized retained file.
    pub async fn read_file_range(
        &mut self,
        file: &dyn trogonai_harness_host::OpenedRegularFile,
        offset: u64,
        limit: FileReadLimit,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, SearchContentError> {
        self.reserve(limit, cancel)?;
        let bytes = while_active(cancel, file.read_range(offset, limit.get())).await?;
        self.finish(limit, Ok(bytes), cancel)
    }

    /// Acquires a bounded prefix from the scan's retained file.
    pub async fn read_file_prefix(
        &mut self,
        file: &dyn trogonai_harness_host::OpenedRegularFile,
        limit: FileReadLimit,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, SearchContentError> {
        self.reserve(limit, cancel)?;
        let bytes = while_active(cancel, file.read_prefix(limit.get())).await?;
        self.finish(limit, Ok(bytes), cancel)
    }

    fn reserve(&mut self, limit: FileReadLimit, cancel: &CancelToken) -> Result<(), SearchContentError> {
        if cancel.is_cancelled() {
            return Err(SearchContentError::Cancelled);
        }
        if limit.get() > self.remaining() {
            return Err(SearchContentError::Limit(SearchContentGap::AcquisitionBudget));
        }
        self.used += limit.get();
        Ok(())
    }

    fn finish(
        &mut self,
        limit: FileReadLimit,
        result: Result<Vec<u8>, FsError>,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, SearchContentError> {
        if cancel.is_cancelled() {
            return Err(SearchContentError::Cancelled);
        }
        let bytes = result?;
        if bytes.len() > limit.get() {
            return Err(SearchContentError::Limit(SearchContentGap::HostReplyLimit));
        }
        self.used -= limit.get() - bytes.len();
        Ok(bytes)
    }
}

async fn while_active<T>(
    cancel: &CancelToken,
    work: impl Future<Output = Result<T, FsError>>,
) -> Result<T, SearchContentError> {
    let mut work = std::pin::pin!(work);
    let mut cancelled = std::pin::pin!(cancel.cancelled());
    poll_fn(|task| {
        if cancelled.as_mut().poll(task).is_ready() {
            return Poll::Ready(Err(SearchContentError::Cancelled));
        }
        let result = work.as_mut().poll(task);
        if cancel.is_cancelled() {
            return Poll::Ready(Err(SearchContentError::Cancelled));
        }
        result.map(|result| result.map_err(SearchContentError::Host))
    })
    .await
}

#[cfg(test)]
#[path = "search_content_tests.rs"]
mod tests;
