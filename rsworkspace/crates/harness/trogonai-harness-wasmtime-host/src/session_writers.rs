#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use crate::core::trogonstack::trogonai::{
    session_store::SessionError,
    session_writers::{self as wit},
    types::VersionedBytes,
};
use crate::{HostState, StorageFuture};
use std::sync::Arc;
use tokio::sync::Mutex;
use wasmtime::component::{Accessor, HasSelf, Resource};

/// Backend-owned writer. Its drop releases canonical exclusion.
pub trait WriterBackend: Send {
    /// Read fresh typed state under the retained lock.
    fn load(&mut self) -> StorageFuture<'_, Result<VersionedBytes, SessionError>>;
    /// Persist typed state without losing indeterminate outcomes.
    fn commit(&mut self, value: Vec<u8>, expected: Vec<u8>) -> StorageFuture<'_, Result<Vec<u8>, SessionError>>;
}
struct LeasedWriter {
    inner: Box<dyn WriterBackend>,
    _lease: Arc<crate::persistence_resources::Lease>,
}
impl WriterBackend for LeasedWriter {
    fn load(&mut self) -> StorageFuture<'_, Result<VersionedBytes, SessionError>> {
        self.inner.load()
    }
    fn commit(&mut self, value: Vec<u8>, expected: Vec<u8>) -> StorageFuture<'_, Result<Vec<u8>, SessionError>> {
        self.inner.commit(value, expected)
    }
}
type Writer = Arc<Mutex<Box<dyn WriterBackend>>>;
type Data = HasSelf<HostState>;
/// Fresh native writer retained across Manager admission.
pub trait StartupBackend: Send {
    /// Remove only a still-pristine session after a determinate refusal.
    fn discard(self: Box<Self>) -> StorageFuture<'static, Result<(), SessionError>>;
    /// Preserve the published session and release ownership.
    fn park(self: Box<Self>);
}
struct LeasedStartup {
    inner: Box<dyn StartupBackend>,
    _lease: Arc<crate::persistence_resources::Lease>,
}
type Startup = Option<LeasedStartup>;
impl wit::Host for HostState {}
impl wit::HostStartup for HostState {
    fn drop(&mut self, resource: Resource<wit::Startup>) -> wasmtime::Result<()> {
        self.table.delete(Resource::<Startup>::new_own(resource.rep()))?;
        Ok(())
    }
    fn park(&mut self, resource: Resource<wit::Startup>) {
        if let Ok(slot) = self.table.get_mut(&Resource::<Startup>::new_borrow(resource.rep()))
            && let Some(startup) = slot.take()
        {
            startup.inner.park();
        }
    }
}
impl wit::HostStartupWithStore<HostState> for Data {
    async fn discard(a: &Accessor<HostState, Self>, resource: Resource<wit::Startup>) -> Result<(), SessionError> {
        let startup = a.with(|mut access| {
            access
                .get()
                .table
                .get_mut(&Resource::<Startup>::new_borrow(resource.rep()))
                .map_err(|_| SessionError::NotFound)?
                .take()
                .ok_or(SessionError::NotFound)
        })?;
        startup.inner.discard().await
    }
}

impl wit::HostWriter for HostState {
    fn drop(&mut self, resource: Resource<wit::Writer>) -> wasmtime::Result<()> {
        self.table.delete(Resource::<Writer>::new_own(resource.rep()))?;
        Ok(())
    }
}
impl wit::HostWithStore<HostState> for Data {
    async fn list_summaries(
        a: &Accessor<HostState, Self>,
        parent: String,
        cursor: Option<wit::SummaryCursor>,
        limit: u32,
    ) -> Result<wit::SummaryPage, SessionError> {
        let (backend, scope) = a.with(|mut access| {
            let state = access.get();
            state.policy.session_access().map_err(|_| SessionError::NotFound)?;
            Ok((state.stores.sessions.clone(), state.store_scope.clone()))
        })?;
        backend.ordinary_list(scope, parent, cursor, limit).await
    }
    async fn ensure_managed(
        a: &Accessor<HostState, Self>,
        parent: String,
        request: Vec<u8>,
    ) -> Result<(), SessionError> {
        let (backend, scope) = a.with(|mut access| {
            let state = access.get();
            state.policy.session_access().map_err(|_| SessionError::NotFound)?;
            Ok((state.stores.sessions.clone(), state.store_scope.clone()))
        })?;
        backend.ensure_managed(scope, parent, request).await
    }
    async fn start(
        a: &Accessor<HostState, Self>,
        parent: String,
        id: String,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<Option<Resource<wit::Startup>>, SessionError> {
        let (backend, scope, lease) = a.with(|mut access| {
            let state = access.get();
            state.policy.session_access().map_err(|_| SessionError::NotFound)?;
            Ok((
                state.stores.sessions.clone(),
                state.store_scope.clone(),
                state.persistence_resources.acquire().ok_or(SessionError::TooLarge)?,
            ))
        })?;
        let Some(startup) = backend.child_start(scope, parent, id, model, effort).await? else {
            return Ok(None);
        };
        a.with(|mut access| {
            access
                .get()
                .table
                .push(Some(LeasedStartup {
                    inner: startup,
                    _lease: lease,
                }))
                .map(|r| Some(Resource::new_own(r.rep())))
                .map_err(|_| SessionError::Unavailable)
        })
    }

    async fn open(
        accessor: &Accessor<HostState, Self>,
        parent: String,
        id: String,
    ) -> Result<Resource<wit::Writer>, SessionError> {
        let (backend, scope, lease) = accessor.with(|mut access| {
            let state = access.get();
            state.policy.session_access().map_err(|_| SessionError::NotFound)?;
            Ok((
                state.stores.sessions.clone(),
                state.store_scope.clone(),
                state.persistence_resources.acquire().ok_or(SessionError::TooLarge)?,
            ))
        })?;
        let tx = backend.writer_open(scope, parent, id).await?;
        let tx: Box<dyn WriterBackend> = Box::new(LeasedWriter {
            inner: tx,
            _lease: lease,
        });
        accessor.with(|mut access| {
            access
                .get()
                .table
                .push(Arc::new(Mutex::new(tx)))
                .map(|r| Resource::new_own(r.rep()))
                .map_err(|_| SessionError::Unavailable)
        })
    }
}
fn writer(accessor: &Accessor<HostState, Data>, resource: Resource<wit::Writer>) -> Result<Writer, SessionError> {
    accessor.with(|mut access| {
        let state = access.get();
        state.policy.session_access().map_err(|_| SessionError::NotFound)?;
        state
            .table
            .get(&Resource::<Writer>::new_borrow(resource.rep()))
            .cloned()
            .map_err(|_| SessionError::NotFound)
    })
}
impl wit::HostWriterWithStore<HostState> for Data {
    async fn load(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Writer>,
    ) -> Result<VersionedBytes, SessionError> {
        writer(accessor, resource)?.lock().await.load().await
    }
    async fn commit(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Writer>,
        value: Vec<u8>,
        expected: Vec<u8>,
    ) -> Result<Vec<u8>, SessionError> {
        writer(accessor, resource)?.lock().await.commit(value, expected).await
    }
}
