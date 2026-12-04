//! Typed reservation access with a writer lock owned by the transaction.

use super::{LoadError, LockError, Record, SaveError, Store};
use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_session::{
    child_store::SessionChildCapability, store::SessionStore, subagent_control::SubagentControlError,
    writable::SessionHost,
};
use trogonai_harness_types::SessionId;

/// A host-issued, single-root writer. Implementors retain exclusive access until
/// drop, validate record identity, and preserve indeterminate commit errors.
#[async_trait::async_trait(?Send)]
pub trait ReservationTransaction {
    /// Authorize creation at an external persistence boundary before reserving its child.
    async fn prepare_create(
        &mut self,
        _entry: &super::Entry,
        _timestamp: trogonai_harness_types::UnixMillis,
    ) -> Result<SessionId, SaveError> {
        Ok(_entry.child_id.clone())
    }
    /// Read fresh canonical state under the retained lock.
    async fn load_optional(&mut self) -> Result<Option<Record>, LoadError>;
    /// Save typed state for this transaction's root under the retained lock.
    async fn save(&mut self, record: &Record) -> Result<(), SaveError>;
}

// Legacy callers already hold the lock themselves.
#[async_trait::async_trait(?Send)]
impl ReservationTransaction for Store<'_> {
    async fn load_optional(&mut self) -> Result<Option<Record>, LoadError> {
        Store::load_optional(self).await
    }
    async fn save(&mut self, record: &Record) -> Result<(), SaveError> {
        Store::save(self, record).await
    }
}

/// Issues reservation scopes from the runtime's canonical persistence family.
#[async_trait::async_trait(?Send)]
pub trait ReservationPersistence {
    /// Validate the root before admitting any operation identity.
    async fn open(&self, root: &SessionId) -> Result<Box<dyn ReservationScope + '_>, SubagentControlError>;
}

/// A validated root whose canonical writer lock has not yet been acquired.
#[async_trait::async_trait(?Send)]
pub trait ReservationScope {
    /// Retain the writer lock in the returned transaction until drop.
    async fn lock<'scope>(
        self: Box<Self>,
        host: &SessionHost<'_>,
    ) -> Result<Box<dyn ReservationTransaction + 'scope>, LockError>
    where
        Self: 'scope;
}

#[async_trait::async_trait(?Send)]
impl ReservationPersistence for NativeReservationPersistence<'_> {
    async fn open(&self, root: &SessionId) -> Result<Box<dyn ReservationScope + '_>, SubagentControlError> {
        Ok(Box::new(NativeReservationPersistence::open(self, root).await?))
    }
}

#[async_trait::async_trait(?Send)]
impl ReservationScope for NativeReservationScope {
    async fn lock<'scope>(
        self: Box<Self>,
        host: &SessionHost<'_>,
    ) -> Result<Box<dyn ReservationTransaction + 'scope>, LockError>
    where
        Self: 'scope,
    {
        Ok(Box::new(NativeReservationScope::lock(*self, host).await?))
    }
}

/// Native issuer borrowing the same session store as the manager and resolver.
pub struct NativeReservationPersistence<'a> {
    sessions: &'a SessionStore,
}
impl<'a> NativeReservationPersistence<'a> {
    /// Use the existing authoritative backend, without opening another store.
    #[must_use]
    pub const fn new(sessions: &'a SessionStore) -> Self {
        Self { sessions }
    }
    /// Validate backend scope and open one root for subsequent locking.
    ///
    /// # Errors
    /// Returns the canonical session capability refusal, including absent sessions.
    pub async fn open(&self, root: &SessionId) -> Result<NativeReservationScope, SubagentControlError> {
        Ok(NativeReservationScope {
            capability: self.sessions.open_subagent_control_writable(root).await?,
            root: root.clone(),
        })
    }
}

/// Validated native scope. It exposes no records or filesystem handles.
pub struct NativeReservationScope {
    capability: SessionChildCapability,
    root: SessionId,
}
impl NativeReservationScope {
    /// Acquire the canonical control lock before granting typed write access.
    ///
    /// # Errors
    /// Preserves busy, unsupported and backend lock failures.
    pub async fn lock(mut self, host: &SessionHost<'_>) -> Result<NativeReservationTransaction, LockError> {
        let lock = Store::new(&mut self.capability, self.root.clone())
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await?;
        Ok(NativeReservationTransaction {
            _lock: lock,
            scope: self,
        })
    }
}

/// Native single-root transaction. Dropping it releases the canonical lock.
pub struct NativeReservationTransaction {
    _lock: PrivateFileLock,
    scope: NativeReservationScope,
}
#[async_trait::async_trait(?Send)]
impl ReservationTransaction for NativeReservationTransaction {
    async fn load_optional(&mut self) -> Result<Option<Record>, LoadError> {
        Store::new(&mut self.scope.capability, self.scope.root.clone())
            .load_optional()
            .await
    }
    async fn save(&mut self, record: &Record) -> Result<(), SaveError> {
        Store::new(&mut self.scope.capability, self.scope.root.clone())
            .save(record)
            .await
    }
}
