#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use crate::core::trogonstack::trogonai::authority_reads::{self as wit, ReadError};
use crate::{HostState, SessionBackend, StoreScope};
use std::sync::Arc;
use wasmtime::component::{Accessor, HasSelf, Resource};

#[derive(Clone)]
struct Reader {
    backend: Arc<dyn SessionBackend>,
    scope: StoreScope,
    parent: String,
    root: String,
    _lease: Arc<crate::persistence_resources::Lease>,
}

type Data = HasSelf<HostState>;
impl wit::Host for HostState {}
impl wit::HostAuthorityReader for HostState {
    fn drop(&mut self, resource: Resource<wit::AuthorityReader>) -> wasmtime::Result<()> {
        self.table.delete(Resource::<Reader>::new_own(resource.rep()))?;
        Ok(())
    }
}
impl wit::HostWithStore<HostState> for Data {
    async fn open(
        accessor: &Accessor<HostState, Self>,
        parent: String,
    ) -> Result<Resource<wit::AuthorityReader>, ReadError> {
        trogonai_harness_types::SessionId::new(&parent).map_err(|_| ReadError::Unauthorized)?;
        let mut reader = accessor.with(|mut access| {
            let state = access.get();
            state.policy.session_access().map_err(|_| ReadError::Unauthorized)?;
            Ok(Reader {
                backend: state.stores.sessions.clone(),
                scope: state.store_scope.clone(),
                parent,
                root: String::new(),
                _lease: state.persistence_resources.acquire().ok_or(ReadError::Unavailable)?,
            })
        })?;
        reader.root = reader
            .backend
            .authority_open(&reader.scope, reader.parent.clone())
            .await?;
        accessor.with(|mut access| {
            access
                .get()
                .table
                .push(reader)
                .map(|r| Resource::new_own(r.rep()))
                .map_err(|_| ReadError::Unavailable)
        })
    }
}
impl wit::HostAuthorityReaderWithStore<HostState> for Data {
    async fn control(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::AuthorityReader>,
        id: String,
    ) -> Result<Option<wit::DurableRecord>, ReadError> {
        read(accessor, resource, id, true).await
    }
    async fn authority(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::AuthorityReader>,
        id: String,
    ) -> Result<Option<wit::DurableRecord>, ReadError> {
        read(accessor, resource, id, false).await
    }
}
async fn read(
    accessor: &Accessor<HostState, Data>,
    resource: Resource<wit::AuthorityReader>,
    id: String,
    control: bool,
) -> Result<Option<wit::DurableRecord>, ReadError> {
    let reader = accessor.with(|mut access| {
        let state = access.get();
        state.policy.session_access().map_err(|_| ReadError::Unauthorized)?;
        state
            .table
            .get(&Resource::<Reader>::new_borrow(resource.rep()))
            .cloned()
            .map_err(|_| ReadError::Unauthorized)
    })?;
    let value = reader
        .backend
        .authority_read(&reader.scope, reader.parent, reader.root, id.clone(), control)
        .await?;
    let expected = trogonai_harness_types::SessionId::new(&id).map_err(|_| ReadError::Unauthorized)?;
    if let Some(bytes) = &value {
        if control {
            trogonai_harness_subagent::control_store::decode_transport(bytes, &expected)
                .map_err(|_| ReadError::InvalidRecord)?;
        } else {
            trogonai_harness_subagent::communication_store::decode_transport(bytes, &expected)
                .map_err(|_| ReadError::InvalidRecord)?;
        }
    }
    Ok(value.map(|value| wit::DurableRecord { session_id: id, value }))
}
