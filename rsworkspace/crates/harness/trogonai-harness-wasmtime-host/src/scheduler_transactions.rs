#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use crate::core::trogonstack::trogonai::{
    authority_reads::DurableRecord,
    scheduler_transactions::{self as wit, TransactionError},
};
use crate::{HostState, StorageFuture};
use std::sync::Arc;
use tokio::sync::Mutex;
use wasmtime::component::{Accessor, HasSelf, Resource};

/// Backend-owned transaction. Its drop releases canonical exclusion.
pub trait TransactionBackend: Send {
    /// Validate a typed command against independently retained host provenance.
    fn prepare_operation(
        &mut self,
        _kind: wit::RecordKind,
        _operation: String,
        _child: String,
        _timestamp_ms: i64,
    ) -> StorageFuture<'_, Result<String, TransactionError>> {
        Box::pin(async { Err(TransactionError::Unauthorized) })
    }
    /// Acquire an independently owned canonical record lock.
    fn acquire_lock(
        &mut self,
        _kind: wit::RecordKind,
    ) -> StorageFuture<'_, Result<Arc<trogonai_harness_host::private_state::PrivateFileLock>, TransactionError>> {
        Box::pin(async { Err(TransactionError::Unsupported) })
    }

    /// Read fresh typed state under the retained lock.
    fn load(&mut self, kind: wit::RecordKind) -> StorageFuture<'_, Result<Option<DurableRecord>, TransactionError>>;
    /// Persist typed state without losing indeterminate outcomes.
    fn save(&mut self, kind: wit::RecordKind, value: Vec<u8>) -> StorageFuture<'_, Result<(), TransactionError>>;
}
struct LeasedTransaction {
    inner: Box<dyn TransactionBackend>,
    _lease: Arc<crate::persistence_resources::Lease>,
}
impl TransactionBackend for LeasedTransaction {
    fn prepare_operation(
        &mut self,
        kind: wit::RecordKind,
        operation: String,
        child: String,
        timestamp_ms: i64,
    ) -> StorageFuture<'_, Result<String, TransactionError>> {
        self.inner.prepare_operation(kind, operation, child, timestamp_ms)
    }
    fn acquire_lock(
        &mut self,
        kind: wit::RecordKind,
    ) -> StorageFuture<'_, Result<Arc<trogonai_harness_host::private_state::PrivateFileLock>, TransactionError>> {
        self.inner.acquire_lock(kind)
    }
    fn load(&mut self, kind: wit::RecordKind) -> StorageFuture<'_, Result<Option<DurableRecord>, TransactionError>> {
        self.inner.load(kind)
    }
    fn save(&mut self, kind: wit::RecordKind, value: Vec<u8>) -> StorageFuture<'_, Result<(), TransactionError>> {
        self.inner.save(kind, value)
    }
}
struct ScopeLock {
    _guard: Arc<trogonai_harness_host::private_state::PrivateFileLock>,
    _lease: Arc<crate::persistence_resources::Lease>,
}
type Transaction = Arc<Mutex<Box<dyn TransactionBackend>>>;
type Data = HasSelf<HostState>;
impl wit::Host for HostState {}
impl wit::HostScopeLock for HostState {
    fn drop(&mut self, resource: Resource<wit::ScopeLock>) -> wasmtime::Result<()> {
        self.table.delete(Resource::<ScopeLock>::new_own(resource.rep()))?;
        Ok(())
    }
}

impl wit::HostTransaction for HostState {
    fn drop(&mut self, resource: Resource<wit::Transaction>) -> wasmtime::Result<()> {
        self.table.delete(Resource::<Transaction>::new_own(resource.rep()))?;
        Ok(())
    }
}
impl wit::HostWithStore<HostState> for Data {
    async fn open(
        accessor: &Accessor<HostState, Self>,
        parent: String,
        id: String,
        writable: bool,
    ) -> Result<Resource<wit::Transaction>, TransactionError> {
        let (backend, scope, lease) = accessor.with(|mut access| {
            let state = access.get();
            state
                .policy
                .session_access()
                .map_err(|_| TransactionError::Unauthorized)?;
            Ok((
                state.stores.sessions.clone(),
                state.store_scope.clone(),
                state
                    .persistence_resources
                    .acquire()
                    .ok_or(TransactionError::CapacityExceeded)?,
            ))
        })?;
        let tx = backend.transaction_open(scope, parent, id, writable).await?;
        let tx: Box<dyn TransactionBackend> = Box::new(LeasedTransaction {
            inner: tx,
            _lease: lease,
        });
        accessor.with(|mut access| {
            access
                .get()
                .table
                .push(Arc::new(Mutex::new(tx)))
                .map(|r| Resource::new_own(r.rep()))
                .map_err(|_| TransactionError::Unavailable)
        })
    }
    async fn open_scope(
        accessor: &Accessor<HostState, Self>,
        parent: String,
        id: String,
        writable: bool,
    ) -> Result<Resource<wit::Transaction>, TransactionError> {
        let (backend, scope, lease) = accessor.with(|mut access| {
            let state = access.get();
            state
                .policy
                .session_access()
                .map_err(|_| TransactionError::Unauthorized)?;
            Ok((
                state.stores.sessions.clone(),
                state.store_scope.clone(),
                state
                    .persistence_resources
                    .acquire()
                    .ok_or(TransactionError::CapacityExceeded)?,
            ))
        })?;
        let tx = backend.transaction_scope(scope, parent, id, writable).await?;
        let tx: Box<dyn TransactionBackend> = Box::new(LeasedTransaction {
            inner: tx,
            _lease: lease,
        });
        accessor.with(|mut access| {
            access
                .get()
                .table
                .push(Arc::new(Mutex::new(tx)))
                .map(|r| Resource::new_own(r.rep()))
                .map_err(|_| TransactionError::Unavailable)
        })
    }
}
fn transaction(
    accessor: &Accessor<HostState, Data>,
    resource: Resource<wit::Transaction>,
) -> Result<Transaction, TransactionError> {
    accessor.with(|mut access| {
        let state = access.get();
        state
            .policy
            .session_access()
            .map_err(|_| TransactionError::Unauthorized)?;
        state
            .table
            .get(&Resource::<Transaction>::new_borrow(resource.rep()))
            .cloned()
            .map_err(|_| TransactionError::Unauthorized)
    })
}
impl wit::HostTransactionWithStore<HostState> for Data {
    async fn prepare_operation(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Transaction>,
        kind: wit::RecordKind,
        operation: String,
        child: String,
        timestamp_ms: i64,
    ) -> Result<String, TransactionError> {
        transaction(accessor, resource)?
            .lock()
            .await
            .prepare_operation(kind, operation, child, timestamp_ms)
            .await
    }
    async fn acquire_lock(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Transaction>,
        kind: wit::RecordKind,
    ) -> Result<Resource<wit::ScopeLock>, TransactionError> {
        let lease = accessor
            .with(|mut access| access.get().persistence_resources.acquire())
            .ok_or(TransactionError::CapacityExceeded)?;
        let guard = transaction(accessor, resource)?.lock().await.acquire_lock(kind).await?;
        accessor.with(|mut access| {
            access
                .get()
                .table
                .push(ScopeLock {
                    _guard: guard,
                    _lease: lease,
                })
                .map(|r| Resource::new_own(r.rep()))
                .map_err(|_| TransactionError::Unavailable)
        })
    }

    async fn load(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Transaction>,
        kind: wit::RecordKind,
    ) -> Result<Option<DurableRecord>, TransactionError> {
        transaction(accessor, resource)?.lock().await.load(kind).await
    }
    async fn save(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Transaction>,
        kind: wit::RecordKind,
        value: Vec<u8>,
    ) -> Result<(), TransactionError> {
        transaction(accessor, resource)?.lock().await.save(kind, value).await
    }
}

#[cfg(test)]
mod tests;
