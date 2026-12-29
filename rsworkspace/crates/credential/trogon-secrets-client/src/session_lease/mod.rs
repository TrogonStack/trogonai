//! Client side of the Session event sealing lease call.
//!
//! [`SessionLeaseClient`] asks the secrets service for one SESSION_EVENTS data
//! key lease over core NATS request/reply on
//! `{tenant}.sealing.v1.lease.service.{id}.SESSION_EVENTS.{seal|open}`
//! (ADR#0083, `docs/reference/files-sealing-leases.md` specialized to Session).
//!
//! # Required reply inbox
//!
//! The Session lease server admits replies only under the caller-scoped prefix
//! from [`session_lease_inbox_prefix`]:
//! `_INBOX.<tenant>.service.<principal_id>.session-lease`. Connect the
//! production NATS client with [`trogon_nats::connect_once_with_inbox_prefix`]
//! (or `custom_inbox_prefix`) using that exact token before constructing this
//! client. async-nats appends a nonempty random suffix; a bare `_INBOX.` is
//! refused. Each call seals to a fresh ephemeral xkey and opens only with the
//! boot-pinned [`ServiceXkey`](crate::ServiceXkey). There is no plaintext
//! fallback and no grant cache.

mod client;
mod config;
mod constants;
mod error;
mod inbox;
mod operation;
mod permission;
mod subject;
mod timeout;
mod timeout_error;
mod watermark;
mod wire;

pub use client::SessionLeaseClient;
pub use config::SessionLeaseClientConfig;
pub use constants::{
    DEFAULT_SESSION_LEASE_TIMEOUT, MAX_SESSION_LEASE_TIMEOUT, SESSION_EVENTS_STORE, SESSION_LEASE_INBOX_SUFFIX,
};
pub use error::{SessionLeaseError, SessionLeaseRefusalReason};
pub use inbox::session_lease_inbox_prefix;
pub use operation::{SessionLeaseOperation, SessionLeaseOperationError};
pub use permission::SessionLeasePermission;
pub use subject::session_lease_subject;
pub use timeout::SessionLeaseTimeout;
pub use timeout_error::SessionLeaseTimeoutError;
pub use watermark::SessionInvalidationWatermark;
