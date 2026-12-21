//! Native credential history for live custody material.
//!
//! This module folds the `secrets/credentials` stream for one live credential
//! and supplies the durable write-ahead journal for OAuth token-set refresh.
//!
//! The history is keyed by the exact opaque [`SecretRef`] and its immutable
//! `CredentialResourceParent`. Every command is decided against the generated
//! state, with the expected stream revision, expected bundle generation, and a
//! strictly monotonic refresh fence. `RefreshJournal` appends the dispatch
//! before the provider effect and records exactly one settlement, including
//! the atomic `invalid_grant` invalidation and the `AUTHORITY_WIDENED` cleanup
//! debt.
//!
//! [`CredentialHistoryStore::admit_refresh`] is the deny-before-read boundary:
//! it answers from folded state before a caller reads sealed token material.

mod codec;
mod commands;
mod error;
mod journal;
mod state;
mod store;

#[cfg(test)]
mod tests;

pub use codec::{CredentialHistoryEvent, CredentialHistoryPayloadError};
pub use commands::{
    CommitRefreshCommand, DispatchRefreshCommand, InvalidateCredentialCommand, PromoteTokenSet, ReconnectTokenSet,
    RecordCredentialCleanupDebtCommand, RecordRefreshOutcomeUnknownCommand, RejectRefreshCommand,
    RevokeCredentialCommand,
};
pub use error::{
    CredentialHistoryCommandError, CredentialHistoryEvolveError, CredentialHistoryStoreError, CredentialJournalError,
};
pub(crate) use state::provider_app_credential_parent;
pub use state::{CredentialHistoryState, authority_is_narrower, is_valid_resource_parent, is_valid_secret_ref};
pub use store::{
    CREDENTIAL_HISTORY_SNAPSHOT_BUCKET, CREDENTIAL_HISTORY_STREAM, CREDENTIAL_HISTORY_SUBJECT_PREFIX,
    CredentialHistoryRead, CredentialHistorySnapshot, CredentialHistoryStore, CredentialHistoryStoreConfig,
    CredentialHistorySubjects, RefreshAdmission, credential_history_stream_id,
};
