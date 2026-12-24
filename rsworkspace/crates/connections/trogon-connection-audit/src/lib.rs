#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Protected `ConnectionAuditFact` history.
//!
//! The connection audit stream is authoritative for acceptance facts. The
//! writer appends the typed fact under a subject keyed by tenant, Connection
//! and invocation, and only returns an acknowledgement after JetStream has
//! stored it. A retry reuses the caller's deterministic event id and exact
//! payload; a lost acknowledgement is reconciled by reading the stored
//! message back rather than by assuming either success or failure.
//!
//! The reader never treats a relay journal as an accepted fact. It reads the
//! audit stream itself, verifies that the message subject and every identity
//! field agree with the requested binding, and applies the fact sequence:
//! acceptance precedes an optional terminal fact, and a completed or denied
//! invocation is not live acceptance.
//!
//! This crate deliberately does not define a new envelope or index field.
//! `ConnectionAuditFact` has no correlation-id field and the reviewed
//! `InvocationQuery` has no ConnectionRef, so correlation binding and broker
//! lookup are exact only when the caller supplies the same authoritative
//! key to both paths. The broker adapter resolves the Connection from the
//! live grant and accepts a `CorrelationProof` for the remaining binding.
//!
//! # Integration gaps that must not be papered over
//!
//! - Relay HTTP and MCP authority values do not currently expose the
//!   ConnectionRef, Agent principal, live permit/delegation, tenant NodeId,
//!   or request-byte count needed to build a complete accepted fact. The
//!   authoritative admission owner must add those fields before the relay
//!   can call `ConnectionAuditWriter`; a caller header cannot supply them.
//! - `IdentityProbeAuditRequest` has no invocation id, ConnectionRef, or
//!   initiating principal. A fresh Pending connection also has no committed
//!   configuration digest. The probe owner must supply those exact values;
//!   this crate does not synthesize a ConnectionRef or a grant.
//! - A correlation field or owner index would be needed to make correlation
//!   independently verifiable from the audit stream. Until that is reviewed,
//!   correlation is an explicit caller-supplied or `CorrelationProof` input,
//!   never a claim derived from a journal row alone.

mod key;
mod reader;
mod receipt;
pub mod relay_journal;
mod stream;
mod writer;

pub use key::{
    AUDIT_EVENT_NAMESPACE, AuditAuthorization, AuditEventKind, AuditFactKey, AuditFactKeyError, key_from_fact,
    relay_audit_event_id,
};
pub use reader::{AuditReadError, AuditReadQuery, AuditedFact, ConnectionAuditReader, CorrelationAssurance};
pub use receipt::AuditAck;
pub use stream::{
    CONNECTION_AUDIT_STREAM_NAME, CONNECTION_AUDIT_SUBJECT_PREFIX, ConnectionAuditStreamError,
    connection_audit_stream_config, open_connection_audit_stream, provision_connection_audit_stream,
    validate_connection_audit_stream,
};
pub use writer::{AuditWriteError, ConnectionAuditWriter, DEFAULT_AUDIT_ACK_TIMEOUT};
