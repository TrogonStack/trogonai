//! Authority reads without lending private storage handles to the caller.

use super::*;

/// Durable grants and their revision, read from one authoritative ledger.
#[derive(Debug, Clone)]
pub struct DurableAuthority {
    /// Grants persisted by the root.
    pub grants: SessionGrants,
    /// Revision used by the resolver's second-pass race check.
    pub generation: u64,
}

/// Trusted persistence capability for the existing authority resolver.
///
/// Implementations must validate session ownership in their issued scope on
/// every read, distinguish missing records from malformed or unavailable state,
/// and return fresh durable values. Caller-provided identifiers confer no access.
/// This read capability cannot mutate scheduler state or issue filesystem handles.
#[async_trait::async_trait(?Send)]
pub trait AuthorityPersistence {
    /// Read a validated control record, preserving its parent and generation.
    async fn load_control(&self, id: &SessionId) -> Result<Option<control_store::Record>, ResolveError>;

    /// Read the root's grants and generation from the same persistence authority.
    async fn load_authority(&self, root: &SessionId) -> Result<DurableAuthority, ResolveError>;
}

/// Native adapter over the scheduler's existing authoritative session store.
pub struct NativeAuthorityPersistence<'store> {
    sessions: &'store SessionStore,
}

impl<'store> NativeAuthorityPersistence<'store> {
    /// Borrow the store already used by the native scheduler.
    #[must_use]
    pub const fn new(sessions: &'store SessionStore) -> Self {
        Self { sessions }
    }
}

#[async_trait::async_trait(?Send)]
impl AuthorityPersistence for NativeAuthorityPersistence<'_> {
    async fn load_control(&self, id: &SessionId) -> Result<Option<control_store::Record>, ResolveError> {
        let mut capability = self
            .sessions
            .open_subagent_control_read_only(id)
            .await
            .map_err(map_open)?;
        control_store::Store::new(&mut capability, id.clone())
            .load_optional()
            .await
            .map_err(map_control)
    }

    async fn load_authority(&self, root: &SessionId) -> Result<DurableAuthority, ResolveError> {
        let mut capability = self
            .sessions
            .open_subagent_control_read_only(root)
            .await
            .map_err(map_open)?;
        let ledger = communication_store::Store::new(&mut capability, root.clone())
            .load_optional()
            .await
            .map_err(map_communication)?;
        Ok(match ledger {
            Some(ledger) => DurableAuthority {
                grants: ledger.authority_grants().clone(),
                generation: ledger.authority_generation(),
            },
            None => DurableAuthority {
                grants: SessionGrants::new(),
                generation: 0,
            },
        })
    }
}

#[async_trait::async_trait(?Send)]
impl<T: AuthorityPersistence + ?Sized> AuthorityPersistence for Box<T> {
    async fn load_control(&self, id: &SessionId) -> Result<Option<control_store::Record>, ResolveError> {
        (**self).load_control(id).await
    }
    async fn load_authority(&self, root: &SessionId) -> Result<DurableAuthority, ResolveError> {
        (**self).load_authority(root).await
    }
}
