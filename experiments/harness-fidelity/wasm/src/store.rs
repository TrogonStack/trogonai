//! A single text-only session owned by the guest. The host carries opaque bytes.

#[cfg(test)]
mod tests;
mod transcript;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use transcript::Accepted;
use trogonai_harness_acp::embedding::SessionRuntime;
use trogonai_harness_acp::wasm_sessions::{
    SessionEntry, StoreError, StoredSession, WasmSessionStore,
};
use trogonai_harness_agent::model_call_hook::AdoptedTranscripts;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_session::{DecodeLimits, DurableSessionState, decode_state, encode_state};
use trogonai_harness_types::{ContentHash, SessionId};

const LIMITS: DecodeLimits = DecodeLimits {
    max_history_turns: 100_000,
    max_value_bytes: 16 * 1024 * 1024,
};

#[derive(Clone, Default)]
pub struct Store {
    session: Rc<RefCell<Option<StoredSession>>>,
    journal: Arc<MemoryJournalStore>,
    accepted: Rc<Accepted>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    state: String,
    events: Vec<String>,
    transcript: Option<String>,
}

fn encode(state: &DurableSessionState) -> Result<(String, String), StoreError> {
    if state.image_attachments().next().is_some() || !state.component_images.is_empty() {
        return Err(StoreError::InvalidDurableState);
    }
    let mut encoded = String::new();
    let summary = encode_state(&mut encoded, state).map_err(|_| StoreError::InvalidDurableState)?;
    if summary.encoded_bytes > LIMITS.max_value_bytes
        || state.history.turns().len() > LIMITS.max_history_turns
    {
        return Err(StoreError::TooLarge);
    }
    Ok((encoded, summary.digest.to_string()))
}

fn journal_id(id: &SessionId) -> Result<JournalId, StoreError> {
    JournalId::new(id.as_str()).map_err(|_| StoreError::InvalidSessionId)
}

impl Store {
    pub async fn journal(&self, id: &SessionId) -> Result<Journal, StoreError> {
        Journal::open(self.journal.clone(), journal_id(id)?)
            .await
            .map_err(|_| StoreError::InvalidDurableState)
    }

    pub async fn bind<T: HttpTransport + Clone + 'static>(
        &self,
        runtime: &SessionRuntime<T>,
    ) -> Result<(), StoreError> {
        if self.load(runtime.id()).await?.is_none() {
            return Err(StoreError::InvalidSessionId);
        }
        runtime
            .restore_journal(self.journal.clone(), journal_id(runtime.id())?)
            .await
            .map_err(|_| StoreError::InvalidDurableState)
    }

    pub fn claims_used(&self) -> Option<u8> {
        let held = self.session.borrow();
        Some(held.as_ref()?.state.task_contract.current()?.claims_used())
    }

    pub async fn snapshot(&self) -> Result<Vec<u8>, StoreError> {
        let mut state = self
            .session
            .borrow()
            .as_ref()
            .ok_or(StoreError::Unavailable)?
            .state
            .clone();
        let load = self
            .journal
            .load(&journal_id(&state.id)?, LoadBounds::default())
            .await
            .map_err(|_| StoreError::Unavailable)?;
        // The bounded text trial retains the complete event stream.
        if load.snapshot.is_some()
            || usize::try_from(load.cursor.sequence.get()).ok() != Some(load.events.len())
        {
            return Err(StoreError::InvalidDurableState);
        }
        let events = load
            .events
            .into_iter()
            .map(|event| String::from_utf8(event).map_err(|_| StoreError::InvalidUtf8))
            .collect::<Result<_, _>>()?;
        let transcript = self.accepted.snapshot()?.map(|(record, content)| {
            state.adopted_transcript.record(record);
            content
        });
        let bytes = serde_json::to_vec(&Archive {
            state: encode(&state)?.0,
            events,
            transcript,
        })
        .map_err(|_| StoreError::Malformed)?;
        if bytes.len() > LIMITS.max_value_bytes {
            return Err(StoreError::TooLarge);
        }
        Ok(bytes)
    }

    pub async fn restore(id: &SessionId, bytes: &[u8]) -> Result<Self, StoreError> {
        if bytes.len() > LIMITS.max_value_bytes {
            return Err(StoreError::TooLarge);
        }
        let archive: Archive = serde_json::from_slice(bytes).map_err(|_| StoreError::Malformed)?;
        let state =
            decode_state(&archive.state, LIMITS).map_err(|_| StoreError::InvalidDurableState)?;
        if state.id != *id {
            return Err(StoreError::InvalidSessionId);
        }
        if state.image_attachments().next().is_some() {
            return Err(StoreError::InvalidDurableState);
        }
        let bounds = LoadBounds::default();
        if archive.events.len() > bounds.events()
            || archive.events.iter().map(String::len).sum::<usize>() > bounds.bytes()
        {
            return Err(StoreError::TooLarge);
        }
        let accepted = Accepted::restore(
            state.adopted_transcript.current(),
            archive.transcript.as_deref(),
        )?;
        let journal = Arc::new(MemoryJournalStore::default());
        let key = journal_id(id)?;
        let mut cursor = JournalCursor::INITIAL;
        for event in archive.events {
            cursor = journal
                .append(&key, cursor, event.as_bytes())
                .await
                .map_err(|_| StoreError::InvalidDurableState)?;
        }
        let revision = ContentHash::of(archive.state.as_bytes()).to_string();
        Ok(Self {
            session: Rc::new(RefCell::new(Some(StoredSession { state, revision }))),
            journal,
            accepted: Rc::new(accepted),
        })
    }
}

#[async_trait(?Send)]
impl WasmSessionStore for Store {
    fn adopted_transcripts(&self, id: &SessionId) -> Option<Rc<dyn AdoptedTranscripts>> {
        let held = self.session.borrow();
        let session = held.as_ref()?;
        (session.state.id == *id).then(|| self.accepted.clone() as Rc<dyn AdoptedTranscripts>)
    }

    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        Ok(self
            .session
            .borrow()
            .as_ref()
            .filter(|held| held.state.id == *id)
            .cloned())
    }

    async fn commit(
        &self,
        state: &DurableSessionState,
        expected: Option<&str>,
    ) -> Result<String, StoreError> {
        let mut held = self.session.borrow_mut();
        if held.as_ref().is_some_and(|held| held.state.id != state.id)
            || held.as_ref().map(|held| held.revision.as_str()) != expected
        {
            return Err(StoreError::RevisionConflict);
        }
        let (_, revision) = encode(state)?;
        *held = Some(StoredSession {
            state: state.clone(),
            revision: revision.clone(),
        });
        Ok(revision)
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        Ok(self
            .session
            .borrow()
            .iter()
            .map(|held| SessionEntry {
                id: held.state.id.clone(),
                updated_at: held.state.updated_at,
            })
            .collect())
    }

    async fn remove(&self, _id: &SessionId) -> Result<(), StoreError> {
        Err(StoreError::Unavailable)
    }
}
