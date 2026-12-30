//! Decode exact runtime service grants into a store-scoped inventory.

use std::num::NonZeroUsize;

use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_key_custody::journal_generation::JournalStore;
use trogon_std::env::ReadEnv;

use super::JournalLeaseBootError;
use super::wire::JournalLeaseGrantWire;
use crate::TenantAccount;
use crate::journal_lease_access::{JournalLeaseOperation, JournalLeaseScope};
use crate::journal_lease_issuer::{JournalLeaseInventory, JournalLeaseInventoryError};
use crate::lease_nats::layered;

pub(super) fn inventory_for_store(
    tenant: &TenantAccount,
    store: JournalStore,
    capacity_env: &'static str,
    capacity_wire: Option<usize>,
    grants: Vec<JournalLeaseGrantWire>,
    env: &impl ReadEnv,
) -> Result<JournalLeaseInventory, JournalLeaseBootError> {
    let capacity_raw = match layered(env, capacity_env, capacity_wire.map(|value| value.to_string()))? {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| JournalLeaseBootError::InvalidCapacity { store: store.as_str() })?,
        None => {
            return Err(JournalLeaseBootError::MissingCapacity { store: store.as_str() });
        }
    };
    let capacity =
        NonZeroUsize::new(capacity_raw).ok_or(JournalLeaseBootError::InvalidCapacity { store: store.as_str() })?;

    if grants.is_empty() {
        return Err(JournalLeaseBootError::EnabledWithoutGrants { store: store.as_str() });
    }
    if grants.len() > capacity.get() {
        return Err(JournalLeaseBootError::CapacityExceeded {
            store: store.as_str(),
            capacity: capacity.get(),
            grants: grants.len(),
        });
    }

    let scopes = grants
        .into_iter()
        .map(|grant| decode_grant(tenant, store, grant))
        .collect::<Result<Vec<_>, _>>()?;
    JournalLeaseInventory::new(tenant.clone(), store, capacity, scopes).map_err(|error| match error {
        JournalLeaseInventoryError::Capacity => JournalLeaseBootError::EnabledWithoutGrants { store: store.as_str() },
        JournalLeaseInventoryError::Scope => JournalLeaseBootError::GrantScope { store: store.as_str() },
        JournalLeaseInventoryError::Duplicate => JournalLeaseBootError::DuplicateGrant { store: store.as_str() },
    })
}

fn decode_grant(
    tenant: &TenantAccount,
    store: JournalStore,
    grant: JournalLeaseGrantWire,
) -> Result<JournalLeaseScope, JournalLeaseBootError> {
    if grant.service.is_empty() || grant.service.chars().any(|c| matches!(c, '*' | '>')) {
        return Err(JournalLeaseBootError::Wildcard { store: store.as_str() });
    }
    let principal = SubjectPrincipal::from_tokens("service", &grant.service)
        .map_err(|_| JournalLeaseBootError::InvalidPrincipal { store: store.as_str() })?;
    if principal.kind() != PrincipalKind::Service {
        return Err(JournalLeaseBootError::InvalidPrincipal { store: store.as_str() });
    }
    let operation = grant
        .operation
        .parse::<JournalLeaseOperation>()
        .map_err(|_| JournalLeaseBootError::InvalidOperation { store: store.as_str() })?;
    JournalLeaseScope::from_fields(tenant.clone(), principal, store, operation)
        .map_err(|_| JournalLeaseBootError::InvalidPrincipal { store: store.as_str() })
}
