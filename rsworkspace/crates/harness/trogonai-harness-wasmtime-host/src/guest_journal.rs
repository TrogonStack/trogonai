//! An application-issued journal capability bound to one component session.
#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
    MAX_LOAD_BYTES,
};
use trogonai_harness_types::{ContentHash, SessionId};
use wasmtime::component::{Accessor, HasSelf, Resource};

use crate::core::trogonstack::trogonai::guest_journal as wit;
use crate::{HostState, StoreScope};

/// The native application's grant. A session id supplied by a guest cannot create one.
#[derive(Clone)]
pub struct JournalAuthority {
    pub(crate) scope: StoreScope,
    session: SessionId,
    store: Arc<dyn JournalStore>,
    id: JournalId,
    epoch: JournalEpoch,
}

impl JournalAuthority {
    /// Binds an authorized journal's current epoch to an account, workspace and session.
    pub async fn new(
        scope: StoreScope,
        session: SessionId,
        store: Arc<dyn JournalStore>,
        id: JournalId,
    ) -> Result<Self, JournalStoreError> {
        let epoch = store.load(&id, LoadBounds::default()).await?.cursor.epoch;
        Ok(Self {
            scope,
            session,
            store,
            id,
            epoch,
        })
    }
}

#[derive(Clone)]
struct JournalResource {
    grant: JournalAuthority,
    _lease: Arc<crate::persistence_resources::Lease>,
}

type Data = HasSelf<HostState>;

impl wit::Host for HostState {}
impl wit::HostHostJournal for HostState {
    fn drop(&mut self, resource: Resource<wit::HostJournal>) -> wasmtime::Result<()> {
        self.table
            .delete(Resource::<JournalResource>::new_own(resource.rep()))?;
        Ok(())
    }
}

impl wit::HostWithStore<HostState> for Data {
    async fn open(
        accessor: &Accessor<HostState, Self>,
        session_id: String,
    ) -> Result<Resource<wit::HostJournal>, wit::JournalError> {
        let grant = accessor.with(|mut access| {
            let state = access.get();
            state
                .policy
                .session_access()
                .map_err(|_| wit::JournalError::Unauthorized)?;
            state
                .journal_authority
                .as_ref()
                .filter(|grant| grant.scope == state.store_scope && grant.session.as_str() == session_id)
                .cloned()
                .ok_or(wit::JournalError::Unauthorized)
        })?;
        let loaded = grant
            .store
            .load(&grant.id, LoadBounds::default())
            .await
            .map_err(error)?;
        if loaded.cursor.epoch != grant.epoch {
            return Err(wit::JournalError::Fenced);
        }
        accessor.with(|mut access| {
            let state = access.get();
            state
                .policy
                .session_access()
                .map_err(|_| wit::JournalError::Unauthorized)?;
            if grant.scope != state.store_scope
                || !state
                    .journal_authority
                    .as_ref()
                    .is_some_and(|current| same_grant(current, &grant))
            {
                return Err(wit::JournalError::Unauthorized);
            }
            let resource = JournalResource {
                grant,
                _lease: state
                    .persistence_resources
                    .acquire()
                    .ok_or(wit::JournalError::Unavailable)?,
            };
            state
                .table
                .push(resource)
                .map(|resource| Resource::new_own(resource.rep()))
                .map_err(|_| wit::JournalError::Unavailable)
        })
    }
}

fn same_grant(current: &JournalAuthority, retained: &JournalAuthority) -> bool {
    current.scope == retained.scope
        && current.session == retained.session
        && current.id == retained.id
        && current.epoch == retained.epoch
        && Arc::ptr_eq(&current.store, &retained.store)
}

fn resource(
    accessor: &Accessor<HostState, Data>,
    handle: Resource<wit::HostJournal>,
) -> Result<JournalResource, wit::JournalError> {
    accessor.with(|mut access| {
        let state = access.get();
        state
            .policy
            .session_access()
            .map_err(|_| wit::JournalError::Unauthorized)?;
        let resource = state
            .table
            .get(&Resource::<JournalResource>::new_borrow(handle.rep()))
            .map_err(|_| wit::JournalError::Unauthorized)?;
        if resource.grant.scope != state.store_scope
            || !state
                .journal_authority
                .as_ref()
                .is_some_and(|current| same_grant(current, &resource.grant))
        {
            return Err(wit::JournalError::Unauthorized);
        }
        Ok(resource.clone())
    })
}

impl wit::HostHostJournalWithStore<HostState> for Data {
    async fn load(
        accessor: &Accessor<HostState, Self>,
        handle: Resource<wit::HostJournal>,
        max_bytes: u32,
        max_events: u32,
    ) -> Result<wit::JournalLoad, wit::JournalError> {
        let resource = resource(accessor, handle)?;
        let bounds = LoadBounds::new(max_bytes as usize, max_events as usize).map_err(error)?;
        let loaded = resource
            .grant
            .store
            .load(&resource.grant.id, bounds)
            .await
            .map_err(error)?;
        if loaded.cursor.epoch != resource.grant.epoch {
            return Err(wit::JournalError::Fenced);
        }
        let bytes = loaded
            .events
            .iter()
            .try_fold(loaded.snapshot.as_ref().map_or(0, Vec::len), |sum, bytes| {
                sum.checked_add(bytes.len())
            })
            .ok_or(wit::JournalError::TooLarge)?;
        if bytes > bounds.bytes() || loaded.events.len() > bounds.events() {
            return Err(wit::JournalError::TooLarge);
        }
        Ok(wit::JournalLoad {
            position: to_wit(loaded.cursor),
            snapshot: loaded.snapshot,
            events: loaded.events,
        })
    }

    async fn append(
        accessor: &Accessor<HostState, Self>,
        handle: Resource<wit::HostJournal>,
        expected: wit::Cursor,
        event: Vec<u8>,
    ) -> Result<wit::Cursor, wit::JournalError> {
        if event.len() > MAX_LOAD_BYTES {
            return Err(wit::JournalError::TooLarge);
        }
        let resource = resource(accessor, handle)?;
        let expected = from_wit(expected)?;
        if expected.epoch != resource.grant.epoch {
            return Err(wit::JournalError::Fenced);
        }
        resource
            .grant
            .store
            .append(&resource.grant.id, expected, &event)
            .await
            .map(to_wit)
            .map_err(error)
    }

    async fn checkpoint(
        accessor: &Accessor<HostState, Self>,
        handle: Resource<wit::HostJournal>,
        expected: wit::Cursor,
        snapshot: Vec<u8>,
    ) -> Result<(), wit::JournalError> {
        if snapshot.len() > MAX_LOAD_BYTES {
            return Err(wit::JournalError::TooLarge);
        }
        let resource = resource(accessor, handle)?;
        let expected = from_wit(expected)?;
        if expected.epoch != resource.grant.epoch {
            return Err(wit::JournalError::Fenced);
        }
        resource
            .grant
            .store
            .checkpoint(&resource.grant.id, expected, &snapshot)
            .await
            .map_err(error)
    }

    async fn put_blob(
        accessor: &Accessor<HostState, Self>,
        handle: Resource<wit::HostJournal>,
        digest: Vec<u8>,
        bytes: Vec<u8>,
    ) -> Result<(), wit::JournalError> {
        if bytes.len() > MAX_LOAD_BYTES {
            return Err(wit::JournalError::TooLarge);
        }
        let digest = digest_from_bytes(&digest)?;
        if ContentHash::of(&bytes) != digest {
            return Err(wit::JournalError::Invalid);
        }
        let resource = resource(accessor, handle)?;
        resource
            .grant
            .store
            .put_blob_at_epoch(&resource.grant.id, resource.grant.epoch, &digest, &bytes)
            .await
            .map_err(error)
    }

    async fn get_blob(
        accessor: &Accessor<HostState, Self>,
        handle: Resource<wit::HostJournal>,
        digest: Vec<u8>,
    ) -> Result<Option<Vec<u8>>, wit::JournalError> {
        let digest = digest_from_bytes(&digest)?;
        let resource = resource(accessor, handle)?;
        let bytes = resource
            .grant
            .store
            .get_blob_at_epoch(&resource.grant.id, resource.grant.epoch, &digest)
            .await
            .map_err(error)?;
        if bytes
            .as_ref()
            .is_some_and(|bytes| bytes.len() > MAX_LOAD_BYTES || ContentHash::of(bytes) != digest)
        {
            return Err(wit::JournalError::Invalid);
        }
        Ok(bytes)
    }
}

fn digest_from_bytes(bytes: &[u8]) -> Result<ContentHash, wit::JournalError> {
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| wit::JournalError::Invalid)?;
    Ok(ContentHash::from_bytes(bytes))
}
fn from_wit(cursor: wit::Cursor) -> Result<JournalCursor, wit::JournalError> {
    Ok(JournalCursor {
        epoch: JournalEpoch::new(NonZeroU64::new(cursor.epoch).ok_or(wit::JournalError::Invalid)?),
        sequence: JournalSequence::new(cursor.sequence),
    })
}
fn to_wit(cursor: JournalCursor) -> wit::Cursor {
    wit::Cursor {
        epoch: cursor.epoch.get(),
        sequence: cursor.sequence.get(),
    }
}
fn error(error: JournalStoreError) -> wit::JournalError {
    match error {
        JournalStoreError::Fenced => wit::JournalError::Fenced,
        JournalStoreError::ConflictingAppend => wit::JournalError::ConflictingAppend,
        JournalStoreError::Unavailable => wit::JournalError::Unavailable,
        JournalStoreError::TooLarge => wit::JournalError::TooLarge,
        JournalStoreError::Invalid => wit::JournalError::Invalid,
        JournalStoreError::BlobsUnsupported => wit::JournalError::BlobsUnsupported,
    }
}
