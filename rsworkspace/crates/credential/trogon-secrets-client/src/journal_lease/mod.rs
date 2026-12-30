//! Client side of managed provider journal sealing lease calls.
//!
//! [`JournalLeaseClient`] asks the secrets service for one
//! `PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES` data-key
//! lease over core NATS request/reply on
//! `{tenant}.sealing.v1.lease.service.{id}.{STORE}.{seal|open}`
//! (ADR#0083; Session profile specialized to the two journal stores).
//!
//! # Required reply inbox
//!
//! The journal lease server admits replies only under the caller- and
//! store-scoped prefix from [`journal_lease_inbox_prefix`]:
//! `_INBOX.<tenant>.service.<principal_id>.journal-primary-lease` or
//! `…journal-sender-lease`. Connect the production NATS client with
//! [`trogon_nats::connect_once_with_inbox_prefix`] (or `custom_inbox_prefix`)
//! using that exact token before constructing this client. async-nats appends
//! a nonempty random suffix; a bare `_INBOX.` is refused. Each call seals to a
//! fresh ephemeral xkey and opens only with the boot-pinned
//! [`ServiceXkey`](crate::ServiceXkey). There is no plaintext fallback and no
//! grant cache. Session subjects, inboxes, and `SESSION_EVENTS` series are
//! never used.

mod client;
mod config;
mod constants;
mod error;
mod inbox;
mod operation;
mod permission;
mod store;
mod subject;
mod timeout;
mod timeout_error;
mod watermark;
mod wire;

pub use client::JournalLeaseClient;
pub use config::JournalLeaseClientConfig;
pub use constants::{
    DEFAULT_JOURNAL_LEASE_TIMEOUT, JOURNAL_PRIMARY_LEASE_INBOX_SUFFIX, JOURNAL_SENDER_LEASE_INBOX_SUFFIX,
    MAX_JOURNAL_LEASE_TIMEOUT, PROVIDER_PRIMARY_COMPLETIONS_STORE, PROVIDER_SENDER_RECOVERIES_STORE,
};
pub use error::{JournalLeaseError, JournalLeaseRefusalReason};
pub use inbox::journal_lease_inbox_prefix;
pub use operation::{JournalLeaseOperation, JournalLeaseOperationError};
pub use permission::JournalLeasePermission;
pub use store::{JournalLeaseStore, JournalLeaseStoreError};
pub use subject::journal_lease_subject;
pub use timeout::JournalLeaseTimeout;
pub use timeout_error::JournalLeaseTimeoutError;
pub use watermark::JournalInvalidationWatermark;
