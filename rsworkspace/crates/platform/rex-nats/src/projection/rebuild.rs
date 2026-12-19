//! Event publication and state rebuild orchestration.
//!
//! A single async gate serializes publication. The sink resolves only after
//! JetStream stores the event, and the projection applies it at the
//! acknowledged stream sequence before the gate is released. A snapshot can
//! therefore never claim an event that is still only in flight.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use buffa::MessageField;
use serde::Serialize;
use trogon_std::time::SystemClock;
use trogonai_proto::rex::v1::{
    BlockCreated, BlockCwdChanged, BlockSummary, ChildExit, EventSource, ProcessIdentity, ProgramStatusChanged,
    ProgramStatusRecord, SessionCreated, SessionView, SessionViewChanged,
};

use super::memory::InMemoryProjection;
use super::{HostRevision, Projection, ProjectionState, StateEpoch};
use crate::constants::TERMINAL_CREATOR;
use crate::event_sink::{EventSink, EventSinkError, NormalizedEvent, PublishReceipt};
use crate::events::{
    EnrichmentError, EventEnrichment, EventNormalizer, NormalizeError, ProcessIdentityWire, ProgramStatusRecordWire,
    key_part, process_identity, program_status_record, timestamp_from_system_time,
};
use crate::projection::ProjectionError;
use crate::rex_client::params::{Empty, Session, Terminal, to_json};
use crate::rex_client::{RexClient, RexClientError, RexConnection, RexEvent, RexMethod, RexReply, RexRequest};
use crate::rex_wire;
use crate::subjects::{BlockKey, EventKind, EventTarget, SessionKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebuildReason {
    AdapterStart,
    RexReconnect,
    RexEventGap,
    PublishFailure,
}

impl RebuildReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdapterStart => "adapter_start",
            Self::RexReconnect => "rex_reconnect",
            Self::RexEventGap => "rex_event_gap",
            Self::PublishFailure => "publish_failure",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Rex state read failed: {0}")]
pub struct StateSourceError(pub String);

impl From<rex_wire::InventoryError> for StateSourceError {
    fn from(error: rex_wire::InventoryError) -> Self {
        Self(error.0)
    }
}

#[derive(Clone, Debug)]
pub struct RexBlockState {
    pub block: BlockSummary,
    pub cwd: Option<String>,
    pub cwd_reporter: Option<ProcessIdentity>,
    pub last_exit: Option<ChildExit>,
    pub program_status: Vec<ProgramStatusRecord>,
}

#[derive(Clone, Debug)]
pub struct RexSessionState {
    pub session_id: String,
    pub display_name: String,
    pub view: Option<SessionView>,
    pub blocks: Vec<RexBlockState>,
}

#[derive(Clone, Debug)]
pub struct RexState {
    pub connection: RexConnection,
    pub rex_version: String,
    pub api_revision: u32,
    pub sessions: Vec<RexSessionState>,
    pub snapshot_seq: u64,
}

/// Reads a complete Rex state for a rebuild.
#[async_trait]
pub trait StateSource: Send + Sync {
    async fn read_state(&self) -> Result<RexState, StateSourceError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebuildOutcome {
    pub state_epoch: StateEpoch,
    pub host_revision: HostRevision,
    pub sessions: usize,
    pub snapshot_seq: u64,
}

/// A baseline whose buffered updates have not yet been applied.
pub(crate) struct PendingRebuild {
    state_epoch: StateEpoch,
    pub(crate) snapshot_seq: u64,
    rex_version: String,
    api_revision: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error(transparent)]
    Sink(#[from] EventSinkError),
    #[error(transparent)]
    Projection(#[from] ProjectionError),
    #[error(transparent)]
    Normalize(#[from] NormalizeError),
    #[error(transparent)]
    StateSource(#[from] StateSourceError),
}

pub struct EventPipeline<S, C = SystemClock> {
    sink: Arc<S>,
    projection: Arc<InMemoryProjection>,
    normalizer: EventNormalizer<C>,
    current_normalizer: Arc<RwLock<EventNormalizer<C>>>,
    adapter_instance: String,
    generation: Arc<AtomicU64>,
    write_gate: tokio::sync::Mutex<()>,
}

impl<S, C> EventPipeline<S, C>
where
    S: EventSink,
    C: trogon_std::time::EpochClock,
{
    pub fn new(
        sink: Arc<S>,
        projection: Arc<InMemoryProjection>,
        normalizer: EventNormalizer<C>,
        adapter_instance: impl Into<String>,
    ) -> Self {
        Self {
            sink,
            projection,
            current_normalizer: Arc::new(RwLock::new(normalizer.clone())),
            normalizer,
            adapter_instance: adapter_instance.into(),
            generation: Arc::new(AtomicU64::new(0)),
            write_gate: tokio::sync::Mutex::new(()),
        }
    }

    pub fn projection(&self) -> &Arc<InMemoryProjection> {
        &self.projection
    }

    pub fn normalizer(&self) -> &EventNormalizer<C> {
        &self.normalizer
    }

    pub fn current_normalizer(&self) -> EventNormalizer<C> {
        self.current_normalizer
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub async fn publish(&self, event: NormalizedEvent) -> Result<PublishReceipt, PipelineError> {
        let _gate = self.write_gate.lock().await;
        self.publish_locked(event, &|| true).await
    }

    fn ensure_current(&self, current: &impl Fn() -> bool) -> Result<(), PipelineError> {
        if current() {
            Ok(())
        } else {
            self.projection.mark_resyncing();
            Err(ProjectionError::StateEpochMismatch.into())
        }
    }

    async fn publish_locked(
        &self,
        event: NormalizedEvent,
        current: &impl Fn() -> bool,
    ) -> Result<PublishReceipt, PipelineError> {
        self.ensure_current(current)?;
        match self.sink.publish(event.clone()).await {
            Ok(receipt) => {
                self.ensure_current(current)?;
                if let Err(error) = self.projection.apply(&event, receipt.stream_sequence) {
                    self.projection.mark_resyncing();
                    return Err(PipelineError::Projection(error));
                }
                Ok(receipt)
            }
            Err(error) => {
                self.projection.mark_resyncing();
                Err(PipelineError::Sink(error))
            }
        }
    }

    /// Normalizes one raw Rex event and publishes every event derived from it,
    /// in order, before making any of them visible.
    pub async fn apply_rex_event(
        &self,
        raw: &RexEvent,
        enrichment: &dyn EventEnrichment,
    ) -> Result<Vec<PublishReceipt>, PipelineError> {
        self.apply_rex_event_if_current(raw, enrichment, || true).await
    }

    pub(crate) async fn apply_rex_event_if_current(
        &self,
        raw: &RexEvent,
        enrichment: &dyn EventEnrichment,
        current: impl Fn() -> bool,
    ) -> Result<Vec<PublishReceipt>, PipelineError> {
        let _gate = self.write_gate.lock().await;
        self.ensure_current(&current)?;
        let session_id = raw_session_id(raw);
        let block_id = raw_block_id(raw);
        let held = session_id
            .as_deref()
            .map(|session_id| self.projection.held_state(session_id, block_id.as_deref()))
            .unwrap_or_default();
        // A normalize error publishes nothing and leaves the projection as it
        // was; the caller decides whether the event needs a rebuild.
        let events = self.current_normalizer().normalize(raw, &held, enrichment).await?;
        let mut receipts = Vec::with_capacity(events.len());
        for event in events {
            receipts.push(self.publish_locked(event, &current).await?);
        }
        Ok(receipts)
    }

    /// An individual resync notice invalidates only that session. A newer
    /// view or a destroy event can resolve the notice before this retry.
    pub(crate) async fn recover_views(
        &self,
        source: &dyn EventEnrichment,
        current: impl Fn() -> bool,
    ) -> Result<(), PipelineError> {
        for (session_id, required) in self.projection.pending_views() {
            self.ensure_current(&current)?;
            let result = source.session_view(&session_id).await;
            let _gate = self.write_gate.lock().await;
            self.ensure_current(&current)?;
            if self.projection.required_view_revision(&session_id) != Some(required) {
                continue;
            }
            // Only a fresh inventory can confirm that a missing session is gone.
            // A valid older view can still catch up without changing the epoch.
            let view = result
                .map_err(|error| StateSourceError(error.to_string()))?
                .ok_or_else(|| StateSourceError("missing or invalid session view during resync".to_owned()))?;
            let revision = view
                .revision
                .ok_or_else(|| StateSourceError("missing session revision during resync".to_owned()))?;
            if revision < required {
                continue;
            }
            let key = SessionKey::new(key_part(&session_id)).map_err(|_| NormalizeError::InvalidTargetId {
                kind: "session",
                id: session_id.clone(),
            })?;
            let replacement = self.current_normalizer().derived_event(
                EventKind::SessionViewChanged,
                EventTarget::Session(key),
                &format!("session:{session_id}"),
                &format!("view:{revision}"),
                Some(revision),
                EventSource::Reconciliation,
                trogonai_proto::rex::v1::event_envelope::Data::SessionViewChanged(Box::new(SessionViewChanged {
                    view: MessageField::some(view),
                })),
            )?;
            self.publish_locked(replacement, &current).await?;
        }
        Ok(())
    }

    /// Starts a fresh epoch, re-reads Rex, publishes the baseline, and only
    /// then marks the projection live.
    pub async fn rebuild<Src>(&self, reason: RebuildReason, source: &Src) -> Result<RebuildOutcome, PipelineError>
    where
        Src: StateSource,
    {
        let pending = self.prepare_rebuild(reason, source, 0, None, || true).await?;
        self.finish_rebuild(pending, || true).await
    }

    pub(crate) async fn prepare_rebuild<Src: StateSource>(
        &self,
        reason: RebuildReason,
        source: &Src,
        discarded_through: u64,
        server_revision: Option<u32>,
        current: impl Fn() -> bool,
    ) -> Result<PendingRebuild, PipelineError> {
        self.ensure_current(&current)?;
        let state = match source.read_state().await {
            Ok(state) => state,
            Err(error) => {
                self.projection.mark_resyncing();
                return Err(PipelineError::StateSource(error));
            }
        };
        let _gate = self.write_gate.lock().await;
        if state.snapshot_seq < discarded_through {
            return Err(StateSourceError("Rex baseline predates discarded events".to_owned()).into());
        }
        if reason != RebuildReason::RexReconnect {
            for session in &state.sessions {
                if let Some(required) = self.projection.required_view_revision(&session.session_id)
                    && session
                        .view
                        .as_ref()
                        .and_then(|view| view.revision)
                        .is_none_or(|revision| revision < required)
                {
                    return Err(StateSourceError("Rex baseline predates a session resync notice".to_owned()).into());
                }
            }
        }
        self.ensure_current(&current)?;
        let state_epoch = self.projection.begin_epoch();
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let normalizer = self
            .normalizer
            .with_epoch(state_epoch.clone(), generation)
            .with_rex_identity(
                state.connection.host_id.clone(),
                state.connection.rex_instance_id.clone(),
            );
        *self
            .current_normalizer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = normalizer.clone();
        self.projection.set_adapter_identity_with_server_revision(
            self.adapter_instance.clone(),
            state.connection.host_id.clone(),
            state.connection.rex_instance_id.clone(),
            state.rex_version.clone(),
            state.api_revision,
            server_revision.unwrap_or(state.api_revision),
        );

        let reset = normalizer.adapter_state_reset(reason.as_str(), true)?;
        self.publish_locked(reset, &current).await?;

        for event in baseline_events(&normalizer, &state)? {
            self.publish_locked(event, &current).await?;
        }

        Ok(PendingRebuild {
            state_epoch,
            snapshot_seq: state.snapshot_seq,
            rex_version: state.rex_version,
            api_revision: state.api_revision,
        })
    }

    pub(crate) async fn finish_rebuild(
        &self,
        pending: PendingRebuild,
        current: impl Fn() -> bool,
    ) -> Result<RebuildOutcome, PipelineError> {
        let _gate = self.write_gate.lock().await;
        if self.projection.state_epoch() != pending.state_epoch || !current() {
            return Err(ProjectionError::StateEpochMismatch.into());
        }
        let started = self.current_normalizer().adapter_started(
            &self.adapter_instance,
            &pending.rex_version,
            pending.api_revision,
            ProjectionState::Live,
            self.projection.host_revision(),
        )?;
        // A stored announcement can outlive its connection. Only an ACK
        // observed on the same generation can make the projection live.
        self.publish_locked(started, &current).await?;
        Ok(RebuildOutcome {
            state_epoch: pending.state_epoch,
            host_revision: self.projection.host_revision(),
            sessions: self.projection.session_ids().len(),
            snapshot_seq: pending.snapshot_seq,
        })
    }
}

fn raw_session_id(raw: &RexEvent) -> Option<String> {
    let payload = raw.payload.get("payload")?;
    if let Some(session_id) = payload.get("session_id").and_then(|value| value.as_str()) {
        return Some(session_id.to_owned());
    }
    payload.get("session")?.get("session_id")?.as_str().map(str::to_owned)
}

fn raw_block_id(raw: &RexEvent) -> Option<String> {
    raw.payload.get("payload")?.get("block_id")?.as_str().map(str::to_owned)
}

fn baseline_events(
    normalizer: &EventNormalizer<impl trogon_std::time::EpochClock>,
    state: &RexState,
) -> Result<Vec<NormalizedEvent>, NormalizeError> {
    let mut events = Vec::new();
    for session in &state.sessions {
        let session_key =
            SessionKey::new(key_part(&session.session_id)).map_err(|_| NormalizeError::InvalidTargetId {
                kind: "session",
                id: session.session_id.clone(),
            })?;
        let session_target = EventTarget::Session(session_key.clone());
        let session_subject_key = format!("session:{}", session.session_id);
        events.push(normalizer.derived_event(
            EventKind::SessionCreated,
            session_target.clone(),
            &session_subject_key,
            "created",
            Some(session.view.as_ref().and_then(|view| view.revision).unwrap_or(0)),
            EventSource::Reconciliation,
            trogonai_proto::rex::v1::event_envelope::Data::SessionCreated(Box::new(SessionCreated {
                session_id: Some(session.session_id.clone()),
                display_name: Some(session.display_name.clone()),
            })),
        )?);

        if let Some(view) = &session.view {
            events.push(normalizer.derived_event(
                EventKind::SessionViewChanged,
                session_target,
                &session_subject_key,
                "view",
                view.revision,
                EventSource::Reconciliation,
                trogonai_proto::rex::v1::event_envelope::Data::SessionViewChanged(Box::new(SessionViewChanged {
                    view: MessageField::some(view.clone()),
                })),
            )?);
        }

        for block in &session.blocks {
            let Some(block_id) = block.block.block_id.clone() else {
                continue;
            };
            let block_key = BlockKey::new(key_part(&block_id)).map_err(|_| NormalizeError::InvalidTargetId {
                kind: "block",
                id: block_id.clone(),
            })?;
            let block_target = EventTarget::Block {
                session: session_key.clone(),
                block: block_key,
            };
            let block_subject_key = format!("session:{}/block:{block_id}", session.session_id);
            events.push(normalizer.derived_event(
                EventKind::BlockCreated,
                block_target.clone(),
                &block_subject_key,
                "created",
                session.view.as_ref().and_then(|view| view.revision),
                EventSource::Reconciliation,
                trogonai_proto::rex::v1::event_envelope::Data::BlockCreated(Box::new(BlockCreated {
                    block: MessageField::some(block.block.clone()),
                    session_revision: session.view.as_ref().and_then(|view| view.revision),
                })),
            )?);

            if let Some(cwd) = &block.cwd {
                events.push(normalizer.derived_event(
                    EventKind::BlockCwdChanged,
                    block_target.clone(),
                    &block_subject_key,
                    "cwd",
                    session.view.as_ref().and_then(|view| view.revision),
                    EventSource::Reconciliation,
                    trogonai_proto::rex::v1::event_envelope::Data::BlockCwdChanged(Box::new(BlockCwdChanged {
                        session_id: Some(session.session_id.clone()),
                        block_id: Some(block_id.clone()),
                        pwd: Some(cwd.clone()),
                        reporter: block.cwd_reporter.clone().map(MessageField::some).unwrap_or_default(),
                    })),
                )?);
            }

            if let Some(exit) = &block.last_exit {
                events.push(normalizer.derived_event(
                    EventKind::ChildExited,
                    block_target.clone(),
                    &block_subject_key,
                    "exit",
                    session.view.as_ref().and_then(|view| view.revision),
                    EventSource::Reconciliation,
                    trogonai_proto::rex::v1::event_envelope::Data::ChildExited(Box::new(
                        trogonai_proto::rex::v1::ChildExited {
                            session_id: Some(session.session_id.clone()),
                            block_id: Some(block_id.clone()),
                            exit_code: exit.exit_code,
                            error: exit.error.clone(),
                        },
                    )),
                )?);
            }

            for record in &block.program_status {
                let record_id = record.record_id.clone().unwrap_or_default();
                events.push(normalizer.derived_event(
                    EventKind::ProgramStatusChanged,
                    block_target.clone(),
                    &block_subject_key,
                    &format!("status:{}:{record_id}", record.root.unwrap_or(false)),
                    session.view.as_ref().and_then(|view| view.revision),
                    EventSource::Reconciliation,
                    trogonai_proto::rex::v1::event_envelope::Data::ProgramStatusChanged(Box::new(
                        ProgramStatusChanged {
                            session_id: Some(session.session_id.clone()),
                            block_id: Some(block_id.clone()),
                            record_id: Some(record_id),
                            record: MessageField::some(record.clone()),
                            reason: Some("baseline".to_owned()),
                        },
                    )),
                )?);
            }
        }
    }
    Ok(events)
}

/// Reads a complete Rex state through the existing Rex client trait.
pub struct RexClientStateSource<C> {
    client: Arc<C>,
    connection: RexConnection,
    rex_version: String,
    api_revision: u32,
}

impl<C> RexClientStateSource<C>
where
    C: RexClient,
{
    pub fn new(client: Arc<C>, connection: RexConnection, rex_version: impl Into<String>, api_revision: u32) -> Self {
        Self {
            client,
            connection,
            rex_version: rex_version.into(),
            api_revision,
        }
    }

    pub(crate) async fn refresh_version(&mut self) -> Result<u32, StateSourceError> {
        let reply = self.call("server.version", Empty {}).await?;
        self.rex_version = reply
            .payload
            .get("rex_version")
            .or_else(|| reply.payload.get("version"))
            .and_then(serde_json::Value::as_str)
            .filter(|version| !version.is_empty())
            .ok_or_else(|| StateSourceError("server.version did not report a Rex version".to_owned()))?
            .to_owned();
        Ok(reply
            .payload
            .get("api_revision")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(self.api_revision))
    }

    async fn call(&self, method: &str, payload: impl Serialize) -> Result<RexReply, StateSourceError> {
        self.call_rex(method, payload)
            .await
            .map_err(|error| StateSourceError(error.to_string()))
    }

    async fn call_rex(&self, method: &str, payload: impl Serialize) -> Result<RexReply, RexClientError> {
        let method = RexMethod::new(method).map_err(|error| RexClientError::Call(error.to_string()))?;
        let payload = to_json(payload)?;
        self.client.call(RexRequest { method, payload }).await
    }

    /// Reads one session-scoped value during a rebuild. A session destroyed
    /// between `session.list` and this read yields `None` so the rebuild skips
    /// it instead of failing.
    async fn session_read(&self, method: &str, session_id: &str) -> Result<Option<RexReply>, StateSourceError> {
        match self.call_rex(method, Session { session_id }).await {
            Ok(reply) => Ok(Some(reply)),
            Err(error) if error.is_not_found() => {
                tracing::debug!(session_id, method, "Rex session vanished during rebuild; skipping it");
                Ok(None)
            }
            Err(error) => Err(StateSourceError(error.to_string())),
        }
    }

    async fn block_state(&self, session_id: &str, block: BlockSummary) -> Result<RexBlockState, RexClientError> {
        let block_id = block.block_id.clone().unwrap_or_default();
        let is_terminal = block.creator_name.as_deref() == Some(TERMINAL_CREATOR);
        let mut state = RexBlockState {
            block,
            cwd: None,
            cwd_reporter: None,
            last_exit: None,
            program_status: Vec::new(),
        };
        if !is_terminal || block_id.is_empty() {
            return Ok(state);
        }
        let args = Terminal {
            session_id,
            block_id: &block_id,
            args: Empty {},
        };
        {
            let reply = self.call_rex("com.superlogical.terminal.pwd", args).await?;
            state.cwd = reply
                .payload
                .get("pwd")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            state.cwd_reporter = reply
                .payload
                .get("owner")
                .cloned()
                .and_then(|owner| serde_json::from_value::<ProcessIdentityWire>(owner).ok())
                .map(process_identity);
        }
        {
            let reply = self.call_rex("com.superlogical.terminal.program_status", args).await?;
            state.program_status = reply
                .payload
                .get("records")
                .and_then(|records| records.as_array())
                .map(|records| {
                    records
                        .iter()
                        .filter_map(|record| {
                            let wire: ProgramStatusRecordWire = serde_json::from_value(record.clone()).ok()?;
                            let record_id = wire.id.clone().or_else(|| wire.record_id.clone()).unwrap_or_default();
                            Some(program_status_record(
                                &record_id,
                                wire,
                                timestamp_from_system_time(std::time::SystemTime::now()),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        {
            let reply = self.call_rex("com.superlogical.terminal.process", args).await?;
            state.last_exit = reply
                .payload
                .get("last_exit")
                .cloned()
                .and_then(|exit| serde_json::from_value::<ChildExitWire>(exit).ok())
                .map(|exit| ChildExit {
                    exit_code: Some(exit.exit_code),
                    error: exit.error,
                });
        }
        Ok(state)
    }
}

#[derive(Debug, serde::Deserialize)]
struct ChildExitWire {
    exit_code: i32,
    #[serde(default)]
    error: Option<String>,
}

#[async_trait]
impl<C> StateSource for RexClientStateSource<C>
where
    C: RexClient,
{
    async fn read_state(&self) -> Result<RexState, StateSourceError> {
        // The reads below are not atomic. Only the earliest response boundary
        // is guaranteed to be reflected in every part of the state, so the
        // caller must replay events above it.
        let mut snapshot_seq = u64::MAX;
        let sessions_reply = self.call("session.list", Empty {}).await?;
        snapshot_seq = snapshot_seq.min(sessions_reply.seq);
        let sessions = rex_wire::inventory(&sessions_reply.payload, "sessions", "session_id")?;
        let mut state_sessions = Vec::with_capacity(sessions.len());
        for session in sessions {
            let session_id = session["session_id"]
                .as_str()
                .ok_or_else(|| StateSourceError("invalid session_id during rebuild".to_owned()))?;
            let display_name = session
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_owned();
            let Some(view_reply) = self.session_read("session.view", session_id).await? else {
                continue;
            };
            snapshot_seq = snapshot_seq.min(view_reply.seq);
            let view = rex_wire::inventory_view(&view_reply.payload, &self.connection.host_id, session_id)?;
            let Some(blocks_reply) = self.session_read("session.list_blocks", session_id).await? else {
                continue;
            };
            snapshot_seq = snapshot_seq.min(blocks_reply.seq);
            rex_wire::inventory(&blocks_reply.payload, "blocks", "block_id")?;
            let block_values = rex_wire::block_list(&blocks_reply.payload, session_id, &self.connection.host_id);
            let mut blocks = Vec::with_capacity(block_values.len());
            for block in block_values {
                match self.block_state(session_id, block).await {
                    Ok(state) => blocks.push(state),
                    Err(RexClientError::Rex { code, .. })
                        if matches!(code.as_str(), "block_not_found" | "session_not_found" | "not_found") =>
                    {
                        continue;
                    }
                    Err(error) => return Err(StateSourceError(error.to_string())),
                }
            }
            state_sessions.push(RexSessionState {
                session_id: session_id.to_owned(),
                display_name,
                view: Some(view),
                blocks,
            });
        }
        Ok(RexState {
            connection: self.connection.clone(),
            rex_version: self.rex_version.clone(),
            api_revision: self.api_revision,
            sessions: state_sessions,
            snapshot_seq,
        })
    }
}

#[async_trait]
impl<C> EventEnrichment for RexClientStateSource<C>
where
    C: RexClient,
{
    async fn session_view(&self, session_id: &str) -> Result<Option<SessionView>, EnrichmentError> {
        let reply = self
            .call_rex("session.view", Session { session_id })
            .await
            .map_err(enrichment_error)?;
        Ok(rex_wire::inventory_view(&reply.payload, &self.connection.host_id, session_id).ok())
    }

    async fn block_summary(&self, session_id: &str, block_id: &str) -> Result<Option<BlockSummary>, EnrichmentError> {
        let reply = self
            .call_rex("session.list_blocks", Session { session_id })
            .await
            .map_err(enrichment_error)?;
        Ok(
            rex_wire::block_list(&reply.payload, session_id, &self.connection.host_id)
                .into_iter()
                .find(|block| block.block_id.as_deref() == Some(block_id)),
        )
    }
}

fn enrichment_error(error: RexClientError) -> EnrichmentError {
    if error.is_not_found() {
        EnrichmentError::NotFound(error.to_string())
    } else {
        EnrichmentError::Failed(error.to_string())
    }
}

#[cfg(test)]
mod tests;
