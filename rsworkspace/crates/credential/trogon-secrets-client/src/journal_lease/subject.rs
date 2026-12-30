use super::JournalLeaseOperation;
use super::JournalLeaseStore;
use crate::{RuntimeService, TenantAccount};

/// Exact journal lease subject for one trusted tenant, service principal,
/// boot-pinned store, and operation.
///
/// ```text
/// <tenant>.sealing.v1.lease.service.<principal_id>.<STORE>.<seal|open>
/// ```
///
/// Broker grant matching uses this exact string: wildcards, `SESSION_EVENTS`,
/// and the other journal store never match. The reply inbox is separate
/// authorization material: connect with [`super::journal_lease_inbox_prefix`]
/// via [`trogon_nats::connect_once_with_inbox_prefix`], not a bare `_INBOX.`.
pub fn journal_lease_subject(
    tenant: &TenantAccount,
    runtime_service: &RuntimeService,
    store: JournalLeaseStore,
    operation: JournalLeaseOperation,
) -> String {
    format!("{tenant}.sealing.v1.lease.{runtime_service}.{store}.{operation}")
}
