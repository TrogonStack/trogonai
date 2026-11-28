//! Host-administered scope disposition, independent of callback and worker input.

use std::num::NonZeroU64;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Deserializer, Serialize};

use crate::handoff::{HandoffStore, WorkerId};
use crate::journal::{JournalId, JournalStoreError};

/// Maximum immutable scope-change receipts, reserving the last slot for revocation.
pub const MAX_SCOPE_CHANGES: usize = 64;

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

/// A host-selected exact mutation identity, retained across acknowledgement loss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ScopeChangeId(WorkerId);

impl ScopeChangeId {
    /// Validates bounded host operation identity without granting admin authority.
    pub fn new(value: impl Into<String>) -> Result<Self, ScopeAdminError> {
        WorkerId::new(value).map(Self).map_err(|_| ScopeAdminError::Invalid)
    }

    /// Stable host mutation identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl TryFrom<String> for ScopeChangeId {
    type Error = ScopeAdminError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ScopeChangeId> for String {
    fn from(value: ScopeChangeId) -> Self {
        value.as_str().to_owned()
    }
}

/// Exact immutable CAS operation submitted by a separately admitted host admin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeChange {
    /// Stable receipt identity; changed content under it conflicts.
    pub id: ScopeChangeId,
    /// Required current host policy generation.
    pub expected: ScopeGeneration,
    /// New host-owned policy; Active is an explicit trusted resume.
    pub disposition: ScopeDisposition,
}

/// Acknowledged mutation evidence, never fresh execution authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeChangeReceipt {
    /// Journal resolved by the host-admin capability binding.
    pub journal: JournalId,
    /// Exact original operation retained for retries and conflict detection.
    pub change: ScopeChange,
    /// Original acknowledged successor, even after later transitions.
    pub status: ScopeStatus,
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

/// Bounded immutable policy history, mutated only inside a backend's authority transaction.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(transparent)]
pub struct ScopeLedger(Vec<ScopeChangeReceipt>);

impl ScopeLedger {
    /// Reads policy without initializing or changing its generation.
    #[must_use]
    pub fn status(&self) -> ScopeStatus {
        self.0.last().map_or(
            ScopeStatus {
                disposition: ScopeDisposition::Active,
                generation: ScopeGeneration::initial(),
            },
            |receipt| receipt.status,
        )
    }

    /// Whether a historical generation could originally admit an executing claim.
    #[must_use]
    pub fn was_active(&self, generation: ScopeGeneration) -> bool {
        generation == ScopeGeneration::initial()
            || self.0.iter().any(|receipt| {
                receipt.status.generation == generation && receipt.status.disposition == ScopeDisposition::Active
            })
    }

    /// Whether any explicit host policy has been retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Ensures every receipt belongs to the backend's canonical journal.
    pub fn validate_journal(&self, journal: &JournalId) -> Result<(), ScopeAdminError> {
        if self.0.iter().any(|receipt| receipt.journal != *journal) {
            return Err(ScopeAdminError::Invalid);
        }
        Ok(())
    }

    /// Applies an exact CAS or returns its original immutable receipt.
    pub fn change(&mut self, journal: &JournalId, change: ScopeChange) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        self.validate_journal(journal)?;
        if let Some(receipt) = self.0.iter().find(|receipt| receipt.change.id == change.id) {
            return if receipt.change == change {
                Ok(receipt.clone())
            } else {
                Err(ScopeAdminError::Conflict)
            };
        }
        let status = self.status();
        if status.disposition == ScopeDisposition::Closed {
            return Err(ScopeAdminError::Closed);
        }
        if change.expected != status.generation {
            return Err(ScopeAdminError::GenerationConflict);
        }
        if change.disposition == status.disposition {
            return Err(ScopeAdminError::Invalid);
        }
        if self.0.len() >= MAX_SCOPE_CHANGES
            || (change.disposition == ScopeDisposition::Active && self.0.len() >= MAX_SCOPE_CHANGES - 1)
        {
            return Err(ScopeAdminError::Capacity);
        }
        let generation = ScopeGeneration::new(
            status
                .generation
                .get()
                .checked_add(1)
                .ok_or(ScopeAdminError::Capacity)?,
        )?;
        let receipt = ScopeChangeReceipt {
            journal: journal.clone(),
            status: ScopeStatus {
                disposition: change.disposition,
                generation,
            },
            change,
        };
        self.0.push(receipt.clone());
        Ok(receipt)
    }
}

impl<'de> Deserialize<'de> for ScopeLedger {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let records = Vec::<ScopeChangeReceipt>::deserialize(deserializer)?;
        if records.len() > MAX_SCOPE_CHANGES {
            return Err(serde::de::Error::custom("scope receipt capacity"));
        }
        let mut ledger = Self::default();
        for record in records {
            let count = ledger.0.len();
            let actual = ledger
                .change(&record.journal, record.change.clone())
                .map_err(serde::de::Error::custom)?;
            if actual != record || ledger.0.len() != count + 1 {
                return Err(serde::de::Error::custom("invalid scope receipt history"));
            }
        }
        Ok(ledger)
    }
}

/// Admin capability supplied only to trusted host management, never callback intake.
///
/// A callback's `Arc<dyn HandoffStore>` cannot be upgraded to this subtrait.
/// Mutation, claim admission and current-authority checks must share the same
/// per-journal transaction. Stop/close invalidate existing claim generations;
/// resume increments generation and cannot revive any old claim. Exact retries
/// return original receipts after durability confirmation. Closed is final.
/// A new identity targeting the current disposition is Invalid; exact original
/// retries still return their retained receipt without spending a generation.
/// Reserve the last receipt slot for Stop/Closed; capacity cannot strand Active
/// policy without a host revocation path. Opaque journal bytes, pending inputs
/// and remote-effect uncertainty are retained.
#[async_trait]
pub trait ScopeAdminStore: HandoffStore {
    /// Atomically mutates host policy and retains immutable bounded retry evidence.
    async fn change_scope(
        &self,
        _journal: &JournalId,
        _change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        Err(ScopeAdminError::Unsupported)
    }
}

/// Host-resolved admin scope, separate from producer/session callback locators.
#[derive(Clone)]
pub struct ScopeAdmin {
    store: Arc<dyn ScopeAdminStore>,
    journal: JournalId,
}

impl ScopeAdmin {
    /// Binds an already admitted admin store to a host-selected journal.
    #[must_use]
    pub fn new(store: Arc<dyn ScopeAdminStore>, journal: JournalId) -> Self {
        Self { store, journal }
    }

    /// Changes only this host-bound journal; input carries no routing scope.
    pub async fn change(&self, change: ScopeChange) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        self.store.change_scope(&self.journal, change).await
    }
}
