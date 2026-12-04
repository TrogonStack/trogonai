//! Why a credential stopped working, and what to do next.

use trogonai_harness_host::SecretError;
use trogonai_harness_host::private_state::DurableError;
use trogonai_harness_types::CredentialSource;

use crate::credential_types::CredentialError;
use crate::oauth::OAuthError;
use crate::session_store::StoreError;

/// Why a credential stopped answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialFailureReason {
    /// The far end or the store may answer on a later try.
    TemporaryUnavailable,
    /// The credential itself is no longer usable.
    InvalidCredential,
    /// The place it was kept cannot be read or is not safe to write.
    InvalidStorage,
    /// A write may or may not have landed; the session cannot be trusted.
    PersistenceUncertain,
    /// Somebody else signed in, or the account behind the token changed.
    AuthorityChanged,
}

impl CredentialFailureReason {
    /// The name this reason is reported under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TemporaryUnavailable => "temporary_unavailable",
            Self::InvalidCredential => "invalid_credential",
            Self::InvalidStorage => "invalid_storage",
            Self::PersistenceUncertain => "persistence_uncertain",
            Self::AuthorityChanged => "authority_changed",
        }
    }
}

/// A credential that stopped working, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialFailure {
    /// The credential that failed.
    source: CredentialSource,
    /// Why it failed.
    reason: CredentialFailureReason,
}

impl CredentialFailure {
    /// Which source failed.
    #[must_use]
    pub const fn source(self) -> CredentialSource {
        self.source
    }

    /// Why it failed.
    #[must_use]
    pub const fn reason(self) -> CredentialFailureReason {
        self.reason
    }

    /// Whether trying again without signing in may work.
    #[must_use]
    pub fn retryable(self) -> bool {
        matches!(self.reason, CredentialFailureReason::TemporaryUnavailable)
    }
}

/// Maps a resolution error to the recovery state it implies.
#[must_use]
pub const fn classify_credential_failure(source: CredentialSource, error: &CredentialError) -> CredentialFailure {
    CredentialFailure {
        source,
        reason: reason_for(error),
    }
}

const fn reason_for(error: &CredentialError) -> CredentialFailureReason {
    match error {
        CredentialError::OAuth(oauth) => match oauth {
            OAuthError::InvalidGrant
            | OAuthError::AccessDenied
            | OAuthError::ExpiredToken
            | OAuthError::InvalidClient => CredentialFailureReason::InvalidCredential,
            _ => CredentialFailureReason::TemporaryUnavailable,
        },
        CredentialError::NoRefreshToken => CredentialFailureReason::InvalidCredential,
        CredentialError::StorageUnavailable => CredentialFailureReason::InvalidStorage,
        CredentialError::Secrets(secret) => match secret {
            SecretError::Unreadable => CredentialFailureReason::InvalidStorage,
            SecretError::Insecure => CredentialFailureReason::InvalidStorage,
            SecretError::WriteFailed(_) => CredentialFailureReason::PersistenceUncertain,
        },
        CredentialError::Session(store) => store_reason(store),
        CredentialError::SessionCleanupUncertain => CredentialFailureReason::PersistenceUncertain,
        CredentialError::Issuer(_) => CredentialFailureReason::InvalidStorage,
        CredentialError::AccountChanged => CredentialFailureReason::AuthorityChanged,
    }
}

const fn store_reason(error: &StoreError) -> CredentialFailureReason {
    match error {
        StoreError::InvalidAccountId(_) => CredentialFailureReason::InvalidCredential,
        StoreError::Profile(durable) | StoreError::NotSaved(durable) => durable_reason(durable),
        StoreError::Unreadable(_) => CredentialFailureReason::InvalidStorage,
        StoreError::Locked(_) => CredentialFailureReason::TemporaryUnavailable,
        StoreError::NotRemoved(_) => CredentialFailureReason::PersistenceUncertain,
    }
}

const fn durable_reason(error: &DurableError) -> CredentialFailureReason {
    match error {
        DurableError::NotWritten(_) | DurableError::Indeterminate(_) => CredentialFailureReason::PersistenceUncertain,
        DurableError::PathUnsafe | DurableError::PermissionsUnsupported | DurableError::AccessDenied => {
            CredentialFailureReason::InvalidStorage
        }
        DurableError::Host(_) => CredentialFailureReason::TemporaryUnavailable,
    }
}

/// Records whether a notice of this episode has already been shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialFailureEpisode {
    /// The failure being recovered from.
    failure: CredentialFailure,
    /// Whether the first requested notice was already claimed.
    notice_claimed: bool,
}

impl CredentialFailureEpisode {
    /// A failure nobody has been told about yet.
    #[must_use]
    pub const fn new(failure: CredentialFailure) -> Self {
        Self {
            failure,
            notice_claimed: false,
        }
    }

    /// The failure this episode is about.
    #[must_use]
    pub const fn failure(self) -> CredentialFailure {
        self.failure
    }

    /// Whether the first notice was already shown.
    #[must_use]
    pub const fn notice_claimed(self) -> bool {
        self.notice_claimed
    }

    /// Records that the first notice was shown.
    pub const fn claim_notice(&mut self) {
        self.notice_claimed = true;
    }
}

/// Whether to tell a person about this failure the first time it is recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecordCredentialFailureOptions {
    /// When false, the episode is recorded silently.
    pub notify: bool,
}

#[cfg(test)]
mod tests;
