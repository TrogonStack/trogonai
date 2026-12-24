//! Trusted discovery acquisition and repository decoding allowances.

use std::num::{NonZeroU64, NonZeroUsize};

use trogonai_harness_host::DirectoryEntryLimit;

/// A cause of incomplete candidate coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryGap {
    /// The retained candidate limit was reached.
    CandidateCap,
    /// A directory had more raw entries than one acquisition retains.
    DirectoryEntryLimit,
    /// The operation could not reserve another directory acquisition.
    AcquisitionBudget,
    /// A child directory could not be acquired.
    UnreadableDirectory,
    /// An acquired entry could not be classified.
    UnclassifiableEntry,
    /// Present repository metadata could not be used.
    RepositoryMetadataUnavailable,
}

impl DiscoveryGap {
    const fn index(self) -> usize {
        match self {
            Self::CandidateCap => 0,
            Self::DirectoryEntryLimit => 1,
            Self::AcquisitionBudget => 2,
            Self::UnreadableDirectory => 3,
            Self::UnclassifiableEntry => 4,
            Self::RepositoryMetadataUnavailable => 5,
        }
    }
}

/// Bounded occurrence counts for the closed set of discovery gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiscoveryCoverage {
    counts: [u32; 6],
}

impl DiscoveryCoverage {
    /// Records an omission without retaining attacker-controlled paths.
    pub fn record(&mut self, gap: DiscoveryGap) {
        let count = &mut self.counts[gap.index()];
        *count = count.saturating_add(1);
    }

    /// How often this cause was encountered, saturating at `u32::MAX`.
    #[must_use]
    pub const fn count(self, gap: DiscoveryGap) -> u32 {
        self.counts[gap.index()]
    }

    /// Combines coverage from participating scans.
    pub fn merge(&mut self, other: Self) {
        for (count, incoming) in self.counts.iter_mut().zip(other.counts) {
            *count = count.saturating_add(incoming);
        }
    }

    /// Whether any part of the requested candidate set is unknown.
    #[must_use]
    pub fn incomplete(self) -> bool {
        self.counts.iter().any(|count| *count != 0)
    }
}

/// The repository resource whose trusted allowance was exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RepositoryLimitError {
    /// Metadata acquisition attempts.
    #[error("repository metadata file acquisition limit reached")]
    MetadataFiles,
    /// Bytes acquired from repository metadata.
    #[error("repository metadata byte limit reached")]
    MetadataBytes,
    /// Decoded index, config and ignore records.
    #[error("repository parsed record limit reached")]
    ParsedRecords,
    /// One decoded path.
    #[error("repository decoded path limit reached")]
    PathBytes,
    /// Materialized names and ancestor prefixes.
    #[error("repository decoded name byte limit reached")]
    DecodedNameBytes,
}

/// Finite allowances shared by repository metadata acquisition and parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepositoryLimits {
    pub(crate) files: NonZeroUsize,
    pub(crate) bytes: NonZeroU64,
    pub(crate) records: NonZeroUsize,
    pub(crate) path_bytes: NonZeroUsize,
    pub(crate) decoded_bytes: NonZeroUsize,
}

impl RepositoryLimits {
    /// Establishes trusted metadata, record and decoded-name budgets.
    #[must_use]
    pub const fn new(
        files: NonZeroUsize,
        bytes: NonZeroU64,
        records: NonZeroUsize,
        path_bytes: NonZeroUsize,
        decoded_bytes: NonZeroUsize,
    ) -> Self {
        Self {
            files,
            bytes,
            records,
            path_bytes,
            decoded_bytes,
        }
    }
}

impl Default for RepositoryLimits {
    fn default() -> Self {
        Self::new(
            const { NonZeroUsize::new(65_536).unwrap() },
            const { NonZeroU64::new(160 * 1024 * 1024).unwrap() },
            const { NonZeroUsize::new(100_000).unwrap() },
            const { NonZeroUsize::new(2048).unwrap() },
            const { NonZeroUsize::new(64 * 1024 * 1024).unwrap() },
        )
    }
}

/// Trusted raw acquisition policy for one logical operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryLimits {
    directory: DirectoryEntryLimit,
    operation: NonZeroUsize,
    repository: RepositoryLimits,
}

impl DiscoveryLimits {
    /// Establishes raw directory retention and aggregate work allowances.
    #[must_use]
    pub fn new(directory: DirectoryEntryLimit, operation: NonZeroUsize) -> Self {
        Self {
            directory,
            operation,
            repository: RepositoryLimits::default(),
        }
    }

    /// Selects the repository allowance shared by the operation's roots.
    #[must_use]
    pub const fn with_repository_limits(mut self, limits: RepositoryLimits) -> Self {
        self.repository = limits;
        self
    }

    /// Raw retained children allowed in one directory acquisition.
    #[must_use]
    pub const fn directory(self) -> DirectoryEntryLimit {
        self.directory
    }

    /// Total attempt, retained-entry and lookahead work units.
    #[must_use]
    pub const fn operation(self) -> usize {
        self.operation.get()
    }
}

impl Default for DiscoveryLimits {
    fn default() -> Self {
        Self::new(
            DirectoryEntryLimit::new(const { NonZeroUsize::new(4096).unwrap() }),
            const { NonZeroUsize::new(65_536).unwrap() },
        )
    }
}

/// One operation's ledger, retained across directory roots and projections.
#[derive(Debug)]
pub struct DiscoveryBudget {
    pub(crate) limits: DiscoveryLimits,
    pub(crate) used: usize,
    pub(crate) repository: RepositoryBudget,
}

impl DiscoveryBudget {
    /// Starts a fresh logical operation.
    #[must_use]
    pub fn new(limits: DiscoveryLimits) -> Self {
        Self {
            limits,
            used: 0,
            repository: RepositoryBudget::new(limits.repository),
        }
    }

    /// The trusted acquisition policy in force.
    #[must_use]
    pub const fn limits(&self) -> DiscoveryLimits {
        self.limits
    }

    /// Charged directory work, including reservations retained on errors.
    #[must_use]
    pub const fn used(&self) -> usize {
        self.used
    }
}

#[derive(Debug)]
pub(crate) struct RepositoryBudget {
    limits: RepositoryLimits,
    files: usize,
    bytes: u64,
    records: usize,
    decoded_bytes: usize,
}

impl RepositoryBudget {
    fn new(limits: RepositoryLimits) -> Self {
        Self {
            limits,
            files: 0,
            bytes: 0,
            records: 0,
            decoded_bytes: 0,
        }
    }

    pub(crate) fn file(&mut self) -> Result<(), RepositoryLimitError> {
        if self.files >= self.limits.files.get() {
            return Err(RepositoryLimitError::MetadataFiles);
        }
        self.files += 1;
        Ok(())
    }

    pub(crate) fn reserve_bytes(&mut self, bytes: u64) -> Result<(), RepositoryLimitError> {
        if bytes > self.limits.bytes.get() - self.bytes {
            return Err(RepositoryLimitError::MetadataBytes);
        }
        self.bytes += bytes;
        Ok(())
    }

    pub(crate) fn refund_bytes(&mut self, bytes: u64) {
        self.bytes -= bytes;
    }

    pub(crate) fn records(&mut self, records: usize) -> Result<(), RepositoryLimitError> {
        if records > self.limits.records.get() - self.records {
            return Err(RepositoryLimitError::ParsedRecords);
        }
        self.records += records;
        Ok(())
    }

    pub(crate) fn path(&self, bytes: usize) -> Result<(), RepositoryLimitError> {
        if bytes > self.limits.path_bytes.get() {
            return Err(RepositoryLimitError::PathBytes);
        }
        Ok(())
    }

    pub(crate) fn names(&mut self, bytes: usize) -> Result<(), RepositoryLimitError> {
        if bytes > self.limits.decoded_bytes.get() - self.decoded_bytes {
            return Err(RepositoryLimitError::DecodedNameBytes);
        }
        self.decoded_bytes += bytes;
        Ok(())
    }
}
