//! The read-only durable scope policy and the refusal its administration reports.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::journal::JournalStoreError;

/// Durable host policy, never inferred from a callback or a user prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeDisposition {
    /// Fresh host-authorized invocations may acquire claims.
    Active,
    /// Only a new explicit host-admin transition may resume admission.
    Stopped,
    /// This journal identity is permanently closed to execution.
    Closed,
}

/// Monotonic host policy generation; older claims never regain authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ScopeGeneration(NonZeroU64);

impl ScopeGeneration {
    /// Refuses the uninitialized generation.
    pub fn new(value: u64) -> Result<Self, ScopeAdminError> {
        NonZeroU64::new(value).map(Self).ok_or(ScopeAdminError::Invalid)
    }

    /// Legacy data without a scope record is read-only Active at this generation.
    #[must_use]
    pub const fn initial() -> Self {
        Self(NonZeroU64::MIN)
    }

    /// Exact CAS generation.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Read-only durable policy; inspection cannot initialize or resume a scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeStatus {
    /// Canonical host disposition.
    pub disposition: ScopeDisposition,
    /// Generation to bind into new claim records.
    pub generation: ScopeGeneration,
}

/// Bounded host-admin refusal without callback or credential diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScopeAdminError {
    /// The backend does not implement atomic durable scope administration.
    #[error("durable scope administration unsupported")]
    Unsupported,
    /// A value or lifecycle transition is invalid.
    #[error("invalid durable scope change")]
    Invalid,
    /// A retained mutation identity names different immutable content.
    #[error("durable scope change identity conflicts")]
    Conflict,
    /// The requested generation no longer owns policy admission.
    #[error("durable scope generation conflicts")]
    GenerationConflict,
    /// Closure is final for this journal identity.
    #[error("durable scope is permanently closed")]
    Closed,
    /// The finite receipt budget is exhausted without eviction.
    #[error("durable scope receipt capacity exhausted")]
    Capacity,
    /// Storage did not acknowledge the mutation.
    #[error(transparent)]
    Storage(#[from] JournalStoreError),
}
