use std::fmt;
use std::str::FromStr;

/// Boot-pinned managed provider journal store this client may lease.
///
/// Configured once; never selected per call. Primary completions and sender
/// recoveries keep independent series, subjects, and reply inboxes.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum JournalLeaseStore {
    PrimaryCompletions,
    SenderRecoveries,
}

impl JournalLeaseStore {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimaryCompletions => super::constants::PROVIDER_PRIMARY_COMPLETIONS_STORE,
            Self::SenderRecoveries => super::constants::PROVIDER_SENDER_RECOVERIES_STORE,
        }
    }

    /// Nonempty `_INBOX.` suffix for this store's dedicated reply namespace.
    pub const fn inbox_suffix(self) -> &'static str {
        match self {
            Self::PrimaryCompletions => super::constants::JOURNAL_PRIMARY_LEASE_INBOX_SUFFIX,
            Self::SenderRecoveries => super::constants::JOURNAL_SENDER_LEASE_INBOX_SUFFIX,
        }
    }
}

impl fmt::Display for JournalLeaseStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JournalLeaseStore {
    type Err = JournalLeaseStoreError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            super::constants::PROVIDER_PRIMARY_COMPLETIONS_STORE => Ok(Self::PrimaryCompletions),
            super::constants::PROVIDER_SENDER_RECOVERIES_STORE => Ok(Self::SenderRecoveries),
            _ => Err(JournalLeaseStoreError::Unknown),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseStoreError {
    #[error("journal lease store must be PROVIDER_PRIMARY_COMPLETIONS or PROVIDER_SENDER_RECOVERIES")]
    Unknown,
}
