//! Exact boot-time grants for one journal issuer.
use std::{collections::BTreeSet, num::NonZeroUsize};

use crate::TenantAccount;
use crate::journal_lease_access::{JournalLeaseScope, JournalStore};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum JournalLeaseInventoryError {
    #[error("journal lease inventory must have at least one grant and fit the configured capacity")]
    Capacity,
    #[error("journal lease grant does not match the configured tenant and store")]
    Scope,
    #[error("duplicate journal lease grant")]
    Duplicate,
}

pub struct JournalLeaseInventory {
    pub(super) tenant: TenantAccount,
    pub(super) store: JournalStore,
    pub(super) capacity: NonZeroUsize,
    pub(super) scopes: BTreeSet<JournalLeaseScope>,
}

impl JournalLeaseInventory {
    /// The tenant and store come from deployment authority, independently of the grants.
    pub fn new(
        tenant: TenantAccount,
        store: JournalStore,
        capacity: NonZeroUsize,
        grants: impl IntoIterator<Item = JournalLeaseScope>,
    ) -> Result<Self, JournalLeaseInventoryError> {
        let mut scopes = BTreeSet::new();
        for scope in grants {
            if scope.tenant() != &tenant || scope.store() != store {
                return Err(JournalLeaseInventoryError::Scope);
            }
            if !scopes.insert(scope) {
                return Err(JournalLeaseInventoryError::Duplicate);
            }
            if scopes.len() > capacity.get() {
                return Err(JournalLeaseInventoryError::Capacity);
            }
        }
        if scopes.is_empty() {
            return Err(JournalLeaseInventoryError::Capacity);
        }
        Ok(Self {
            tenant,
            store,
            capacity,
            scopes,
        })
    }
}

#[cfg(test)]
mod tests;
