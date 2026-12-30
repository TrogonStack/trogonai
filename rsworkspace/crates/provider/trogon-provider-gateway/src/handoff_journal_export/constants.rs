//! Fixed inbox prefixes that match production journal holder wiring.

/// Invalidation-monitor reply inbox used by [`MonitoredJournal`](trogon_model_access::provider_connection::monitored_journal::MonitoredJournal).
pub(super) const MONITOR_INBOX_PREFIX: &str = "_INBOX.monitor";

/// Protected storage inbox for the sender holder (`HandoffJournalHolder::Sender`).
pub(super) const SENDER_STORAGE_INBOX_PREFIX: &str = "_INBOX.sender-data";

/// Protected storage inbox for the recipient holder (`HandoffJournalHolder::Recipient`).
pub(super) const RECIPIENT_STORAGE_INBOX_PREFIX: &str = "_INBOX.recipient-data";

/// Protected storage inbox for the recovery holder (`HandoffJournalHolder::Recovery`).
pub(super) const RECOVERY_STORAGE_INBOX_PREFIX: &str = "_INBOX.recovery-data";

/// JetStream stream backing `SEALING_KEY_INVALIDATIONS`.
pub(super) const INVALIDATION_STREAM: &str = "KV_SEALING_KEY_INVALIDATIONS";

/// Replica count required for managed journal streams.
pub(super) const JOURNAL_STREAM_REPLICAS: usize = 3;
