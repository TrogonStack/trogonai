use trogon_nats::{DottedNatsToken, SubjectTokenViolationError};

use super::{
    SessionLeaseOperation, SessionLeasePermission, SessionLeaseTimeout, session_lease_inbox_prefix,
    session_lease_subject,
};
use crate::{RuntimeService, ServiceXkey, TenantAccount};

/// Trusted inputs a [`SessionLeaseClient`](crate::SessionLeaseClient) is
/// configured with once: the exact Account NKey, service principal,
/// open-only versus writer permission, boot-pinned service xkey, and wait.
#[derive(Clone, Debug)]
pub struct SessionLeaseClientConfig {
    tenant: TenantAccount,
    runtime_service: RuntimeService,
    permission: SessionLeasePermission,
    service_xkey: ServiceXkey,
    timeout: SessionLeaseTimeout,
}

impl SessionLeaseClientConfig {
    pub fn new(
        tenant: TenantAccount,
        runtime_service: RuntimeService,
        permission: SessionLeasePermission,
        service_xkey: ServiceXkey,
    ) -> Self {
        Self {
            tenant,
            runtime_service,
            permission,
            service_xkey,
            timeout: SessionLeaseTimeout::default(),
        }
    }

    #[must_use = "with_* setters return `self` by value; assign or chain the result"]
    pub fn with_timeout(mut self, timeout: SessionLeaseTimeout) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn runtime_service(&self) -> &RuntimeService {
        &self.runtime_service
    }

    pub const fn permission(&self) -> SessionLeasePermission {
        self.permission
    }

    pub fn service_xkey(&self) -> &ServiceXkey {
        &self.service_xkey
    }

    pub const fn timeout(&self) -> SessionLeaseTimeout {
        self.timeout
    }

    /// Exact subject for `operation`, for matching broker grants without a
    /// live client.
    pub fn subject_for(&self, operation: SessionLeaseOperation) -> String {
        session_lease_subject(&self.tenant, &self.runtime_service, operation)
    }

    pub fn subject_for_seal(&self) -> String {
        self.subject_for(SessionLeaseOperation::Seal)
    }

    pub fn subject_for_open(&self) -> String {
        self.subject_for(SessionLeaseOperation::Open)
    }

    /// Caller-scoped `_INBOX.` prefix required by the Session lease server.
    ///
    /// Pass this to [`trogon_nats::connect_once_with_inbox_prefix`] when
    /// building the production transport this client will use.
    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, SubjectTokenViolationError> {
        session_lease_inbox_prefix(&self.tenant, &self.runtime_service)
    }
}
