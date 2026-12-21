//! Typed scheduler records held under the canonical control lock.

use crate::{communication_store, control_store};
use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_session::{
    child_store::SessionChildCapability, store::SessionStore, subagent_control::SubagentControlError,
    writable::SessionHost,
};
use trogonai_harness_types::SessionId;

/// Typed control operations. Implementors preserve identity and commit errors.
#[async_trait::async_trait(?Send)]
pub trait ControlRecords {
    /// Read fresh state, preserving missing versus malformed records.
    async fn load_optional(&mut self) -> Result<Option<control_store::Record>, control_store::LoadError>;
    /// Read an existing record.
    async fn load(&mut self) -> Result<control_store::Record, control_store::LoadError>;
    /// Save without collapsing indeterminate commit outcomes.
    async fn save(&mut self, record: &control_store::Record) -> Result<(), control_store::SaveError>;
}
#[async_trait::async_trait(?Send)]
impl ControlRecords for control_store::Store<'_> {
    async fn load_optional(&mut self) -> Result<Option<control_store::Record>, control_store::LoadError> {
        self.load_optional().await
    }
    async fn load(&mut self) -> Result<control_store::Record, control_store::LoadError> {
        self.load().await
    }
    async fn save(&mut self, record: &control_store::Record) -> Result<(), control_store::SaveError> {
        self.save(record).await
    }
}
/// Typed ledger operations. Implementors preserve identity and commit errors.
#[async_trait::async_trait(?Send)]
pub trait LedgerRecords {
    /// Read fresh state, preserving missing versus malformed records.
    async fn load_optional(&mut self) -> Result<Option<crate::communication::Ledger>, communication_store::LoadError>;
    /// Read an existing record.
    async fn load(&mut self) -> Result<crate::communication::Ledger, communication_store::LoadError>;
    /// Save without collapsing indeterminate commit outcomes.
    async fn save(&mut self, record: &crate::communication::Ledger) -> Result<(), communication_store::SaveError>;
}
#[async_trait::async_trait(?Send)]
impl LedgerRecords for communication_store::Store<'_> {
    async fn load_optional(&mut self) -> Result<Option<crate::communication::Ledger>, communication_store::LoadError> {
        self.load_optional().await
    }
    async fn load(&mut self) -> Result<crate::communication::Ledger, communication_store::LoadError> {
        self.load().await
    }
    async fn save(&mut self, record: &crate::communication::Ledger) -> Result<(), communication_store::SaveError> {
        self.save(record).await
    }
}
/// Native issuer borrowing the Manager's canonical backend.
pub struct NativeSchedulerPersistence<'a> {
    sessions: &'a SessionStore,
}
impl<'a> NativeSchedulerPersistence<'a> {
    /// Retain the existing backend authority.
    #[must_use]
    pub const fn new(sessions: &'a SessionStore) -> Self {
        Self { sessions }
    }
    /// Validate the session before granting a scope.
    ///
    /// # Errors
    /// Returns the canonical capability refusal.
    pub async fn open(&self, id: &SessionId) -> Result<NativeSchedulerScope, SubagentControlError> {
        Ok(NativeSchedulerScope {
            capability: self.sessions.open_subagent_control_writable(id).await?,
            id: id.clone(),
        })
    }
}
/// Validated native session scope with no public filesystem access.
pub struct NativeSchedulerScope {
    capability: SessionChildCapability,
    id: SessionId,
}
impl NativeSchedulerScope {
    /// Hold the shared control lock until the transaction is dropped.
    ///
    /// # Errors
    /// Preserves contention, unsupported locking and backend failures.
    pub async fn lock(
        mut self,
        host: &SessionHost<'_>,
    ) -> Result<NativeSchedulerTransaction, control_store::LockError> {
        let lock = control_store::Store::new(&mut self.capability, self.id.clone())
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await?;
        Ok(NativeSchedulerTransaction {
            _lock: Some(lock),
            capability: self.capability,
            id: self.id,
        })
    }
}
/// Control and communication state protected by one canonical lock.
pub struct NativeSchedulerTransaction {
    _lock: Option<PrivateFileLock>,
    capability: SessionChildCapability,
    id: SessionId,
}
#[async_trait::async_trait(?Send)]
impl ControlRecords for NativeSchedulerTransaction {
    async fn load_optional(&mut self) -> Result<Option<control_store::Record>, control_store::LoadError> {
        control_store::Store::new(&mut self.capability, self.id.clone())
            .load_optional()
            .await
    }
    async fn load(&mut self) -> Result<control_store::Record, control_store::LoadError> {
        control_store::Store::new(&mut self.capability, self.id.clone())
            .load()
            .await
    }
    async fn save(&mut self, record: &control_store::Record) -> Result<(), control_store::SaveError> {
        control_store::Store::new(&mut self.capability, self.id.clone())
            .save(record)
            .await
    }
}
#[async_trait::async_trait(?Send)]
impl LedgerRecords for NativeSchedulerTransaction {
    async fn load_optional(&mut self) -> Result<Option<crate::communication::Ledger>, communication_store::LoadError> {
        communication_store::Store::new(&mut self.capability, self.id.clone())
            .load_optional()
            .await
    }
    async fn load(&mut self) -> Result<crate::communication::Ledger, communication_store::LoadError> {
        communication_store::Store::new(&mut self.capability, self.id.clone())
            .load()
            .await
    }
    async fn save(&mut self, record: &crate::communication::Ledger) -> Result<(), communication_store::SaveError> {
        communication_store::Store::new(&mut self.capability, self.id.clone())
            .save(record)
            .await
    }
}

/// A locked record family. Dropping it releases the backend's control lock.
pub trait SchedulerTransaction {
    /// Control operations within this transaction.
    fn control(&mut self) -> &mut dyn ControlRecords;
    /// Communication operations within the same transaction.
    fn ledger(&mut self) -> &mut dyn LedgerRecords;
}
impl SchedulerTransaction for NativeSchedulerTransaction {
    fn control(&mut self) -> &mut dyn ControlRecords {
        self
    }
    fn ledger(&mut self) -> &mut dyn LedgerRecords {
        self
    }
}

/// Failure while opening or reading routing state before lock discovery.
#[derive(Debug, thiserror::Error)]
pub enum RoutingReadError {
    /// The backend refused session capability issuance.
    #[error(transparent)]
    Open(#[from] SubagentControlError),
    /// The ledger could not be decoded or read.
    #[error(transparent)]
    Load(#[from] communication_store::LoadError),
}

/// Host-issued scheduler authority, scoped to the embedding's session backend.
///
/// Implementors must validate session identity and retain the canonical lock
/// for the returned transaction's lifetime. Local guest resources need not be Send.
#[async_trait::async_trait(?Send)]
pub trait SchedulerPersistence {
    /// Read discovery state without granting mutation authority.
    async fn read_control(
        &self,
        id: &SessionId,
    ) -> Result<Option<control_store::Record>, crate::communication_manager::Error>;
    /// Read ledger routing before discovering the locks required for a response.
    async fn read_ledger(&self, id: &SessionId) -> Result<crate::communication::Ledger, RoutingReadError>;
    /// Validate and lock a session, preserving backend refusal semantics.
    async fn lock<'a>(
        &'a self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + 'a>, crate::communication_manager::Error>;
}
#[async_trait::async_trait(?Send)]
impl SchedulerPersistence for NativeSchedulerPersistence<'_> {
    async fn read_control(
        &self,
        id: &SessionId,
    ) -> Result<Option<control_store::Record>, crate::communication_manager::Error> {
        let mut capability = self.sessions.open_subagent_control_read_only(id).await?;
        Ok(control_store::Store::new(&mut capability, id.clone())
            .load_optional()
            .await?)
    }
    async fn read_ledger(&self, id: &SessionId) -> Result<crate::communication::Ledger, RoutingReadError> {
        let mut capability = self.sessions.open_subagent_control_read_only(id).await?;
        Ok(communication_store::Store::new(&mut capability, id.clone())
            .load()
            .await?)
    }
    async fn lock<'a>(
        &'a self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + 'a>, crate::communication_manager::Error> {
        Ok(Box::new(self.open(id).await?.lock(host).await?))
    }
}

#[async_trait::async_trait(?Send)]
impl SchedulerPersistence for SessionStore {
    async fn read_control(
        &self,
        id: &SessionId,
    ) -> Result<Option<control_store::Record>, crate::communication_manager::Error> {
        NativeSchedulerPersistence::new(self).read_control(id).await
    }
    async fn read_ledger(&self, id: &SessionId) -> Result<crate::communication::Ledger, RoutingReadError> {
        NativeSchedulerPersistence::new(self).read_ledger(id).await
    }
    async fn lock<'a>(
        &'a self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + 'a>, crate::communication_manager::Error> {
        Ok(Box::new(
            NativeSchedulerPersistence::new(self).open(id).await?.lock(host).await?,
        ))
    }
}

/// An owned backend lock released when dropped.
pub trait ManagedLock {}
impl ManagedLock for PrivateFileLock {}

/// Durable managed-child registry operations under the backend's registry lock.
#[async_trait::async_trait(?Send)]
pub trait ManagedRecords {
    /// Authorize managed issuance at an external boundary before reducing the registry.
    async fn prepare_work(
        &mut self,
        _operation: &str,
        _child: &SessionId,
        _timestamp: trogonai_harness_types::UnixMillis,
    ) -> Result<SessionId, crate::child_state::StoreSaveError> {
        Ok(_child.clone())
    }
    /// The host-scoped parent whose registry is held.
    fn parent_id(&self) -> &SessionId;
    /// Acquire the canonical children lock; the guard owns its release.
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn ManagedLock>, crate::child_state::StoreLockError>;
    /// Load fresh registry state.
    async fn load(&mut self) -> Result<crate::child_state::Registry, crate::child_state::StoreLoadError>;
    /// Save with native identity and indeterminate-commit semantics.
    async fn save(&mut self, registry: &crate::child_state::Registry)
    -> Result<(), crate::child_state::StoreSaveError>;
}
#[async_trait::async_trait(?Send)]
impl ManagedRecords for crate::child_state::Store<'_> {
    fn parent_id(&self) -> &SessionId {
        self.parent_id()
    }
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn ManagedLock>, crate::child_state::StoreLockError> {
        Ok(Box::new(self.acquire_lock(clock, timer, cancel).await?))
    }
    async fn load(&mut self) -> Result<crate::child_state::Registry, crate::child_state::StoreLoadError> {
        self.load().await
    }
    async fn save(
        &mut self,
        registry: &crate::child_state::Registry,
    ) -> Result<(), crate::child_state::StoreSaveError> {
        self.save(registry).await
    }
}

impl NativeSchedulerTransaction {
    pub(crate) async fn read(sessions: &SessionStore, id: &SessionId) -> Result<Self, SubagentControlError> {
        Ok(Self {
            _lock: None,
            capability: sessions.open_subagent_control_read_only(id).await?,
            id: id.clone(),
        })
    }
}

/// A backend-owned lock guard. Dropping it releases canonical control exclusion.
pub trait ControlLock {}
impl ControlLock for PrivateFileLock {}

/// Validated control authority, with locking independent of the record borrow.
#[async_trait::async_trait(?Send)]
pub trait ControlScope: ControlRecords {
    /// Retain the canonical control lock through the returned guard.
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn ControlLock>, control_store::LockError>;
}

/// Native control scope retaining the session capability privately.
pub struct NativeControlScope {
    transaction: NativeSchedulerTransaction,
}
impl NativeControlScope {
    /// Validate read-only authority without granting a writer.
    pub async fn read(sessions: &SessionStore, id: &SessionId) -> Result<Self, SubagentControlError> {
        Ok(Self {
            transaction: NativeSchedulerTransaction::read(sessions, id).await?,
        })
    }
    /// Validate writable authority without taking the control lock yet.
    pub async fn writable(sessions: &SessionStore, id: &SessionId) -> Result<Self, SubagentControlError> {
        Ok(Self {
            transaction: NativeSchedulerTransaction {
                _lock: None,
                capability: sessions.open_subagent_control_writable(id).await?,
                id: id.clone(),
            },
        })
    }
}
#[async_trait::async_trait(?Send)]
impl ControlRecords for NativeControlScope {
    async fn load_optional(&mut self) -> Result<Option<control_store::Record>, control_store::LoadError> {
        ControlRecords::load_optional(&mut self.transaction).await
    }
    async fn load(&mut self) -> Result<control_store::Record, control_store::LoadError> {
        ControlRecords::load(&mut self.transaction).await
    }
    async fn save(&mut self, record: &control_store::Record) -> Result<(), control_store::SaveError> {
        ControlRecords::save(&mut self.transaction, record).await
    }
}
#[async_trait::async_trait(?Send)]
impl ControlScope for NativeControlScope {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn ControlLock>, control_store::LockError> {
        control_store::Store::new(&mut self.transaction.capability, self.transaction.id.clone())
            .acquire_lock(clock, timer, cancel)
            .await
            .map(|guard| Box::new(guard) as Box<dyn ControlLock>)
    }
}

/// Backend-owned communication lock, released on drop.
pub trait LedgerLock {}
impl LedgerLock for PrivateFileLock {}
/// Typed communication authority with canonical locking.
#[async_trait::async_trait(?Send)]
pub trait LedgerScope: LedgerRecords {
    /// Acquire the communication lock without changing its namespace.
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn LedgerLock>, communication_store::LockError>;
}
/// Native adapter retaining the capability privately.
pub struct NativeLedgerScope {
    capability: SessionChildCapability,
    id: SessionId,
}
impl NativeLedgerScope {
    /// Adapt native authority for the named child.
    pub fn new(capability: SessionChildCapability, id: SessionId) -> Self {
        Self { capability, id }
    }
}
#[async_trait::async_trait(?Send)]
impl LedgerRecords for NativeLedgerScope {
    async fn load_optional(&mut self) -> Result<Option<crate::communication::Ledger>, communication_store::LoadError> {
        communication_store::Store::new(&mut self.capability, self.id.clone())
            .load_optional()
            .await
    }
    async fn load(&mut self) -> Result<crate::communication::Ledger, communication_store::LoadError> {
        communication_store::Store::new(&mut self.capability, self.id.clone())
            .load()
            .await
    }
    async fn save(&mut self, record: &crate::communication::Ledger) -> Result<(), communication_store::SaveError> {
        communication_store::Store::new(&mut self.capability, self.id.clone())
            .save(record)
            .await
    }
}
#[async_trait::async_trait(?Send)]
impl LedgerScope for NativeLedgerScope {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn LedgerLock>, communication_store::LockError> {
        Ok(Box::new(
            communication_store::Store::new(&mut self.capability, self.id.clone())
                .acquire_lock(clock, timer, cancel)
                .await?,
        ))
    }
}

#[async_trait::async_trait(?Send)]
impl ControlScope for control_store::Store<'_> {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn ControlLock>, control_store::LockError> {
        Ok(Box::new(self.acquire_lock(clock, timer, cancel).await?))
    }
}

#[async_trait::async_trait(?Send)]
impl LedgerScope for communication_store::Store<'_> {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn LedgerLock>, communication_store::LockError> {
        Ok(Box::new(self.acquire_lock(clock, timer, cancel).await?))
    }
}

/// Conversion at native convenience entrypoints.
pub trait IntoLedgerScope {
    /// Bind to the expected child identity.
    fn into_ledger_scope(self, id: SessionId) -> Box<dyn LedgerScope>;
}
impl IntoLedgerScope for SessionChildCapability {
    fn into_ledger_scope(self, id: SessionId) -> Box<dyn LedgerScope> {
        Box::new(NativeLedgerScope::new(self, id))
    }
}
impl IntoLedgerScope for Box<dyn LedgerScope> {
    fn into_ledger_scope(self, _: SessionId) -> Box<dyn LedgerScope> {
        self
    }
}

#[async_trait::async_trait(?Send)]
impl<T: ControlRecords + ?Sized> ControlRecords for &mut T {
    async fn load_optional(&mut self) -> Result<Option<control_store::Record>, control_store::LoadError> {
        (**self).load_optional().await
    }
    async fn load(&mut self) -> Result<control_store::Record, control_store::LoadError> {
        (**self).load().await
    }
    async fn save(&mut self, record: &control_store::Record) -> Result<(), control_store::SaveError> {
        (**self).save(record).await
    }
}
#[async_trait::async_trait(?Send)]
impl<T: ControlScope + ?Sized> ControlScope for &mut T {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn ControlLock>, control_store::LockError> {
        (**self).acquire_lock(clock, timer, cancel).await
    }
}

#[async_trait::async_trait(?Send)]
impl<T: LedgerRecords + ?Sized> LedgerRecords for &mut T {
    async fn load_optional(&mut self) -> Result<Option<crate::communication::Ledger>, communication_store::LoadError> {
        (**self).load_optional().await
    }
    async fn load(&mut self) -> Result<crate::communication::Ledger, communication_store::LoadError> {
        (**self).load().await
    }
    async fn save(&mut self, record: &crate::communication::Ledger) -> Result<(), communication_store::SaveError> {
        (**self).save(record).await
    }
}
#[async_trait::async_trait(?Send)]
impl<T: LedgerScope + ?Sized> LedgerScope for &mut T {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn LedgerLock>, communication_store::LockError> {
        (**self).acquire_lock(clock, timer, cancel).await
    }
}
