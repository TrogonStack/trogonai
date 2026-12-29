use trogon_nats::{DottedNatsToken, SubjectTokenViolationError};

use super::constants::SESSION_LEASE_INBOX_SUFFIX;
use crate::{RuntimeService, TenantAccount};

/// Caller-scoped reply inbox prefix the Session lease server admits, including its operation namespace.
///
/// ```text
/// _INBOX.<tenant>.service.<principal_id>.session-lease
/// ```
///
/// Connect the production NATS client with
/// [`trogon_nats::connect_once_with_inbox_prefix`] or
/// `ConnectOptions::custom_inbox_prefix` using this exact token. async-nats then
/// appends a nonempty random suffix under that prefix, so replies are
/// `_INBOX.<tenant>.service.<principal_id>.session-lease.<suffix>`. A bare
/// `_INBOX.` or any prefix outside this caller scope is refused by the server.
pub fn session_lease_inbox_prefix(
    tenant: &TenantAccount,
    runtime_service: &RuntimeService,
) -> Result<DottedNatsToken, SubjectTokenViolationError> {
    DottedNatsToken::new(format!(
        "_INBOX.{tenant}.{runtime_service}.{SESSION_LEASE_INBOX_SUFFIX}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{runtime_service, tenant};

    #[test]
    fn builds_the_caller_scoped_prefix_broker_grants_admit() {
        let tenant = tenant();
        let service = runtime_service();
        let prefix = session_lease_inbox_prefix(&tenant, &service).unwrap();
        assert_eq!(prefix.as_str(), format!("_INBOX.{tenant}.{service}.session-lease"));
    }
}
