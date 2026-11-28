//! The account this process is running as.
//!
//! [`UserId`] is the numeric identity a host assigns to an account, the same
//! type [`crate::private_state::Stat::owner`] carries for a file's owner. This
//! module is the other half of that comparison: which account is asking, not
//! which account holds an entry. [`crate::process_lineage::ProcessLineage`]
//! already answers which process this is (`own_pid`); nothing here duplicates
//! that.

use async_trait::async_trait;

/// The numeric identity a host assigns to an account.
///
/// The same number a file or directory's owner is recorded as, and the same
/// number a running process carries. Kept as one type rather than two raw
/// integers, so a comparison between "who owns this" and "who is asking" is a
/// comparison between values of the same type instead of two numbers that
/// happen to agree by convention.
///
/// Not [`crate::private_state`]'s notion of an entry's identity: this is who
/// holds it, not which entry it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(u32);

impl UserId {
    /// The identity a host reports as this number.
    #[must_use]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// The number itself, as the host counts it.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Why the account running this process could not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CurrentProcessError {
    /// This host has no notion of an account to ask about.
    #[error("this host cannot say who is running it")]
    Unsupported,
}

/// Who this process is running as, on a host that knows.
#[async_trait]
pub trait CurrentProcess: Send + Sync {
    /// The account this process is running as.
    ///
    /// # Errors
    ///
    /// Returns [`CurrentProcessError::Unsupported`] on a host with no notion
    /// of an owning account.
    fn user(&self) -> Result<UserId, CurrentProcessError>;
}

/// A current-process seam for hosts with no notion of an owning account.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCurrentProcess;

#[async_trait]
impl CurrentProcess for NoCurrentProcess {
    fn user(&self) -> Result<UserId, CurrentProcessError> {
        Err(CurrentProcessError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_ids_are_equal_only_when_their_numbers_are() {
        assert_eq!(UserId::new(501), UserId::new(501));
        assert_ne!(UserId::new(501), UserId::new(0));
        assert_eq!(UserId::new(501).get(), 501);
    }

    #[test]
    fn a_host_with_no_notion_of_an_account_says_so_rather_than_failing_obscurely() {
        assert_eq!(NoCurrentProcess.user(), Err(CurrentProcessError::Unsupported));
    }
}
