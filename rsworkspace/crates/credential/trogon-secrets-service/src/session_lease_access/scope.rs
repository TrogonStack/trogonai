use std::fmt;

use trogon_identity_types::{PrincipalKind, SubjectPrincipal, SubjectPrincipalError};
use trogon_sealing::{SeriesId, StoreName, StreamName, TenantId};

use super::{SESSION_EVENTS_STORE, SessionLeaseOperation, SessionLeaseOperationError};
use crate::{TenantAccount, TenantAccountError};

/// Exact authorization inputs derived from a Session lease subject.
///
/// The tenant is an Account NKey with a validated checksum. The principal is
/// always a service: the subject grammar fixes the `service` kind token. The
/// series is always `<tenant>.SESSION_EVENTS`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SessionLeaseScope {
    tenant: TenantAccount,
    principal: SubjectPrincipal,
    operation: SessionLeaseOperation,
}

impl SessionLeaseScope {
    /// Builds a scope from trusted fields. The principal must be a service.
    pub fn from_fields(
        tenant: TenantAccount,
        principal: SubjectPrincipal,
        operation: SessionLeaseOperation,
    ) -> Result<Self, SessionLeaseScopeError> {
        if principal.kind() != PrincipalKind::Service {
            return Err(SessionLeaseScopeError::NotAService);
        }
        Ok(Self {
            tenant,
            principal,
            operation,
        })
    }

    /// Reads the scope from
    /// `{tenant}.sealing.v1.lease.service.{id}.SESSION_EVENTS.{seal|open}`.
    ///
    /// Rejects wildcards, extra suffixes, non-service kinds, non-Session stores
    /// and any subject that is not exactly that eight-token grammar.
    pub fn parse(subject: &str) -> Result<Self, SessionLeaseScopeError> {
        if subject.chars().any(|c| matches!(c, '*' | '>')) {
            return Err(SessionLeaseScopeError::Wildcard);
        }
        let tokens: Vec<&str> = subject.split('.').collect();
        let [tenant, "sealing", "v1", "lease", kind, id, store, operation] = tokens[..] else {
            return Err(SessionLeaseScopeError::OutsideEndpoint);
        };
        if store != SESSION_EVENTS_STORE {
            return Err(SessionLeaseScopeError::Store);
        }
        let tenant = TenantAccount::parse(tenant).map_err(SessionLeaseScopeError::Tenant)?;
        let principal = SubjectPrincipal::from_tokens(kind, id).map_err(SessionLeaseScopeError::Principal)?;
        if principal.kind() != PrincipalKind::Service {
            return Err(SessionLeaseScopeError::NotAService);
        }
        let operation = operation
            .parse::<SessionLeaseOperation>()
            .map_err(SessionLeaseScopeError::Operation)?;
        Ok(Self {
            tenant,
            principal,
            operation,
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn principal(&self) -> &SubjectPrincipal {
        &self.principal
    }

    pub fn operation(&self) -> SessionLeaseOperation {
        self.operation
    }

    /// The exact series this scope may seal or open.
    pub fn series(&self) -> SeriesId {
        let tenant = TenantId::new(self.tenant.as_str())
            .unwrap_or_else(|_| unreachable!("TenantAccount is a validated account public key"));
        let store = StreamName::new(SESSION_EVENTS_STORE)
            .unwrap_or_else(|_| unreachable!("SESSION_EVENTS is a valid stream name"));
        SeriesId::new(tenant, StoreName::from(store))
    }

    /// Renders the exact subject this scope authorizes.
    pub fn subject(&self) -> String {
        format!(
            "{}.sealing.v1.lease.{}.{}.{}",
            self.tenant, self.principal, SESSION_EVENTS_STORE, self.operation
        )
    }
}

impl fmt::Display for SessionLeaseScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.subject())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseScopeError {
    #[error("session lease subject is outside the SESSION_EVENTS lease endpoint")]
    OutsideEndpoint,
    #[error("session lease subject must not contain NATS wildcards")]
    Wildcard,
    #[error("session lease subject must name the SESSION_EVENTS store")]
    Store,
    #[error(transparent)]
    Tenant(#[from] TenantAccountError),
    #[error(transparent)]
    Principal(#[from] SubjectPrincipalError),
    #[error("session lease subject must name a service principal")]
    NotAService,
    #[error(transparent)]
    Operation(#[from] SessionLeaseOperationError),
}
