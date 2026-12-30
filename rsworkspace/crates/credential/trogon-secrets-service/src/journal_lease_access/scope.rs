use std::fmt;

use trogon_identity_types::{PrincipalKind, SubjectPrincipal, SubjectPrincipalError};
use trogon_key_custody::journal_generation::JournalStore;
use trogon_sealing::{SeriesId, StoreName, StreamName, TenantId};

use super::{JournalLeaseOperation, JournalLeaseOperationError};
use crate::{TenantAccount, TenantAccountError};

/// Exact authorization inputs derived from a managed journal lease subject.
///
/// The tenant is an Account NKey with a validated checksum. The principal is
/// always a service: the subject grammar fixes the `service` kind token. The
/// series is always `<tenant>.<PROVIDER_PRIMARY_COMPLETIONS|PROVIDER_SENDER_RECOVERIES>`.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub struct JournalLeaseScope {
    tenant: TenantAccount,
    principal: SubjectPrincipal,
    store: JournalStore,
    operation: JournalLeaseOperation,
}

impl JournalLeaseScope {
    /// Builds a scope from trusted fields. The principal must be a service.
    pub fn from_fields(
        tenant: TenantAccount,
        principal: SubjectPrincipal,
        store: JournalStore,
        operation: JournalLeaseOperation,
    ) -> Result<Self, JournalLeaseScopeError> {
        if principal.kind() != PrincipalKind::Service {
            return Err(JournalLeaseScopeError::NotAService);
        }
        Ok(Self {
            tenant,
            principal,
            store,
            operation,
        })
    }

    /// Reads the scope from
    /// `{tenant}.sealing.v1.lease.service.{id}.{PROVIDER_*}.{seal|open}`.
    ///
    /// Rejects wildcards, extra suffixes, non-service kinds, Session/Files or
    /// sibling stores outside the two managed journals, and any subject that is
    /// not exactly that eight-token grammar.
    pub fn parse(subject: &str) -> Result<Self, JournalLeaseScopeError> {
        if subject.chars().any(|c| matches!(c, '*' | '>')) {
            return Err(JournalLeaseScopeError::Wildcard);
        }
        let tokens: Vec<&str> = subject.split('.').collect();
        let [tenant, "sealing", "v1", "lease", kind, id, store, operation] = tokens[..] else {
            return Err(JournalLeaseScopeError::OutsideEndpoint);
        };
        let store = parse_store(store)?;
        let tenant = TenantAccount::parse(tenant).map_err(JournalLeaseScopeError::Tenant)?;
        let principal = SubjectPrincipal::from_tokens(kind, id).map_err(JournalLeaseScopeError::Principal)?;
        if principal.kind() != PrincipalKind::Service {
            return Err(JournalLeaseScopeError::NotAService);
        }
        let operation = operation
            .parse::<JournalLeaseOperation>()
            .map_err(JournalLeaseScopeError::Operation)?;
        Ok(Self {
            tenant,
            principal,
            store,
            operation,
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn principal(&self) -> &SubjectPrincipal {
        &self.principal
    }

    pub fn store(&self) -> JournalStore {
        self.store
    }

    pub fn operation(&self) -> JournalLeaseOperation {
        self.operation
    }

    /// The exact series this scope may seal or open.
    pub fn series(&self) -> SeriesId {
        journal_series(&self.tenant, self.store)
    }

    /// Renders the exact subject this scope authorizes.
    pub fn subject(&self) -> String {
        format!(
            "{}.sealing.v1.lease.{}.{}.{}",
            self.tenant,
            self.principal,
            self.store.as_str(),
            self.operation
        )
    }
}

impl fmt::Display for JournalLeaseScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.subject())
    }
}

pub(super) fn journal_series(tenant: &TenantAccount, store: JournalStore) -> SeriesId {
    let tenant = TenantId::new(tenant.as_str())
        .unwrap_or_else(|_| unreachable!("TenantAccount is a validated account public key"));
    let stream =
        StreamName::new(store.as_str()).unwrap_or_else(|_| unreachable!("JournalStore::as_str is a valid stream name"));
    SeriesId::new(tenant, StoreName::from(stream))
}

fn parse_store(raw: &str) -> Result<JournalStore, JournalLeaseScopeError> {
    if raw == JournalStore::PrimaryCompletions.as_str() {
        Ok(JournalStore::PrimaryCompletions)
    } else if raw == JournalStore::SenderRecoveries.as_str() {
        Ok(JournalStore::SenderRecoveries)
    } else {
        Err(JournalLeaseScopeError::Store)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseScopeError {
    #[error("journal lease subject is outside the managed provider-journal lease endpoint")]
    OutsideEndpoint,
    #[error("journal lease subject must not contain NATS wildcards")]
    Wildcard,
    #[error("journal lease subject must name PROVIDER_PRIMARY_COMPLETIONS or PROVIDER_SENDER_RECOVERIES")]
    Store,
    #[error(transparent)]
    Tenant(#[from] TenantAccountError),
    #[error(transparent)]
    Principal(#[from] SubjectPrincipalError),
    #[error("journal lease subject must name a service principal")]
    NotAService,
    #[error(transparent)]
    Operation(#[from] JournalLeaseOperationError),
}
