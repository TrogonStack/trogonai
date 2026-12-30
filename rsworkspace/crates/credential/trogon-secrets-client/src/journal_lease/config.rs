use trogon_nats::{DottedNatsToken, SubjectTokenViolationError};

use super::{
    JournalLeaseOperation, JournalLeasePermission, JournalLeaseStore, JournalLeaseTimeout, journal_lease_inbox_prefix,
    journal_lease_subject,
};
use crate::{RuntimeService, ServiceXkey, TenantAccount};

/// Trusted inputs a [`JournalLeaseClient`](crate::JournalLeaseClient) is
/// configured with once: the exact Account NKey, service principal,
/// boot-pinned journal store, open-only versus writer permission, boot-pinned
/// service xkey, and wait.
#[derive(Clone, Debug)]
pub struct JournalLeaseClientConfig {
    tenant: TenantAccount,
    runtime_service: RuntimeService,
    store: JournalLeaseStore,
    permission: JournalLeasePermission,
    service_xkey: ServiceXkey,
    timeout: JournalLeaseTimeout,
}

impl JournalLeaseClientConfig {
    pub fn new(
        tenant: TenantAccount,
        runtime_service: RuntimeService,
        store: JournalLeaseStore,
        permission: JournalLeasePermission,
        service_xkey: ServiceXkey,
    ) -> Self {
        Self {
            tenant,
            runtime_service,
            store,
            permission,
            service_xkey,
            timeout: JournalLeaseTimeout::default(),
        }
    }

    #[must_use = "with_* setters return `self` by value; assign or chain the result"]
    pub fn with_timeout(mut self, timeout: JournalLeaseTimeout) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn runtime_service(&self) -> &RuntimeService {
        &self.runtime_service
    }

    pub const fn store(&self) -> JournalLeaseStore {
        self.store
    }

    pub const fn permission(&self) -> JournalLeasePermission {
        self.permission
    }

    pub fn service_xkey(&self) -> &ServiceXkey {
        &self.service_xkey
    }

    pub const fn timeout(&self) -> JournalLeaseTimeout {
        self.timeout
    }

    /// Exact subject for `operation`, for matching broker grants without a
    /// live client.
    pub fn subject_for(&self, operation: JournalLeaseOperation) -> String {
        journal_lease_subject(&self.tenant, &self.runtime_service, self.store, operation)
    }

    pub fn subject_for_seal(&self) -> String {
        self.subject_for(JournalLeaseOperation::Seal)
    }

    pub fn subject_for_open(&self) -> String {
        self.subject_for(JournalLeaseOperation::Open)
    }

    /// Caller- and store-scoped `_INBOX.` prefix required by the journal lease
    /// server.
    ///
    /// Pass this to [`trogon_nats::connect_once_with_inbox_prefix`] when
    /// building the production transport this client will use.
    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, SubjectTokenViolationError> {
        journal_lease_inbox_prefix(&self.tenant, &self.runtime_service, self.store)
    }
}
