use std::time::Duration;

pub(crate) use crate::sealing_lease_transport::{
    MAX_GRANT_BYTES, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, REQUIRED_CUTOVER_SEQUENCE, WIRE_DEPTH, WIRE_FIELDS,
};

/// Literal store token for the primary completions journal series and subject.
pub const PROVIDER_PRIMARY_COMPLETIONS_STORE: &str = "PROVIDER_PRIMARY_COMPLETIONS";

/// Literal store token for the sender recovery journal series and subject.
pub const PROVIDER_SENDER_RECOVERIES_STORE: &str = "PROVIDER_SENDER_RECOVERIES";

/// Inbox suffix for a primary-completions journal lease connection.
///
/// Kept shorter than the JetStream store token so
/// `_INBOX.<tenant>.service.<id>.<suffix>` stays within the 128-byte
/// [`trogon_nats::DottedNatsToken`] limit. The exact store name still appears
/// only on the publish subject and series id.
pub const JOURNAL_PRIMARY_LEASE_INBOX_SUFFIX: &str = "journal-primary-lease";

/// Inbox suffix for a sender-recoveries journal lease connection.
pub const JOURNAL_SENDER_LEASE_INBOX_SUFFIX: &str = "journal-sender-lease";

/// How long a journal lease call waits when the caller sets nothing.
pub const DEFAULT_JOURNAL_LEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest a journal lease call may wait. A longer wait is refused rather
/// than clamped.
pub const MAX_JOURNAL_LEASE_TIMEOUT: Duration = Duration::from_secs(5);
