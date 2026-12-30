use trogon_nats::{DottedNatsToken, SubjectTokenViolationError};

use super::JournalLeaseStore;
use crate::{RuntimeService, TenantAccount};

/// Caller- and store-scoped reply inbox prefix the journal lease server admits.
///
/// ```text
/// _INBOX.<tenant>.service.<principal_id>.journal-primary-lease
/// _INBOX.<tenant>.service.<principal_id>.journal-sender-lease
/// ```
///
/// Connect the production NATS client with
/// [`trogon_nats::connect_once_with_inbox_prefix`] or
/// `ConnectOptions::custom_inbox_prefix` using this exact token. async-nats then
/// appends a nonempty random suffix under that prefix. A bare `_INBOX.`, a
/// Session `session-lease` prefix, or the other journal store's suffix is
/// refused. Store tokens stay on the publish subject; inbox suffixes are short
/// enough for the 128-byte dotted-token limit.
pub fn journal_lease_inbox_prefix(
    tenant: &TenantAccount,
    runtime_service: &RuntimeService,
    store: JournalLeaseStore,
) -> Result<DottedNatsToken, SubjectTokenViolationError> {
    DottedNatsToken::new(format!("_INBOX.{tenant}.{runtime_service}.{}", store.inbox_suffix()))
}

#[cfg(test)]
mod tests;
