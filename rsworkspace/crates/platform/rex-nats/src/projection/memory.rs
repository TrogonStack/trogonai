//! In-memory projection of one Rex host.
//!
//! The state and the host revision are changed under one write lock, and a
//! snapshot is serialized under one read lock. A snapshot therefore always
//! describes exactly the stream position it reports.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use buffa::Message;
use buffa::MessageField;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use trogon_identity_types::SubjectPrincipal;
use trogonai_proto::rex::v1::{
    BlockState, BlockSummary, ChildExit, HostSnapshot, ProcessIdentity, ProgramStatusKey, ProgramStatusRecord,
    SessionSnapshot, SessionView, event_envelope,
};

use super::{
    HostRevision, Projection, ProjectionError, ProjectionIdentity, ProjectionState, ProjectionStatus, SnapshotId,
    SnapshotPage, SnapshotRequest, StateEpoch,
};
use crate::constants::{DEFAULT_SNAPSHOT_PAGE_BYTES, SNAPSHOT_CACHE_CAPACITY};
use crate::event_sink::NormalizedEvent;
use crate::events::{HeldState, key_part, minimal_block};
use crate::rex_client::RexClient;
use crate::subjects::SessionKey;

#[derive(Clone, Debug)]
pub struct ProjectionConfig {
    pub snapshot_page_bytes: usize,
    pub snapshot_ttl: Duration,
}

impl Default for ProjectionConfig {
    fn default() -> Self {
        Self {
            snapshot_page_bytes: DEFAULT_SNAPSHOT_PAGE_BYTES,
            snapshot_ttl: Duration::from_secs(crate::constants::SNAPSHOT_TTL_SECS),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ProgramStatusId {
    record_id: String,
    root: bool,
}

impl From<&ProgramStatusKey> for ProgramStatusId {
    fn from(key: &ProgramStatusKey) -> Self {
        Self {
            record_id: key.record_id.clone().unwrap_or_default(),
            root: key.root.unwrap_or(false),
        }
    }
}

#[derive(Clone, Debug)]
struct BlockStateEntry {
    block: BlockSummary,
    cwd: Option<String>,
    cwd_reporter: Option<ProcessIdentity>,
    last_exit: Option<ChildExit>,
    program_status: BTreeMap<ProgramStatusId, ProgramStatusRecord>,
}

impl BlockStateEntry {
    fn new(block: BlockSummary) -> Self {
        Self {
            block,
            cwd: None,
            cwd_reporter: None,
            last_exit: None,
            program_status: BTreeMap::new(),
        }
    }

    fn to_public(&self) -> BlockState {
        BlockState {
            block: MessageField::some(self.block.clone()),
            cwd: self.cwd.clone(),
            last_exit: self.last_exit.clone().map(MessageField::some).unwrap_or_default(),
            program_status: self.program_status.values().cloned().collect(),
        }
    }
}

#[derive(Clone, Debug)]
struct SessionState {
    session_id: String,
    display_name: String,
    revision: u64,
    view: Option<SessionView>,
    blocks: BTreeMap<String, BlockStateEntry>,
    required_view_revision: Option<u64>,
}

impl SessionState {
    fn new(session_id: String, display_name: String) -> Self {
        Self {
            session_id,
            display_name,
            revision: 0,
            view: None,
            blocks: BTreeMap::new(),
            required_view_revision: None,
        }
    }

    fn to_public(&self) -> Result<SessionSnapshot, ProjectionError> {
        if self.required_view_revision.is_some() {
            return Err(ProjectionError::Unavailable);
        }
        Ok(SessionSnapshot {
            session_id: Some(self.session_id.clone()),
            display_name: Some(self.display_name.clone()),
            session_revision: Some(self.revision),
            view: self.view.clone().map(MessageField::some).unwrap_or_default(),
            blocks: self.blocks.values().map(BlockStateEntry::to_public).collect(),
        })
    }
}

#[derive(Clone, Debug)]
struct ConnectionBinding {
    client: Weak<dyn RexClient>,
    generation: u64,
}

impl ConnectionBinding {
    fn is_current(&self) -> bool {
        self.client.upgrade().and_then(|client| client.connection_generation()) == Some(self.generation)
    }
}

#[derive(Clone, Debug)]
struct ProjectionData {
    connection: Option<ConnectionBinding>,
    state: ProjectionState,
    state_epoch: StateEpoch,
    host_revision: HostRevision,
    rex_host_id: Option<String>,
    rex_instance_id: String,
    rex_version: String,
    api_revision: u32,
    api_server_revision: Option<u32>,
    adapter_instance: String,
    sessions: BTreeMap<String, SessionState>,
}

impl ProjectionData {
    fn new(state_epoch: StateEpoch, rex_instance_id: String) -> Self {
        Self {
            connection: None,
            state: ProjectionState::Rebuilding,
            state_epoch,
            host_revision: HostRevision::ZERO,
            rex_host_id: None,
            rex_instance_id,
            rex_version: String::new(),
            api_revision: 0,
            api_server_revision: None,
            adapter_instance: String::new(),
            sessions: BTreeMap::new(),
        }
    }

    // A disconnect may precede the driver's notification. Consult Rex under
    // the projection read lock so the epoch and generation cannot drift apart.
    fn readiness(&self) -> ProjectionState {
        if self
            .connection
            .as_ref()
            .is_some_and(|connection| !connection.is_current())
        {
            ProjectionState::Resyncing
        } else {
            self.state
        }
    }

    fn identity(&self) -> Option<ProjectionIdentity> {
        self.rex_host_id.as_ref().map(|host_id| ProjectionIdentity {
            host_id: host_id.clone(),
            rex_instance_id: self.rex_instance_id.clone(),
            rex_version: self.rex_version.clone(),
            api_revision: self.api_revision,
            api_server_revision: self.api_server_revision.unwrap_or(self.api_revision),
        })
    }
}

#[derive(Clone, Debug)]
struct SnapshotCacheEntry {
    principal: SubjectPrincipal,
    session: Option<SessionKey>,
    created_at: Instant,
    state_epoch: StateEpoch,
    host_revision: HostRevision,
    rex_instance_id: String,
    sha256: String,
    pages: Vec<Bytes>,
}

/// The projection and its snapshot cache.
#[derive(Clone)]
pub struct InMemoryProjection {
    data: Arc<RwLock<ProjectionData>>,
    snapshots: Arc<Mutex<BTreeMap<String, SnapshotCacheEntry>>>,
    identity: watch::Sender<Option<ProjectionIdentity>>,
    config: ProjectionConfig,
}

impl InMemoryProjection {
    pub fn new(state_epoch: StateEpoch, rex_instance_id: impl Into<String>) -> Self {
        Self::with_config(state_epoch, rex_instance_id, ProjectionConfig::default())
    }

    pub fn with_config(state_epoch: StateEpoch, rex_instance_id: impl Into<String>, config: ProjectionConfig) -> Self {
        let config = ProjectionConfig {
            snapshot_page_bytes: config.snapshot_page_bytes.max(1),
            ..config
        };
        Self {
            data: Arc::new(RwLock::new(ProjectionData::new(state_epoch, rex_instance_id.into()))),
            snapshots: Arc::new(Mutex::new(BTreeMap::new())),
            identity: watch::Sender::new(None),
            config,
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, ProjectionData> {
        self.data.read().unwrap_or_else(|error| error.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, ProjectionData> {
        self.data.write().unwrap_or_else(|error| error.into_inner())
    }

    fn snapshot_cache(&self) -> MutexGuard<'_, BTreeMap<String, SnapshotCacheEntry>> {
        self.snapshots.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn config(&self) -> &ProjectionConfig {
        &self.config
    }

    /// Starts a new state lineage and drops every session and snapshot.
    pub fn begin_epoch(&self) -> StateEpoch {
        let state_epoch = StateEpoch::fresh();
        let mut data = self.write();
        data.state_epoch = state_epoch.clone();
        data.state = ProjectionState::Rebuilding;
        data.host_revision = HostRevision::ZERO;
        data.sessions.clear();
        self.snapshot_cache().clear();
        state_epoch
    }

    pub fn set_adapter_identity(
        &self,
        adapter_instance: impl Into<String>,
        rex_host_id: impl Into<String>,
        rex_instance_id: impl Into<String>,
        rex_version: impl Into<String>,
        api_revision: u32,
    ) {
        self.set_adapter_identity_with_server_revision(
            adapter_instance,
            rex_host_id,
            rex_instance_id,
            rex_version,
            api_revision,
            api_revision,
        );
    }

    pub(crate) fn set_adapter_identity_with_server_revision(
        &self,
        adapter_instance: impl Into<String>,
        rex_host_id: impl Into<String>,
        rex_instance_id: impl Into<String>,
        rex_version: impl Into<String>,
        api_revision: u32,
        api_server_revision: u32,
    ) {
        let mut data = self.write();
        data.adapter_instance = adapter_instance.into();
        data.rex_host_id = Some(rex_host_id.into());
        data.rex_instance_id = rex_instance_id.into();
        data.rex_version = rex_version.into();
        data.api_revision = api_revision;
        data.api_server_revision = Some(api_server_revision);
    }

    pub(crate) fn bind_connection(&self, client: Arc<dyn RexClient>, generation: u64) {
        let mut data = self.write();
        data.state = ProjectionState::Resyncing;
        data.connection = Some(ConnectionBinding {
            client: Arc::downgrade(&client),
            generation,
        });
    }

    pub(crate) fn complete_catch_up(&self, epoch: &StateEpoch) -> Result<(), ProjectionError> {
        let mut data = self.write();
        if &data.state_epoch != epoch || data.readiness() != ProjectionState::Rebuilding {
            return Err(ProjectionError::StateEpochMismatch);
        }
        data.state = ProjectionState::Live;
        let identity = data.identity();
        drop(data);
        self.notify_identity(identity);
        Ok(())
    }

    fn notify_identity(&self, identity: Option<ProjectionIdentity>) {
        self.identity.send_if_modified(|current| {
            if *current == identity {
                return false;
            }
            *current = identity;
            true
        });
    }

    pub fn mark_resyncing(&self) {
        self.write().state = ProjectionState::Resyncing;
    }

    pub fn set_live(&self) {
        self.write().state = ProjectionState::Live;
    }

    pub fn adapter_instance(&self) -> String {
        self.read().adapter_instance.clone()
    }

    pub(crate) fn subscribe_identity(&self) -> watch::Receiver<Option<ProjectionIdentity>> {
        self.identity.subscribe()
    }

    pub(super) fn pending_views(&self) -> Vec<(String, u64)> {
        self.read()
            .sessions
            .values()
            .filter_map(|session| {
                session
                    .required_view_revision
                    .map(|revision| (session.session_id.clone(), revision))
            })
            .collect()
    }

    pub(super) fn required_view_revision(&self, session_id: &str) -> Option<u64> {
        self.read().sessions.get(session_id)?.required_view_revision
    }

    pub fn held_state(&self, session_id: &str, block_id: Option<&str>) -> HeldState {
        let data = self.read();
        let Some(session) = data.sessions.get(session_id) else {
            return HeldState::default();
        };
        HeldState {
            session_revision: Some(session.revision),
            session_view: session.view.clone(),
            block: block_id.and_then(|block_id| session.blocks.get(block_id).map(|block| block.block.clone())),
        }
    }

    /// Applies an acknowledged event at its JetStream stream sequence.
    ///
    /// Replays at or below the current revision are ignored, so an at-least-
    /// once publish cannot apply an effect twice.
    pub fn apply(&self, event: &NormalizedEvent, stream_sequence: u64) -> Result<(), ProjectionError> {
        let mut data = self.write();
        if stream_sequence <= data.host_revision.get() {
            return Ok(());
        }
        let envelope = &event.envelope;
        match &envelope.data {
            Some(event_envelope::Data::AdapterStateReset(reset)) => {
                if let Some(epoch) = &reset.state_epoch
                    && epoch != data.state_epoch.as_str()
                {
                    data.state_epoch = StateEpoch::new(epoch.clone())?;
                    data.sessions.clear();
                    self.snapshot_cache().clear();
                }
                data.state = ProjectionState::Rebuilding;
            }
            Some(event_envelope::Data::AdapterStarted(started)) => {
                if let Some(instance) = &started.adapter_instance {
                    data.adapter_instance = instance.clone();
                }
                if let Some(host_id) = &started.host_id {
                    data.rex_host_id = Some(host_id.clone());
                }
                if let Some(instance) = &started.rex_instance_id {
                    data.rex_instance_id = instance.clone();
                }
                if let Some(version) = &started.rex_version {
                    data.rex_version = version.clone();
                }
                if let Some(revision) = started.api_revision {
                    data.api_revision = revision;
                }
                // The wired driver still needs to drain events received while
                // the started acknowledgement was pending.
                if data.connection.is_none() {
                    data.state = ProjectionState::Live;
                }
            }
            Some(event_envelope::Data::AdapterStopping(_)) => {
                data.state = ProjectionState::Resyncing;
            }
            Some(event_envelope::Data::SessionCreated(created)) => {
                let session_id = created.session_id.clone().unwrap_or_default();
                if !session_id.is_empty() {
                    let display_name = created.display_name.clone().unwrap_or_default();
                    data.sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionState::new(session_id, display_name));
                }
            }
            Some(event_envelope::Data::SessionDestroyed(destroyed)) => {
                if let Some(session_id) = &destroyed.session_id {
                    data.sessions.remove(session_id);
                }
            }
            Some(event_envelope::Data::SessionRenamed(renamed)) => {
                if let (Some(session_id), Some(display_name)) = (&renamed.session_id, &renamed.display_name)
                    && let Some(session) = data.sessions.get_mut(session_id)
                {
                    session.display_name = display_name.clone();
                    if let Some(view) = &mut session.view {
                        view.display_name = Some(display_name.clone());
                    }
                }
            }
            Some(event_envelope::Data::SessionViewChanged(changed)) => {
                if let Some(view) = Option::<SessionView>::from(changed.view.clone()) {
                    apply_view(&mut data, view);
                }
            }
            Some(event_envelope::Data::SessionResyncRequired(required)) => {
                if let Some(session_id) = &required.session_id {
                    let session = data
                        .sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                    let revision = required
                        .session_revision
                        .unwrap_or_else(|| session.revision.saturating_add(1));
                    if session
                        .view
                        .as_ref()
                        .and_then(|view| view.revision)
                        .is_none_or(|held| held < revision)
                    {
                        session.required_view_revision = session.required_view_revision.max(Some(revision));
                    }
                }
            }
            Some(event_envelope::Data::WindowCreated(created)) => {
                let Some(session_id) = &created.session_id else {
                    data.host_revision = HostRevision::new(stream_sequence);
                    return Ok(());
                };
                let session = data
                    .sessions
                    .entry(session_id.clone())
                    .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                let view = session.view.get_or_insert_with(SessionView::default);
                let window_id = created.window_id.clone().unwrap_or_default();
                if let Some(window) = view
                    .windows
                    .iter_mut()
                    .find(|window| window.window_id.as_deref() == Some(window_id.as_str()))
                {
                    window.display_name = created.display_name.clone();
                } else {
                    view.windows.push(trogonai_proto::rex::v1::WindowView {
                        window_id: Some(window_id),
                        display_name: created.display_name.clone(),
                        ..trogonai_proto::rex::v1::WindowView::default()
                    });
                }
                if let Some(revision) = created.session_revision {
                    session.revision = session.revision.max(revision);
                }
            }
            Some(event_envelope::Data::WindowClosed(closed)) => {
                if let (Some(session_id), Some(window_id)) = (&closed.session_id, &closed.window_id)
                    && let Some(session) = data.sessions.get_mut(session_id)
                {
                    if let Some(view) = &mut session.view {
                        view.windows
                            .retain(|window| window.window_id.as_deref() != Some(window_id.as_str()));
                        if view.active_window_id.as_deref() == Some(window_id.as_str()) {
                            view.active_window_id = None;
                        }
                    }
                    session
                        .blocks
                        .retain(|_, block| block.block.window_id.as_deref() != Some(window_id.as_str()));
                }
            }
            Some(event_envelope::Data::WindowRenamed(renamed)) => {
                if let (Some(session_id), Some(window_id)) = (&renamed.session_id, &renamed.window_id)
                    && let Some(session) = data.sessions.get_mut(session_id)
                    && let Some(view) = &mut session.view
                    && let Some(window) = view
                        .windows
                        .iter_mut()
                        .find(|window| window.window_id.as_deref() == Some(window_id.as_str()))
                {
                    window.display_name = renamed.display_name.clone();
                }
            }
            Some(event_envelope::Data::WindowActiveChanged(changed)) => {
                if let Some(session_id) = &changed.session_id
                    && let Some(session) = data.sessions.get_mut(session_id)
                    && let Some(view) = &mut session.view
                {
                    view.active_window_id = changed.active_window_id.clone();
                }
            }
            Some(event_envelope::Data::BlockCreated(created)) => {
                if let Some(block) = Option::<BlockSummary>::from(created.block.clone()) {
                    let session_id = block.session_id.clone().unwrap_or_default();
                    if !session_id.is_empty() {
                        let session = data
                            .sessions
                            .entry(session_id.clone())
                            .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                        upsert_block(session, block);
                        if let Some(revision) = created.session_revision {
                            session.revision = session.revision.max(revision);
                        }
                    }
                }
            }
            Some(event_envelope::Data::BlockClosed(closed)) => {
                if let Some(session_id) = &closed.session_id
                    && let Some(session) = data.sessions.get_mut(session_id)
                    && let Some(block_id) = &closed.block_id
                {
                    session.blocks.remove(block_id);
                    if let Some(view) = &mut session.view {
                        for window in &mut view.windows {
                            for layer in &mut window.layers {
                                layer
                                    .blocks
                                    .retain(|block| block.block_id.as_deref() != Some(block_id.as_str()));
                            }
                        }
                    }
                }
            }
            Some(event_envelope::Data::BlockRenamed(renamed)) => {
                if let (Some(session_id), Some(block_id)) = (&renamed.session_id, &renamed.block_id) {
                    let session = data
                        .sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                    let entry = session
                        .blocks
                        .entry(block_id.clone())
                        .or_insert_with(|| BlockStateEntry::new(minimal_block(session_id, block_id)));
                    entry.block.display_name = renamed.display_name.clone();
                    if let Some(view) = &mut session.view {
                        for window in &mut view.windows {
                            for layer in &mut window.layers {
                                for block in &mut layer.blocks {
                                    if block.block_id.as_deref() == Some(block_id.as_str()) {
                                        block.display_name = renamed.display_name.clone();
                                    }
                                }
                            }
                        }
                    }
                    if let Some(revision) = renamed.session_revision {
                        session.revision = session.revision.max(revision);
                    }
                }
            }
            Some(event_envelope::Data::BlockCwdChanged(changed)) => {
                if let (Some(session_id), Some(block_id)) = (&changed.session_id, &changed.block_id) {
                    let session = data
                        .sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                    let entry = session
                        .blocks
                        .entry(block_id.clone())
                        .or_insert_with(|| BlockStateEntry::new(minimal_block(session_id, block_id)));
                    entry.cwd = changed.pwd.clone();
                    entry.cwd_reporter = Option::<ProcessIdentity>::from(changed.reporter.clone());
                }
            }
            Some(event_envelope::Data::ChildExited(exited)) => {
                if let (Some(session_id), Some(block_id)) = (&exited.session_id, &exited.block_id) {
                    let session = data
                        .sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                    let entry = session
                        .blocks
                        .entry(block_id.clone())
                        .or_insert_with(|| BlockStateEntry::new(minimal_block(session_id, block_id)));
                    entry.last_exit = Some(ChildExit {
                        exit_code: exited.exit_code,
                        error: exited.error.clone(),
                    });
                }
            }
            Some(event_envelope::Data::ProgramStatusChanged(changed)) => {
                if let (Some(session_id), Some(block_id)) = (&changed.session_id, &changed.block_id) {
                    let session = data
                        .sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
                    let entry = session
                        .blocks
                        .entry(block_id.clone())
                        .or_insert_with(|| BlockStateEntry::new(minimal_block(session_id, block_id)));
                    if let Some(record) = Option::<ProgramStatusRecord>::from(changed.record.clone()) {
                        let id = ProgramStatusId {
                            record_id: record.record_id.clone().unwrap_or_default(),
                            root: record.root.unwrap_or(false),
                        };
                        entry.program_status.insert(id, record);
                    }
                }
            }
            Some(event_envelope::Data::ProgramStatusRemoved(removed)) => {
                if let (Some(session_id), Some(block_id)) = (&removed.session_id, &removed.block_id)
                    && let Some(session) = data.sessions.get_mut(session_id)
                    && let Some(entry) = session.blocks.get_mut(block_id)
                {
                    for key in &removed.record_keys {
                        entry.program_status.remove(&ProgramStatusId::from(key));
                    }
                }
            }
            None => {}
        }
        data.host_revision = HostRevision::new(stream_sequence);
        if data.connection.is_none() && matches!(envelope.data, Some(event_envelope::Data::AdapterStarted(_))) {
            let identity = data.identity();
            drop(data);
            self.notify_identity(identity);
        }
        Ok(())
    }

    fn make_snapshot(
        &self,
        principal: SubjectPrincipal,
        session: Option<SessionKey>,
    ) -> Result<SnapshotCacheEntry, ProjectionError> {
        let data = self.read();
        if data.readiness() != ProjectionState::Live {
            return Err(ProjectionError::Unavailable);
        }
        let payload = match &session {
            Some(key) => {
                let session_id = key.as_str();
                let session = data.sessions.get(session_id).or_else(|| {
                    data.sessions
                        .values()
                        .find(|session| key_part(&session.session_id) == session_id)
                });
                let Some(session) = session else {
                    return Err(ProjectionError::SessionNotFound(session_id.to_owned()));
                };
                session.to_public()?.encode_to_vec()
            }
            None => {
                let snapshot = HostSnapshot {
                    host_id: data.rex_host_id.clone(),
                    rex_instance_id: Some(data.rex_instance_id.clone()),
                    rex_version: Some(data.rex_version.clone()),
                    api_revision: Some(data.api_revision),
                    sessions: data
                        .sessions
                        .values()
                        .map(SessionState::to_public)
                        .collect::<Result<_, _>>()?,
                };
                snapshot.encode_to_vec()
            }
        };
        let sha256 = hex::encode(Sha256::digest(&payload));
        let pages = if payload.is_empty() {
            vec![Bytes::new()]
        } else {
            payload
                .chunks(self.config.snapshot_page_bytes)
                .map(Bytes::copy_from_slice)
                .collect()
        };
        Ok(SnapshotCacheEntry {
            principal,
            session,
            created_at: Instant::now(),
            state_epoch: data.state_epoch.clone(),
            host_revision: data.host_revision,
            rex_instance_id: data.rex_instance_id.clone(),
            sha256,
            pages,
        })
    }

    fn page(
        &self,
        snapshot_id: &SnapshotId,
        entry: &SnapshotCacheEntry,
        part: u32,
    ) -> Result<SnapshotPage, ProjectionError> {
        let parts = u32::try_from(entry.pages.len()).unwrap_or(u32::MAX);
        if part >= parts {
            return Err(ProjectionError::InvalidPart { part, parts });
        }
        Ok(SnapshotPage {
            snapshot_id: snapshot_id.clone(),
            state_epoch: entry.state_epoch.clone(),
            host_revision: entry.host_revision,
            rex_instance_id: entry.rex_instance_id.clone(),
            part,
            parts,
            sha256: entry.sha256.clone(),
            payload: entry.pages[part as usize].clone(),
        })
    }

    /// Makes room for one more snapshot: drops expired entries, then the
    /// oldest ones until the cache is below [`SNAPSHOT_CACHE_CAPACITY`].
    /// Snapshot ids are UUIDv7, so key order is creation order.
    fn evict(&self, cache: &mut BTreeMap<String, SnapshotCacheEntry>) {
        let ttl = self.config.snapshot_ttl;
        cache.retain(|_, entry| entry.created_at.elapsed() <= ttl);
        while cache.len() >= SNAPSHOT_CACHE_CAPACITY {
            cache.pop_first();
        }
    }

    fn cached_page(
        &self,
        snapshot_id: &SnapshotId,
        request: &SnapshotRequest,
    ) -> Result<SnapshotPage, ProjectionError> {
        let cache = self.snapshot_cache();
        let Some(entry) = cache.get(snapshot_id.as_str()) else {
            return Err(ProjectionError::SnapshotExpired);
        };
        if entry.session != request.session
            || entry.principal != request.principal
            || entry.created_at.elapsed() > self.config.snapshot_ttl
        {
            return Err(ProjectionError::SnapshotExpired);
        }
        self.page(snapshot_id, entry, request.part)
    }
}

impl InMemoryProjection {
    pub fn session_ids(&self) -> Vec<String> {
        self.read().sessions.keys().cloned().collect()
    }

    pub fn session_revision(&self, session_id: &str) -> Option<u64> {
        self.read().sessions.get(session_id).map(|session| session.revision)
    }
}

#[async_trait]
impl Projection for InMemoryProjection {
    fn status(&self) -> ProjectionStatus {
        let data = self.read();
        let state = data.readiness();
        ProjectionStatus {
            connection_generation: data
                .connection
                .as_ref()
                .filter(|_| state == ProjectionState::Live)
                .map(|binding| binding.generation),
            identity: data.identity(),
            state_epoch: data.state_epoch.clone(),
            host_revision: data.host_revision,
            state,
        }
    }

    fn state(&self) -> ProjectionState {
        self.read().readiness()
    }

    fn host_revision(&self) -> HostRevision {
        self.read().host_revision
    }

    fn state_epoch(&self) -> StateEpoch {
        self.read().state_epoch.clone()
    }

    async fn snapshot(&self, request: SnapshotRequest) -> Result<SnapshotPage, ProjectionError> {
        if let Some(snapshot_id) = &request.snapshot_id {
            let page = self.cached_page(snapshot_id, &request)?;
            let data = self.read();
            if data.state_epoch != page.state_epoch {
                return Err(ProjectionError::StateEpochMismatch);
            }
            if data.readiness() != ProjectionState::Live
                || data.sessions.values().any(|session| {
                    session.required_view_revision.is_some()
                        && request.session.as_ref().is_none_or(|key| {
                            key.as_str() == key_part(&session.session_id) || key.as_str() == session.session_id
                        })
                })
            {
                return Err(ProjectionError::Unavailable);
            }
            return Ok(page);
        }
        if request.part != 0 {
            return Err(ProjectionError::InvalidPart {
                part: request.part,
                parts: 1,
            });
        }
        let entry = self.make_snapshot(request.principal, request.session)?;
        let data = self.read();
        if data.state_epoch != entry.state_epoch || data.readiness() != ProjectionState::Live {
            return Err(ProjectionError::Unavailable);
        }
        let mut cache = self.snapshot_cache();
        let snapshot_id = SnapshotId::new(uuid::Uuid::now_v7().to_string())?;
        let page = self.page(&snapshot_id, &entry, 0)?;
        self.evict(&mut cache);
        cache.insert(snapshot_id.as_str().to_owned(), entry);
        Ok(page)
    }
}

fn apply_view(data: &mut ProjectionData, view: SessionView) {
    let session_id = view.session_id.clone().unwrap_or_default();
    if session_id.is_empty() {
        return;
    }
    let session = data
        .sessions
        .entry(session_id.clone())
        .or_insert_with(|| SessionState::new(session_id.clone(), String::new()));
    if let Some(required) = session.required_view_revision
        && view.revision.is_none_or(|revision| revision < required)
    {
        return;
    }
    if let Some(revision) = view.revision {
        if revision < session.revision
            || session
                .view
                .as_ref()
                .and_then(|held| held.revision)
                .is_some_and(|held| held >= revision)
        {
            return;
        }
        session.revision = revision;
    } else if session.view.is_some() {
        return;
    }
    if let Some(display_name) = &view.display_name {
        session.display_name = display_name.clone();
    }
    for window in &view.windows {
        for layer in &window.layers {
            for block in &layer.blocks {
                if let Some(block_id) = &block.block_id {
                    let entry = session
                        .blocks
                        .entry(block_id.clone())
                        .or_insert_with(|| BlockStateEntry::new(block.clone()));
                    entry.block = block.clone();
                }
            }
        }
    }
    session.required_view_revision = None;
    session.view = Some(view);
}

fn upsert_block(session: &mut SessionState, block: BlockSummary) {
    let Some(block_id) = block.block_id.clone() else {
        return;
    };
    match session.blocks.get_mut(&block_id) {
        Some(entry) => entry.block = block,
        None => {
            session.blocks.insert(block_id, BlockStateEntry::new(block));
        }
    }
}

#[cfg(test)]
mod tests;
