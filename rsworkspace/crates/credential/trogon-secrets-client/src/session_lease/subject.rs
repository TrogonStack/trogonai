use super::SessionLeaseOperation;
use super::constants::SESSION_EVENTS_STORE;
use crate::{RuntimeService, TenantAccount};

/// Exact Session lease subject for one trusted tenant, service principal, and
/// operation.
///
/// ```text
/// <tenant>.sealing.v1.lease.service.<principal_id>.SESSION_EVENTS.<seal|open>
/// ```
///
/// Broker grant matching uses this exact string: wildcards and other stores
/// never match. The reply inbox is separate authorization material: connect
/// with [`super::session_lease_inbox_prefix`] via
/// [`trogon_nats::connect_once_with_inbox_prefix`], not a bare `_INBOX.`.
pub fn session_lease_subject(
    tenant: &TenantAccount,
    runtime_service: &RuntimeService,
    operation: SessionLeaseOperation,
) -> String {
    format!("{tenant}.sealing.v1.lease.{runtime_service}.{SESSION_EVENTS_STORE}.{operation}")
}
