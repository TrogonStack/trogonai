use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::lock::Mutex;
use trogonai_harness_acp::server::ServerHost;
use trogonai_harness_acp::wasm_sessions::{SessionEntry, StoreError, StoredSession, WasmSessionStore};
use trogonai_harness_host::private_state::{FileKind, Mode, PrivateStore};
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::durable_state::{DecodeLimits, DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_embed::{
    CompletedRawAdmission, CompletedRawWriterError, NativeEmbedSessionStore, NativeEmbedSessionStoreError,
    NativeEmbedStoredSession, NativeRawWriter,
};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_types::{ContentHash, ModelId, SessionId};

use crate::{CanonicalSessions, Error, QueueError, SessionReopenError, System};
use trogonai_harness_acp::wasm_sessions::VolatileStore;

pub(crate) async fn admit_intake(system: &System, id: &SessionId) -> Result<DurableSessionState, QueueError> {
    if !system.profile.canonical_sessions {
        return Err(QueueError::InvalidState);
    }
    let capabilities = system.profile.factory.open().map_err(|_| QueueError::Unavailable)?;
    let files = capabilities.platform.file_system();
    let workspace = files
        .canonicalize(&system.profile.workspace)
        .await
        .map_err(|_| QueueError::Unavailable)?;
    if !files
        .metadata(&workspace)
        .await
        .map_err(|_| QueueError::Unavailable)?
        .is_dir
    {
        return Err(QueueError::BindingMismatch);
    }
    let admitted = system
        .profile
        .factory
        .canonical_sessions()
        .map_err(|_| QueueError::Unavailable)?
        .ok_or(QueueError::Unavailable)?;
    let stat = admitted.directory.stat().await.map_err(|_| QueueError::Unavailable)?;
    if !stat.is_private_dir() || stat.owner.is_none() {
        return Err(QueueError::Unavailable);
    }
    let root = SessionsRoot::over(
        PrivateStore::new(admitted.directory),
        admitted.display_root,
        OpenMode::ReadOnly,
    );
    let durable_workspace = workspace
        .to_str()
        .and_then(WorkspaceRoot::new)
        .ok_or(QueueError::BindingMismatch)?;
    let clock = capabilities.platform.clock_source();
    let store = CanonicalStore {
        native: NativeEmbedSessionStore::new(
            SessionStore::new(
                root,
                durable_workspace,
                Arc::new(AdmittedSettings(DurableSessionPreferences::new(system.model.clone()))),
            ),
            clock.clone(),
            capabilities.timer,
            trogonai_harness_host::CancelToken::new(),
            Arc::new(trogonai_harness_host::trace::Tracer::new(clock)),
        ),
        initial: Rc::new(RefCell::new(None)),
        owner: Rc::new(Mutex::new(CanonicalOwner::default())),
    };
    let loaded = store
        .load(id)
        .await
        .map_err(|error| match error {
            StoreError::Unavailable => QueueError::Unavailable,
            _ => QueueError::InvalidState,
        })?
        .ok_or(QueueError::InvalidState)?;
    if loaded.state.workspace_root.as_path() != workspace.as_path() || loaded.state.preferences.model != system.model {
        return Err(QueueError::BindingMismatch);
    }
    if loaded.state.preferences != DurableSessionPreferences::new(system.model.clone())
        || loaded.state.recovery_checkpoint.is_some()
    {
        return Err(QueueError::InvalidState);
    }
    Ok(loaded.state)
}

#[derive(Clone)]
pub(crate) enum SelectedStore {
    Volatile(VolatileStore),
    Canonical(CanonicalStore),
}

#[derive(Clone)]
pub(crate) struct CanonicalStore {
    native: NativeEmbedSessionStore,
    initial: Rc<RefCell<Option<StoredSession>>>,
    owner: Rc<Mutex<CanonicalOwner>>,
}

#[derive(Default)]
struct CanonicalOwner {
    writer: Option<NativeRawWriter>,
    stopped: bool,
}

impl CanonicalOwner {
    async fn load_record(&self, id: &SessionId) -> Result<StoredSession, StoreError> {
        let writer = self.writer.as_ref().ok_or(StoreError::Unavailable)?;
        decode_record(id, writer.load().await.map_err(native_error)?)
    }

    async fn confirm_active(&mut self) -> Result<(), StoreError> {
        if self.stopped {
            return Err(StoreError::Unavailable);
        }
        self.stopped = true;
        self.writer
            .as_mut()
            .ok_or(StoreError::Unavailable)?
            .confirm_active()
            .await
            .map_err(native_error)?;
        self.stopped = false;
        Ok(())
    }
}

impl SelectedStore {
    pub(crate) async fn retained_baseline(&self) -> Result<StoredSession, StoreError> {
        let Self::Canonical(store) = self else {
            return Err(StoreError::InvalidDurableState);
        };
        let expected = store.initial.borrow().clone().ok_or(StoreError::Unavailable)?;
        let mut owner = store.owner.lock().await;
        owner.confirm_active().await?;
        owner.stopped = true;
        let actual = owner.load_record(&expected.state.id).await?;
        if actual != expected {
            return Err(StoreError::RevisionConflict);
        }
        owner.stopped = false;
        Ok(actual)
    }

    pub(crate) async fn canonical(
        admitted: CanonicalSessions,
        workspace: &Path,
        model: &ModelId,
        host: &ServerHost,
    ) -> Result<Self, Error> {
        let stat = admitted
            .directory
            .stat()
            .await
            .map_err(|_| SessionReopenError::Unavailable)?;
        if stat.kind != FileKind::Directory || stat.owner.is_none() {
            return Err(SessionReopenError::Unavailable.into());
        }
        if stat.mode != Mode::PRIVATE_DIR {
            admitted
                .directory
                .set_permissions(Mode::PRIVATE_DIR)
                .await
                .map_err(|_| SessionReopenError::Unavailable)?;
        }
        let confirmed = admitted
            .directory
            .stat()
            .await
            .map_err(|_| SessionReopenError::Unavailable)?;
        if !confirmed.is_private_dir() || confirmed.owner != stat.owner {
            return Err(SessionReopenError::Unavailable.into());
        }
        let root = SessionsRoot::over(
            PrivateStore::new(admitted.directory),
            admitted.display_root,
            OpenMode::Writable,
        );
        let workspace = WorkspaceRoot::new(&workspace.to_string_lossy())
            .ok_or(Error::InvalidInput("workspace must be absolute"))?;
        let store = SessionStore::new(
            root,
            workspace,
            Arc::new(AdmittedSettings(DurableSessionPreferences::new(model.clone()))),
        );
        Ok(Self::Canonical(CanonicalStore {
            native: NativeEmbedSessionStore::new(
                store,
                host.clock.clone(),
                host.timer.clone(),
                host.cancel.clone(),
                host.tracer.clone(),
            ),
            initial: Rc::new(RefCell::new(None)),
            owner: Rc::new(Mutex::new(CanonicalOwner::default())),
        }))
    }

    pub(crate) async fn admit_reopen(
        &self,
        id: &SessionId,
        workspace: &Path,
        model: &ModelId,
    ) -> Result<(), SessionReopenError> {
        let Self::Canonical(store) = self else {
            return Err(SessionReopenError::Unavailable);
        };
        let loaded = store
            .load(id)
            .await
            .map_err(|error| match error {
                StoreError::Unavailable => SessionReopenError::Unavailable,
                _ => SessionReopenError::InvalidState,
            })?
            .ok_or(SessionReopenError::NotFound)?;
        if loaded.state.id != *id || loaded.state.recovery_checkpoint.is_some() {
            return Err(SessionReopenError::InvalidState);
        }
        if loaded.state.workspace_root.as_path() != workspace {
            return Err(SessionReopenError::WorkspaceMismatch);
        }
        if loaded.state.preferences != DurableSessionPreferences::new(model.clone()) {
            return Err(SessionReopenError::InvalidState);
        }
        store.retain(loaded).await.map_err(|error| match error {
            StoreError::Unavailable => SessionReopenError::Unavailable,
            _ => SessionReopenError::InvalidState,
        })
    }

    pub(crate) async fn confirm_active(&self) -> Result<(), StoreError> {
        match self {
            Self::Volatile(_) => Ok(()),
            Self::Canonical(store) => store.owner.lock().await.confirm_active().await,
        }
    }
}

#[derive(Debug)]
struct AdmittedSettings(DurableSessionPreferences);

#[async_trait]
impl MigrationSettings for AdmittedSettings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        self.0.clone()
    }
}

fn native_error(error: NativeEmbedSessionStoreError) -> StoreError {
    match error {
        NativeEmbedSessionStoreError::Unavailable => StoreError::Unavailable,
        NativeEmbedSessionStoreError::TooLarge => StoreError::TooLarge,
        NativeEmbedSessionStoreError::RevisionConflict => StoreError::RevisionConflict,
        NativeEmbedSessionStoreError::InvalidSessionId => StoreError::InvalidSessionId,
        NativeEmbedSessionStoreError::Malformed | NativeEmbedSessionStoreError::MigrationRequired => {
            StoreError::InvalidDurableState
        }
    }
}

fn decode_record(id: &SessionId, loaded: NativeEmbedStoredSession) -> Result<StoredSession, StoreError> {
    if loaded.value.len() > MAX_SESSION_BYTES {
        return Err(StoreError::TooLarge);
    }
    let encoded = std::str::from_utf8(&loaded.value).map_err(|_| StoreError::InvalidUtf8)?;
    let state = decode_state(
        encoded,
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .map_err(|_| StoreError::InvalidDurableState)?;
    if state.id != *id {
        return Err(StoreError::InvalidSessionId);
    }
    Ok(StoredSession {
        state,
        revision: loaded.revision.to_string(),
    })
}

impl CanonicalStore {
    async fn retain(&self, admitted: StoredSession) -> Result<(), StoreError> {
        let expected = ContentHash::parse(&admitted.revision).ok_or(StoreError::InvalidRevision)?;
        let mut owner = self.owner.lock().await;
        if owner.stopped || owner.writer.is_some() {
            return Err(StoreError::Unavailable);
        }
        owner.stopped = true;
        owner.writer = Some(
            self.native
                .open_completed_raw_writer(
                    &admitted.state.id,
                    &expected,
                    &CompletedRawAdmission::new(
                        admitted.state.workspace_root.clone(),
                        admitted.state.preferences.clone(),
                    ),
                )
                .await
                .map_err(|error| match error {
                    CompletedRawWriterError::Store(error) => native_error(error),
                    CompletedRawWriterError::Refused(_) => StoreError::InvalidDurableState,
                })?,
        );
        let retained = owner.load_record(&admitted.state.id).await?;
        if retained != admitted {
            return Err(StoreError::RevisionConflict);
        }
        *self.initial.borrow_mut() = Some(retained);
        owner.stopped = false;
        Ok(())
    }

    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        let mut owner = self.owner.lock().await;
        if owner.stopped {
            return Err(StoreError::Unavailable);
        }
        if owner.writer.is_some() {
            owner.confirm_active().await?;
            if let Some(loaded) = self.initial.borrow_mut().take() {
                return if loaded.state.id == *id {
                    Ok(Some(loaded))
                } else {
                    Err(StoreError::InvalidSessionId)
                };
            }
            owner.stopped = true;
            let loaded = owner.load_record(id).await?;
            owner.stopped = false;
            return Ok(Some(loaded));
        }
        drop(owner);
        self.native
            .load_encoded(id)
            .await
            .map_err(native_error)?
            .map(|loaded| decode_record(id, loaded))
            .transpose()
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        let expected = match expected {
            None => None,
            Some(value) => Some(ContentHash::parse(value).ok_or(StoreError::InvalidRevision)?),
        };
        let mut encoded = String::new();
        encode_state(&mut encoded, state).map_err(|_| StoreError::InvalidDurableState)?;
        if encoded.len() > MAX_SESSION_BYTES {
            return Err(StoreError::TooLarge);
        }
        let decoded = decode_state(
            &encoded,
            DecodeLimits {
                max_history_turns: MAX_SESSION_BYTES,
                max_value_bytes: MAX_SESSION_BYTES,
            },
        )
        .map_err(|_| StoreError::InvalidDurableState)?;
        if decoded != *state {
            return Err(StoreError::InvalidDurableState);
        }
        let mut owner = self.owner.lock().await;
        if owner.stopped {
            return Err(StoreError::Unavailable);
        }
        owner.stopped = true;
        let revision = if let Some(writer) = owner.writer.as_mut() {
            let expected = expected.as_ref().ok_or(StoreError::RevisionConflict)?;
            writer
                .commit(encoded.as_bytes(), expected)
                .await
                .map_err(native_error)?
                .to_string()
        } else {
            if expected.is_some() {
                return Err(StoreError::Unavailable);
            }
            owner.writer = Some(
                self.native
                    .create_raw_writer(encoded.as_bytes())
                    .await
                    .map_err(native_error)?,
            );
            let loaded = owner.load_record(&state.id).await?;
            if loaded.state != *state {
                return Err(StoreError::InvalidDurableState);
            }
            loaded.revision
        };
        owner.stopped = false;
        Ok(revision)
    }
}

#[async_trait(?Send)]
impl WasmSessionStore for SelectedStore {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        match self {
            Self::Volatile(store) => store.load(id).await,
            Self::Canonical(store) => store.load(id).await,
        }
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        match self {
            Self::Volatile(store) => store.commit(state, expected).await,
            Self::Canonical(store) => store.commit(state, expected).await,
        }
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        match self {
            Self::Volatile(store) => store.list().await,
            Self::Canonical(store) => store
                .native
                .list()
                .await
                .map(|entries| {
                    entries
                        .into_iter()
                        .map(|entry| SessionEntry {
                            id: entry.id,
                            updated_at: entry.updated_at,
                        })
                        .collect()
                })
                .map_err(native_error),
        }
    }

    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        match self {
            Self::Volatile(store) => store.remove(id).await,
            Self::Canonical(store) => {
                let owner = store.owner.lock().await;
                if owner.stopped || owner.writer.is_some() {
                    return Err(StoreError::Unavailable);
                }
                store.native.remove(id).await.map_err(native_error)
            }
        }
    }
}

#[cfg(test)]
#[path = "canonical_representability_tests.rs"]
mod representability_tests;
