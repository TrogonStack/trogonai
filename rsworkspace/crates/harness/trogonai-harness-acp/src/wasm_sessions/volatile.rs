use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_types::SessionId;

use super::constants::MAX_CANONICAL_BYTES;
use super::{SessionEntry, StoreError, StoredSession, WasmSessionStore};

/// One versioned session held only for the lifetime of its host.
#[derive(Clone, Default)]
pub struct VolatileStore(Rc<RefCell<Option<StoredSession>>>);

impl VolatileStore {
    pub(crate) fn session_id(&self) -> Option<SessionId> {
        self.0.borrow().as_ref().map(|stored| stored.state.id.clone())
    }
}

#[async_trait(?Send)]
impl WasmSessionStore for VolatileStore {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        Ok(self
            .0
            .borrow()
            .as_ref()
            .filter(|stored| stored.state.id == *id)
            .cloned())
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        let mut held = self.0.borrow_mut();
        if held.as_ref().is_some_and(|stored| stored.state.id != state.id) {
            return Err(StoreError::InvalidSessionId);
        }
        if held.as_ref().map(|stored| stored.revision.as_str()) != expected {
            return Err(StoreError::RevisionConflict);
        }
        let mut encoded = String::new();
        trogonai_harness_session::durable_state_codec::encode_state(&mut encoded, state)
            .map_err(|_| StoreError::InvalidDurableState)?;
        if encoded.len() > MAX_CANONICAL_BYTES {
            return Err(StoreError::TooLarge);
        }
        let previous = expected
            .map(str::parse::<u64>)
            .transpose()
            .map_err(|_| StoreError::InvalidRevision)?
            .unwrap_or(0);
        let revision = previous.checked_add(1).ok_or(StoreError::Unavailable)?.to_string();
        *held = Some(StoredSession {
            state: state.clone(),
            revision: revision.clone(),
        });
        Ok(revision)
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        Ok(self
            .0
            .borrow()
            .as_ref()
            .map(|stored| SessionEntry {
                id: stored.state.id.clone(),
                updated_at: stored.state.updated_at,
            })
            .into_iter()
            .collect())
    }

    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        if self.0.borrow().as_ref().is_some_and(|stored| stored.state.id == *id) {
            self.0.borrow_mut().take();
        }
        Ok(())
    }
}
