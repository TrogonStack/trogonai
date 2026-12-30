//! Dedicated environment knobs for journal lease boot material.
//!
//! These never fall back to release `NATS_*`, Session lease, or shared
//! `TROGON_SECRETS_XKEY_SEED` settings.

pub(super) const PRIMARY_XKEY_SEED_ENV: &str = "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_XKEY_SEED";
pub(super) const RECOVERY_XKEY_SEED_ENV: &str = "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_XKEY_SEED";
pub(super) const PRIMARY_CAPACITY_ENV: &str = "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_CAPACITY";
pub(super) const RECOVERY_CAPACITY_ENV: &str = "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_CAPACITY";

pub(super) const PRIMARY_ISSUER_INBOX: &str = "_INBOX.journal.primary.issuer";
pub(super) const PRIMARY_MONITOR_INBOX: &str = "_INBOX.journal.primary.monitor";
pub(super) const PRIMARY_HISTORY_INBOX: &str = "_INBOX.journal.primary.history";
pub(super) const RECOVERY_ISSUER_INBOX: &str = "_INBOX.journal.recovery.issuer";
pub(super) const RECOVERY_MONITOR_INBOX: &str = "_INBOX.journal.recovery.monitor";
pub(super) const RECOVERY_HISTORY_INBOX: &str = "_INBOX.journal.recovery.history";
