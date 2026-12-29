//! Guest scheduler and reservation adapters over canonical host transactions.
use crate::bindings::trogonstack::trogonai::scheduler_transactions::{
    self as wit, RecordKind, Transaction, TransactionError,
};
use std::rc::{Rc, Weak};
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::history_page::LoadHistoryPageError;
use trogonai_harness_session::subagent_control::SubagentBootstrapError;
use trogonai_harness_session::{
    child_store::ChildStoreError, subagent_control::SubagentControlError, writable::SessionHost,
};
use trogonai_harness_subagent::child_state::{self, StoreLoadError, StoreLockError, StoreSaveError};
use trogonai_harness_subagent::manager_persistence::ScopeError;
use trogonai_harness_subagent::scheduler_persistence::{
    ControlRecords, LedgerRecords, RoutingReadError, SchedulerPersistence, SchedulerTransaction,
};
use trogonai_harness_subagent::{communication_store, control_store, create_store};
use trogonai_harness_types::SessionId;

/// Scoped issuer. The host validates this parent and every requested session.
pub struct WasmSchedulerPersistence {
    parent: SessionId,
}
impl WasmSchedulerPersistence {
    /// Bind subsequent requests to the embedding's authorized parent tree.
    pub fn new(parent: SessionId) -> Self {
        Self { parent }
    }
    /// Issue a read or locked write transaction from the same backend.
    pub async fn transaction(&self, id: &SessionId, writable: bool) -> Result<WasmTransaction, TransactionError> {
        Ok(WasmTransaction {
            resource: Rc::new(wit::open(self.parent.as_str().to_owned(), id.as_str().to_owned(), writable).await?),
            id: id.clone(),
        })
    }
}
/// Owns the host resource and therefore its canonical lock until drop.
#[derive(Clone)]
pub struct WasmTransaction {
    resource: Rc<Transaction>,
    id: SessionId,
}
pub(crate) struct WeakTransaction {
    resource: Weak<Transaction>,
    id: SessionId,
}
impl WeakTransaction {
    pub(crate) fn upgrade(&self) -> Option<WasmTransaction> {
        Some(WasmTransaction {
            resource: self.resource.upgrade()?,
            id: self.id.clone(),
        })
    }
}
fn prepared_child(parent: &SessionId, id: String) -> Option<SessionId> {
    SessionId::new(id).ok().filter(|child| child != parent)
}

fn child(error: TransactionError) -> ChildStoreError {
    match error {
        TransactionError::PathUnsafe => ChildStoreError::PathUnsafe,
        TransactionError::PermissionsUnsupported => ChildStoreError::PermissionsUnsupported,
        TransactionError::Cancelled => ChildStoreError::LockCancelled,
        TransactionError::ReadOnly => ChildStoreError::ReadOnly,
        TransactionError::Busy => ChildStoreError::LockBusy,
        TransactionError::Unsupported => ChildStoreError::LockUnsupported,
        TransactionError::CommitIndeterminate | TransactionError::Unavailable => ChildStoreError::CommitIndeterminate,
        _ => ChildStoreError::Corrupt,
    }
}
impl WasmTransaction {
    pub(crate) fn downgrade(&self) -> WeakTransaction {
        WeakTransaction {
            resource: Rc::downgrade(&self.resource),
            id: self.id.clone(),
        }
    }

    async fn bytes(&self, kind: RecordKind) -> Result<Option<Vec<u8>>, TransactionError> {
        self.resource
            .load(kind)
            .await?
            .map(|record| {
                if record.session_id != self.id.as_str() || record.value.len() > 512 * 1024 {
                    return Err(TransactionError::InvalidRecord);
                }
                Ok(record.value)
            })
            .transpose()
    }
}
#[async_trait::async_trait(?Send)]
impl ControlRecords for WasmTransaction {
    async fn load_optional(&mut self) -> Result<Option<control_store::Record>, control_store::LoadError> {
        self.bytes(RecordKind::Control)
            .await
            .map_err(|e| match e {
                TransactionError::UnsupportedSchema(v) => control_store::LoadError::UnsupportedSchema(v),
                TransactionError::TooLarge => control_store::LoadError::TooLarge,
                TransactionError::InvalidRecord => control_store::LoadError::Invalid,
                e => control_store::LoadError::Child(child(e)),
            })?
            .map(|bytes| control_store::decode_transport(&bytes, &self.id))
            .transpose()
    }
    async fn load(&mut self) -> Result<control_store::Record, control_store::LoadError> {
        ControlRecords::load_optional(self)
            .await?
            .ok_or(control_store::LoadError::NotFound)
    }
    async fn save(&mut self, record: &control_store::Record) -> Result<(), control_store::SaveError> {
        let bytes = control_store::encode_transport(record, &self.id)?;
        if let Some(operation) = record.operations.last()
            && operation.code == trogonai_harness_subagent::operation::OutcomeCode::Configured
            && operation.generation == record.generation
        {
            let prepared = self
                .resource
                .prepare_operation(
                    RecordKind::Control,
                    operation.id.as_str().to_owned(),
                    self.id.as_str().to_owned(),
                    record.updated_at_ms.as_millis(),
                )
                .await
                .map_err(|e| control_store::SaveError::Child(child(e)))?;
            if prepared != self.id.as_str() {
                return Err(control_store::SaveError::IdentityMismatch);
            }
        }
        self.resource
            .save(RecordKind::Control, bytes)
            .await
            .map_err(|e| match e {
                TransactionError::IdentityMismatch => control_store::SaveError::IdentityMismatch,
                TransactionError::TooLarge => control_store::SaveError::TooLarge,
                TransactionError::InvalidRecord => control_store::SaveError::Inconsistent,
                e => control_store::SaveError::Child(child(e)),
            })
    }
}
#[async_trait::async_trait(?Send)]
impl LedgerRecords for WasmTransaction {
    async fn load_optional(
        &mut self,
    ) -> Result<Option<trogonai_harness_subagent::communication::Ledger>, communication_store::LoadError> {
        self.bytes(RecordKind::Ledger)
            .await
            .map_err(|e| match e {
                TransactionError::UnsupportedSchema(v) => communication_store::LoadError::UnsupportedSchema(v),
                TransactionError::TooLarge => communication_store::LoadError::TooLarge,
                TransactionError::InvalidRecord => communication_store::LoadError::Invalid,
                e => communication_store::LoadError::Child(child(e)),
            })?
            .map(|bytes| communication_store::decode_transport(&bytes, &self.id))
            .transpose()
    }
    async fn load(
        &mut self,
    ) -> Result<trogonai_harness_subagent::communication::Ledger, communication_store::LoadError> {
        LedgerRecords::load_optional(self)
            .await?
            .ok_or(communication_store::LoadError::NotFound)
    }
    async fn save(
        &mut self,
        record: &trogonai_harness_subagent::communication::Ledger,
    ) -> Result<(), communication_store::SaveError> {
        let bytes = communication_store::encode_transport(record)?;
        communication_store::decode_transport(&bytes, &self.id)
            .map_err(|_| communication_store::SaveError::IdentityMismatch)?;
        self.resource
            .save(RecordKind::Ledger, bytes)
            .await
            .map_err(|e| match e {
                TransactionError::IdentityMismatch => communication_store::SaveError::IdentityMismatch,
                TransactionError::TooLarge => communication_store::SaveError::TooLarge,
                TransactionError::CapacityExceeded => communication_store::SaveError::CapacityExceeded,
                TransactionError::InvalidRecord => communication_store::SaveError::Invalid,
                e => communication_store::SaveError::Child(child(e)),
            })
    }
}
impl SchedulerTransaction for WasmTransaction {
    fn control(&mut self) -> &mut dyn ControlRecords {
        self
    }
    fn ledger(&mut self) -> &mut dyn LedgerRecords {
        self
    }
}
#[async_trait::async_trait(?Send)]
impl SchedulerPersistence for WasmSchedulerPersistence {
    async fn read_control(
        &self,
        id: &SessionId,
    ) -> Result<Option<control_store::Record>, trogonai_harness_subagent::communication_manager::Error> {
        let mut tx = self
            .transaction(id, false)
            .await
            .map_err(|e| SubagentControlError::ChildStore(child(e)))?;
        Ok(ControlRecords::load_optional(&mut tx).await?)
    }
    async fn read_ledger(
        &self,
        id: &SessionId,
    ) -> Result<trogonai_harness_subagent::communication::Ledger, RoutingReadError> {
        let mut tx = self
            .transaction(id, false)
            .await
            .map_err(|e| SubagentControlError::ChildStore(child(e)))?;
        Ok(LedgerRecords::load(&mut tx).await?)
    }
    async fn lock<'a>(
        &'a self,
        _host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + 'a>, trogonai_harness_subagent::communication_manager::Error> {
        Ok(Box::new(self.transaction(id, true).await.map_err(|e| match e {
            TransactionError::Busy => control_store::LockError::Busy,
            TransactionError::Unsupported => control_store::LockError::Unsupported,
            e => control_store::LockError::Child(child(e)),
        })?))
    }
}
#[async_trait::async_trait(?Send)]
impl create_store::persistence::ReservationPersistence for WasmSchedulerPersistence {
    async fn open(
        &self,
        root: &SessionId,
    ) -> Result<Box<dyn create_store::persistence::ReservationScope + '_>, SubagentControlError> {
        // Validate at scope issuance without acquiring the writer lock early.
        self.transaction(root, false)
            .await
            .map_err(|e| SubagentControlError::ChildStore(child(e)))?
            .bytes(RecordKind::Reservation)
            .await
            .map_err(|e| SubagentControlError::ChildStore(child(e)))?;
        Ok(Box::new(WasmReservationScope {
            parent: self.parent.clone(),
            root: root.clone(),
        }))
    }
}
struct WasmReservationScope {
    parent: SessionId,
    root: SessionId,
}
#[async_trait::async_trait(?Send)]
impl create_store::persistence::ReservationScope for WasmReservationScope {
    async fn lock<'scope>(
        self: Box<Self>,
        _host: &SessionHost<'_>,
    ) -> Result<Box<dyn create_store::persistence::ReservationTransaction + 'scope>, create_store::LockError>
    where
        Self: 'scope,
    {
        Ok(Box::new(
            WasmSchedulerPersistence::new(self.parent)
                .transaction(&self.root, true)
                .await
                .map_err(|e| match e {
                    TransactionError::Busy => create_store::LockError::Busy,
                    TransactionError::Unsupported => create_store::LockError::Unsupported,
                    e => create_store::LockError::Child(child(e)),
                })?,
        ))
    }
}
#[async_trait::async_trait(?Send)]
impl create_store::persistence::ReservationTransaction for WasmTransaction {
    async fn prepare_create(
        &mut self,
        entry: &create_store::Entry,
        timestamp: trogonai_harness_types::UnixMillis,
    ) -> Result<SessionId, create_store::SaveError> {
        if entry.child_id == self.id {
            return Err(create_store::SaveError::IdentityMismatch);
        }
        self.resource
            .prepare_operation(
                RecordKind::Reservation,
                entry.operation_id.as_str().to_owned(),
                entry.child_id.as_str().to_owned(),
                timestamp.as_millis(),
            )
            .await
            .map_err(|e| create_store::SaveError::Child(child(e)))
            .and_then(|id| prepared_child(&self.id, id).ok_or(create_store::SaveError::IdentityMismatch))
    }
    async fn load_optional(&mut self) -> Result<Option<create_store::Record>, create_store::LoadError> {
        self.bytes(RecordKind::Reservation)
            .await
            .map_err(|e| match e {
                TransactionError::UnsupportedSchema(v) => create_store::LoadError::UnsupportedSchema(v),
                TransactionError::TooLarge => create_store::LoadError::TooLarge,
                TransactionError::InvalidRecord => create_store::LoadError::Invalid,
                e => create_store::LoadError::Child(child(e)),
            })?
            .map(|bytes| create_store::decode_transport(&bytes, &self.id))
            .transpose()
    }
    async fn save(&mut self, record: &create_store::Record) -> Result<(), create_store::SaveError> {
        let bytes = create_store::encode_transport(record, &self.id)?;
        self.resource
            .save(RecordKind::Reservation, bytes)
            .await
            .map_err(|e| match e {
                TransactionError::IdentityMismatch => create_store::SaveError::IdentityMismatch,
                TransactionError::TooLarge => create_store::SaveError::TooLarge(create_store::RecordTooLargeError),
                e => create_store::SaveError::Child(child(e)),
            })
    }
}

/// Standalone guest Manager services over the canonical host session backend.
pub struct WasmManagerPersistence {
    transactions: WasmSchedulerPersistence,
}
impl WasmManagerPersistence {
    /// Bind Manager operations to the authorized parent tree.
    pub fn new(parent: SessionId) -> Self {
        Self {
            transactions: WasmSchedulerPersistence::new(parent),
        }
    }
}
impl trogonai_harness_subagent::relationship_persistence::RelationshipPersistence for WasmManagerPersistence {
    fn relationships<'a>(
        &'a self,
        parent: &'a SessionId,
    ) -> Box<dyn trogonai_harness_subagent::relationship_persistence::RelationshipRecords + 'a> {
        Box::new(crate::relationship_persistence::WasmRelationships {
            parent: self.transactions.parent.clone(),
            target: parent.clone(),
        })
    }
}
#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::manager_persistence::ManagerPersistence for WasmManagerPersistence {
    async fn read(&self, id: &SessionId) -> Result<Box<dyn SchedulerTransaction + '_>, SubagentControlError> {
        Ok(Box::new(self.transactions.transaction(id, false).await.map_err(
            |e| match e {
                TransactionError::NotFound => {
                    SubagentControlError::Open(trogonai_harness_session::log::SessionOpenError::NotFound)
                }
                e => SubagentControlError::ChildStore(child(e)),
            },
        )?))
    }
    async fn lock(
        &self,
        _host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + '_>, trogonai_harness_subagent::manager_persistence::ScopeError> {
        Ok(Box::new(self.transactions.transaction(id, true).await.map_err(
            |e| match e {
                TransactionError::NotFound => ScopeError::Open(SubagentControlError::Open(
                    trogonai_harness_session::log::SessionOpenError::NotFound,
                )),
                TransactionError::Busy => ScopeError::Lock(control_store::LockError::Busy),
                TransactionError::Unsupported => ScopeError::Lock(control_store::LockError::Unsupported),
                e => ScopeError::Open(SubagentControlError::ChildStore(child(e))),
            },
        )?))
    }
    async fn bootstrap(
        &self,
        id: &SessionId,
    ) -> Result<
        trogonai_harness_session::subagent_control::SubagentBootstrapMetadata,
        trogonai_harness_session::subagent_control::SubagentBootstrapError,
    > {
        let v = crate::bindings::trogonstack::trogonai::manager_services::bootstrap(
            self.transactions.parent.as_str().to_owned(),
            id.as_str().to_owned(),
        )
        .await
        .map_err(crate::manager_errors::bootstrap_error)?;
        if v.name.len() > 64 * 1024 || v.model.len() > 4096 || v.effort.len() > 4096 {
            return Err(SubagentBootstrapError::NotThisSession);
        }
        Ok(trogonai_harness_session::subagent_control::SubagentBootstrapMetadata {
            name: v.name,
            preferences: DurableSessionPreferences {
                provider: None,
                model: trogonai_harness_types::ModelId::new(v.model)
                    .map_err(|_| SubagentBootstrapError::NotThisSession)?,
                effort: serde_json::from_str(&v.effort).map_err(|_| SubagentBootstrapError::NotThisSession)?,
                fast_mode: v.fast_mode,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(v.service_tier),
            },
        })
    }
    async fn invalidate(
        &self,
        host: &SessionHost<'_>,
    ) -> Result<(), trogonai_harness_session::listing::IndexWriteError> {
        let _ = host;
        crate::bindings::trogonstack::trogonai::manager_services::invalidate(
            self.transactions.parent.as_str().to_owned(),
        )
        .await
        .map_err(crate::manager_errors::invalidate_error)
    }
    async fn history(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<trogonai_harness_session::HistoryPage, trogonai_harness_session::history_page::LoadHistoryPageError>
    {
        let _ = host;
        let limit = u32::try_from(limit).map_err(|_| LoadHistoryPageError::InvalidHistoryPageLimit)?;
        let v = crate::bindings::trogonstack::trogonai::manager_services::history(
            self.transactions.parent.as_str().to_owned(),
            id.as_str().to_owned(),
            cursor.map(str::to_owned),
            limit,
        )
        .await
        .map_err(crate::manager_errors::history_error)?;
        if v.session_id != id.as_str()
            || v.turns.len() > 16 * 1024 * 1024
            || v.next_cursor.as_ref().is_some_and(|c| c.len() > 1024)
        {
            return Err(LoadHistoryPageError::CorruptSession);
        }
        Ok(trogonai_harness_session::HistoryPage {
            session_id: id.clone(),
            revision_ms: trogonai_harness_types::UnixMillis::new(v.revision_ms),
            history_len: v.history_len as usize,
            turns: serde_json::from_slice(&v.turns).map_err(|_| LoadHistoryPageError::CorruptSession)?,
            next_cursor: v.next_cursor,
        })
    }
}

impl WasmSchedulerPersistence {
    /// Issue unlocked record authority. Lock guards retain independent host resources.
    pub async fn scope(&self, id: &SessionId, writable: bool) -> Result<WasmTransaction, TransactionError> {
        Ok(WasmTransaction {
            resource: Rc::new(
                wit::open_scope(self.parent.as_str().to_owned(), id.as_str().to_owned(), writable).await?,
            ),
            id: id.clone(),
        })
    }
}
struct ScopeLock {
    _resource: wit::ScopeLock,
}
impl trogonai_harness_subagent::scheduler_persistence::ControlLock for ScopeLock {}
impl trogonai_harness_subagent::scheduler_persistence::LedgerLock for ScopeLock {}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::scheduler_persistence::ControlScope for WasmTransaction {
    async fn acquire_lock(
        &mut self,
        _: &dyn trogonai_harness_host::Clock,
        _: &dyn trogonai_harness_host::Timer,
        _: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::ControlLock>, control_store::LockError> {
        let resource = self
            .resource
            .acquire_lock(RecordKind::Control)
            .await
            .map_err(|e| match e {
                TransactionError::Busy => control_store::LockError::Busy,
                TransactionError::Unsupported => control_store::LockError::Unsupported,
                e => control_store::LockError::Child(child(e)),
            })?;
        Ok(Box::new(ScopeLock { _resource: resource }))
    }
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::scheduler_persistence::LedgerScope for WasmTransaction {
    async fn acquire_lock(
        &mut self,
        _: &dyn trogonai_harness_host::Clock,
        _: &dyn trogonai_harness_host::Timer,
        _: &trogonai_harness_host::CancelToken,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerLock>, communication_store::LockError>
    {
        let resource = self
            .resource
            .acquire_lock(RecordKind::Ledger)
            .await
            .map_err(|e| match e {
                TransactionError::Busy => communication_store::LockError::Busy,
                TransactionError::Unsupported => communication_store::LockError::Unsupported,
                e => communication_store::LockError::Child(child(e)),
            })?;
        Ok(Box::new(ScopeLock { _resource: resource }))
    }
}

impl trogonai_harness_subagent::scheduler_persistence::ManagedLock for ScopeLock {}
#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::scheduler_persistence::ManagedRecords for WasmTransaction {
    async fn prepare_work(
        &mut self,
        operation: &str,
        child_id: &SessionId,
        timestamp: trogonai_harness_types::UnixMillis,
    ) -> Result<SessionId, trogonai_harness_subagent::child_state::StoreSaveError> {
        if child_id == &self.id {
            return Err(StoreSaveError::IdentityMismatch);
        }
        self.resource
            .prepare_operation(
                RecordKind::Managed,
                operation.to_owned(),
                child_id.as_str().to_owned(),
                timestamp.as_millis(),
            )
            .await
            .map_err(|e| trogonai_harness_subagent::child_state::StoreSaveError::Child(child(e)))
            .and_then(|id| prepared_child(&self.id, id).ok_or(StoreSaveError::IdentityMismatch))
    }
    fn parent_id(&self) -> &SessionId {
        &self.id
    }
    async fn acquire_lock(
        &mut self,
        _: &dyn trogonai_harness_host::Clock,
        _: &dyn trogonai_harness_host::Timer,
        _: &trogonai_harness_host::CancelToken,
    ) -> Result<
        Box<dyn trogonai_harness_subagent::scheduler_persistence::ManagedLock>,
        trogonai_harness_subagent::child_state::StoreLockError,
    > {
        let resource = self
            .resource
            .acquire_lock(RecordKind::Managed)
            .await
            .map_err(|e| match e {
                TransactionError::Busy => StoreLockError::Busy,
                TransactionError::Unsupported => StoreLockError::Unsupported,
                e => StoreLockError::Child(child(e)),
            })?;
        Ok(Box::new(ScopeLock { _resource: resource }))
    }
    async fn load(
        &mut self,
    ) -> Result<trogonai_harness_subagent::child_state::Registry, trogonai_harness_subagent::child_state::StoreLoadError>
    {
        let bytes = self
            .bytes(RecordKind::Managed)
            .await
            .map_err(|e| StoreLoadError::Child(child(e)))?
            .ok_or(StoreLoadError::Invalid)?;
        Ok(child_state::parse_registry(
            std::str::from_utf8(&bytes).map_err(|_| StoreLoadError::Invalid)?,
            self.id.as_str(),
        )?)
    }
    async fn save(
        &mut self,
        registry: &trogonai_harness_subagent::child_state::Registry,
    ) -> Result<(), trogonai_harness_subagent::child_state::StoreSaveError> {
        let bytes = child_state::render_registry(registry).map_err(|_| StoreSaveError::Invalid)?;
        child_state::parse_registry(&bytes, self.id.as_str()).map_err(|_| StoreSaveError::IdentityMismatch)?;
        self.resource
            .save(RecordKind::Managed, bytes.into_bytes())
            .await
            .map_err(|e| StoreSaveError::Child(child(e)))
    }
}
