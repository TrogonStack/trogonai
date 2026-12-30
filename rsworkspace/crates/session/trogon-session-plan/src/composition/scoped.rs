use std::collections::BTreeMap;

use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_store::{SessionAdmissionLease, SessionKey};

use super::{SessionSourceAuthority, constants::MAX_SCOPED_SOURCE_GRANTS};
use crate::{PlanError, source};

/// [`SessionSourceAuthority`] for one exact Session and principal-specific leases.
///
/// Construction is the trusted deployment decision boundary. Grants must already
/// be independently issued and live. A lease clone must retain the same decision.
#[derive(Clone)]
pub struct ScopedSessionSource<L> {
    key: SessionKey,
    grants: BTreeMap<SubjectPrincipal, L>,
}

impl<L> ScopedSessionSource<L>
where
    L: SessionAdmissionLease + Clone,
{
    /// Bind independently issued live grants to one exact Session key.
    ///
    /// Requires a nonempty, uniquely principal-scoped, bounded grant set whose
    /// decisions are live at construction. Later authorization only matches the
    /// authenticated caller against that retained set.
    pub fn new(key: SessionKey, grants: impl IntoIterator<Item = (SubjectPrincipal, L)>) -> Result<Self, PlanError> {
        let mut map = BTreeMap::new();
        for (principal, lease) in grants {
            if map.len() >= MAX_SCOPED_SOURCE_GRANTS {
                return Err(PlanError::Limit);
            }
            source::live(&lease)?;
            if map.insert(principal, lease).is_some() {
                return Err(PlanError::InvalidPlan);
            }
        }
        if map.is_empty() {
            return Err(PlanError::Limit);
        }
        Ok(Self { key, grants: map })
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }
}

impl<L> SessionSourceAuthority for ScopedSessionSource<L>
where
    L: SessionAdmissionLease + Clone,
{
    type Lease = L;

    fn namespace(&self) -> &NatsToken {
        self.key.namespace()
    }

    async fn authorize_source(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<Self::Lease, PlanError> {
        if key != &self.key {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self.grants.get(caller).ok_or(PlanError::OriginalSourceMismatch)?;
        source::live(lease)?;
        Ok(lease.clone())
    }
}

#[cfg(test)]
mod tests;
