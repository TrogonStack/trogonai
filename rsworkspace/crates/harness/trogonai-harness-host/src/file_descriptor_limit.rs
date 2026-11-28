//! How many descriptors this process is allowed to hold at once.
//!
//! A terminal host holds one pty, one control pipe and one socket per live
//! session, so the ceiling the platform starts it with is part of how many
//! sessions it can serve. Reading that ceiling and raising it are platform
//! calls; deciding what to raise it to is not, and stays with the caller.

/// The soft ceiling a process is running under, and the hard ceiling it may
/// raise itself to without privilege.
///
/// Two numbers of the same kind rather than a pair of loose integers, so a
/// caller comparing what it has against what it may ask for is comparing
/// values of one type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileDescriptorBudget {
    current: u64,
    maximum: u64,
}

impl FileDescriptorBudget {
    /// The budget a host reports as these two ceilings.
    ///
    /// A `maximum` below `current` is kept as given: a caller only ever asks
    /// for no more than `maximum`, so a host that reports the two out of
    /// order asks for nothing rather than being second-guessed here.
    #[must_use]
    pub const fn new(current: u64, maximum: u64) -> Self {
        Self { current, maximum }
    }

    /// The ceiling in force now.
    #[must_use]
    pub const fn current(self) -> u64 {
        self.current
    }

    /// The highest ceiling this process may set for itself.
    #[must_use]
    pub const fn maximum(self) -> u64 {
        self.maximum
    }
}

/// Why a descriptor ceiling could not be read or raised.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileDescriptorLimitError {
    /// This host has no notion of a descriptor ceiling to ask about.
    #[error("this host cannot say how many descriptors it allows")]
    Unsupported,
    /// The host refused the ceiling asked for, or could not report the one in
    /// force.
    #[error("the descriptor ceiling could not be changed: {0}")]
    Refused(String),
}

/// The descriptor ceiling this process runs under, on a host that has one.
pub trait FileDescriptorLimit: Send + Sync {
    /// The ceilings in force for this process.
    ///
    /// # Errors
    ///
    /// Returns [`FileDescriptorLimitError::Unsupported`] on a host with no
    /// notion of a ceiling, or [`FileDescriptorLimitError::Refused`] when the
    /// host has one and would not report it.
    fn budget(&self) -> Result<FileDescriptorBudget, FileDescriptorLimitError>;

    /// Raises this process's soft ceiling to `target`, leaving the hard
    /// ceiling where it is.
    ///
    /// # Errors
    ///
    /// Returns [`FileDescriptorLimitError::Unsupported`] on a host with no
    /// notion of a ceiling, or [`FileDescriptorLimitError::Refused`] when the
    /// host declined the change.
    fn raise_to(&self, target: u64) -> Result<(), FileDescriptorLimitError>;
}

/// A descriptor-ceiling seam for hosts with no notion of one.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFileDescriptorLimit;

impl FileDescriptorLimit for NoFileDescriptorLimit {
    fn budget(&self) -> Result<FileDescriptorBudget, FileDescriptorLimitError> {
        Err(FileDescriptorLimitError::Unsupported)
    }

    fn raise_to(&self, _target: u64) -> Result<(), FileDescriptorLimitError> {
        Err(FileDescriptorLimitError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_budget_keeps_both_ceilings_as_reported() {
        let budget = FileDescriptorBudget::new(256, 4096);

        assert_eq!(256, budget.current());
        assert_eq!(4096, budget.maximum());
    }

    #[test]
    fn a_host_with_no_notion_of_a_ceiling_says_so_rather_than_reporting_one() {
        assert_eq!(
            Err(FileDescriptorLimitError::Unsupported),
            NoFileDescriptorLimit.budget()
        );
        assert_eq!(
            Err(FileDescriptorLimitError::Unsupported),
            NoFileDescriptorLimit.raise_to(1024)
        );
    }
}
