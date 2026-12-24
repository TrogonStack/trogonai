//! Normalization from raw Rex events into the fixed v1 event table.
//!
//! Unknown Rex events and fields are ignored. The normalizer never copies
//! screen text, input, clipboard, or notification payloads into a durable
//! event. Enrichment reads only structural Rex state.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use buffa::{EnumValue, MessageField};
use buffa_types::google::protobuf::Timestamp;
use chrono::DateTime;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_proto::rex::v1::{
    AdapterStarted, AdapterStateReset, AdapterStopping, BlockClosed, BlockCreated, BlockCwdChanged, BlockRenamed,
    BlockSummary, ChildExited, EventEnvelope, EventSource, Principal, ProgramStatusChanged, ProgramStatusKey,
    ProgramStatusRecord, ProgramStatusRemoved, ScreenInvalidated, SessionCreated, SessionDestroyed, SessionRenamed,
    SessionResyncRequired, SessionView, SessionViewChanged, WindowActiveChanged, WindowClosed, WindowCreated,
    WindowRenamed, event_envelope,
};

use crate::constants::TERMINAL_CREATOR;
use crate::event_sink::{EventSinkError, NormalizedEvent};
use crate::projection_state::{HostRevision, ProjectionState, StateEpoch};
use crate::rex_client::RexEvent;
use crate::subjects::{BlockKey, EventKind, EventSubject, EventTarget, HostAlias, SessionKey, SubjectError, WindowKey};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NormalizeError {
    #[error("Rex event payload is malformed: {0}")]
    Malformed(String),
    #[error("Rex enrichment failed: {0}")]
    Enrichment(String),
    #[error("normalized event is invalid: {0}")]
    Event(#[from] EventSinkError),
    #[error("Rex event references an invalid {kind} id {id:?}")]
    InvalidTargetId { kind: &'static str, id: String },
    #[error("event subject is invalid: {0}")]
    Subject(#[from] SubjectError),
    /// Rex dropped one or more events, so the projection can no longer be
    /// trusted and state must be re-read.
    #[error("Rex dropped events")]
    EventsDropped,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnrichmentError {
    /// Rex no longer has the session or block, typically because it was
    /// destroyed after it emitted the event being enriched.
    #[error("Rex state enrichment target is gone: {0}")]
    NotFound(String),
    #[error("Rex state enrichment failed: {0}")]
    Failed(String),
}

/// Structural reads used to enrich Rex's id-only lifecycle events.
#[async_trait]
pub trait EventEnrichment: Send + Sync {
    async fn session_view(&self, session_id: &str) -> Result<Option<SessionView>, EnrichmentError>;
    async fn block_summary(&self, session_id: &str, block_id: &str) -> Result<Option<BlockSummary>, EnrichmentError>;
}

/// An enrichment source that never has extra state. Lifecycle events still
/// normalize to their id-only shape.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoEnrichment;

#[async_trait]
impl EventEnrichment for NoEnrichment {
    async fn session_view(&self, _session_id: &str) -> Result<Option<SessionView>, EnrichmentError> {
        Ok(None)
    }

    async fn block_summary(&self, _session_id: &str, _block_id: &str) -> Result<Option<BlockSummary>, EnrichmentError> {
        Ok(None)
    }
}

/// The projection values that make an incoming Rex event meaningful.
#[derive(Clone, Debug, Default)]
pub struct HeldState {
    pub session_revision: Option<u64>,
    pub session_view: Option<SessionView>,
    pub block: Option<BlockSummary>,
}

#[derive(Clone, Debug)]
pub struct EventContext {
    pub host: HostAlias,
    pub rex_host_id: String,
    pub rex_instance_id: String,
    pub state_epoch: StateEpoch,
    pub connection_generation: u64,
    pub producer: Principal,
}

#[derive(Clone, Debug)]
pub struct EventNormalizer<C = SystemClock> {
    context: EventContext,
    clock: C,
}

impl<C: EpochClock> EventNormalizer<C> {
    pub fn new(context: EventContext, clock: C) -> Self {
        Self { context, clock }
    }

    pub fn context(&self) -> &EventContext {
        &self.context
    }

    pub fn with_epoch(&self, state_epoch: StateEpoch, connection_generation: u64) -> Self {
        let mut context = self.context.clone();
        context.state_epoch = state_epoch;
        context.connection_generation = connection_generation;
        Self {
            context,
            clock: self.clock.clone(),
        }
    }

    /// Returns a normalizer that stamps events with the identity of the Rex
    /// instance the adapter is connected to now.
    pub fn with_rex_identity(mut self, rex_host_id: String, rex_instance_id: String) -> Self {
        self.context.rex_host_id = rex_host_id;
        self.context.rex_instance_id = rex_instance_id;
        self
    }

    fn now(&self) -> Timestamp {
        timestamp_from_system_time(self.clock.system_time())
    }

    #[allow(clippy::too_many_arguments)]
    fn envelope(
        &self,
        event_id: String,
        event: EventKind,
        rex_event_seq: u64,
        session_revision: Option<u64>,
        source: EventSource,
        data: event_envelope::Data,
        observed_at: Timestamp,
    ) -> EventEnvelope {
        EventEnvelope {
            event_id: Some(event_id),
            event_type: Some(event.as_terminal().to_owned()),
            state_epoch: Some(self.context.state_epoch.to_string()),
            host_id: Some(self.context.rex_host_id.clone()),
            rex_instance_id: Some(self.context.rex_instance_id.clone()),
            rex_event_seq: Some(rex_event_seq),
            session_revision,
            observed_at: MessageField::some(observed_at),
            produced_at: MessageField::some(self.now()),
            producer: MessageField::some(self.context.producer.clone()),
            actor: MessageField::none(),
            source: Some(EnumValue::from(source)),
            data: Some(data),
        }
    }

    fn event_id(&self, rex_event_seq: u64, index: usize, event: EventKind, target: &str) -> String {
        let mut hasher = Sha256::new();
        let connection_generation = self.context.connection_generation.to_string();
        let rex_event_seq = rex_event_seq.to_string();
        let index = index.to_string();
        for part in [
            self.context.state_epoch.as_str(),
            self.context.rex_instance_id.as_str(),
            connection_generation.as_str(),
            rex_event_seq.as_str(),
            index.as_str(),
            event.as_terminal(),
            target,
        ] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part.as_bytes());
        }
        format!("evt-{}", hex::encode(hasher.finalize()))
    }

    fn adapter_event_id(&self, event: EventKind) -> String {
        let mut hasher = Sha256::new();
        for part in [
            self.context.state_epoch.as_str(),
            self.context.rex_instance_id.as_str(),
            event.as_terminal(),
        ] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part.as_bytes());
        }
        format!("evt-{}", hex::encode(hasher.finalize()))
    }

    fn build(&self, subject: EventSubject, envelope: EventEnvelope) -> Result<NormalizedEvent, NormalizeError> {
        Ok(NormalizedEvent::new(subject, envelope)?)
    }

    pub fn adapter_started(
        &self,
        adapter_instance: &str,
        rex_version: &str,
        api_revision: u32,
        projection_state: ProjectionState,
        host_revision: HostRevision,
    ) -> Result<NormalizedEvent, NormalizeError> {
        let event = EventKind::AdapterStarted;
        let observed_at = self.now();
        let data = AdapterStarted {
            adapter_instance: Some(adapter_instance.to_owned()),
            host_id: Some(self.context.rex_host_id.clone()),
            rex_instance_id: Some(self.context.rex_instance_id.clone()),
            rex_version: Some(rex_version.to_owned()),
            api_revision: Some(api_revision),
            projection_state: Some(EnumValue::from(projection_state_to_proto(projection_state))),
            host_revision: Some(host_revision.get()),
        };
        let envelope = self.envelope(
            self.adapter_event_id(event),
            event,
            0,
            None,
            EventSource::Adapter,
            event_envelope::Data::AdapterStarted(Box::new(data)),
            observed_at,
        );
        self.build(
            EventSubject::new(self.context.host.clone(), EventTarget::Adapter, event)?,
            envelope,
        )
    }

    pub fn adapter_state_reset(
        &self,
        reason: &str,
        snapshot_required: bool,
    ) -> Result<NormalizedEvent, NormalizeError> {
        let event = EventKind::AdapterStateReset;
        let observed_at = self.now();
        let data = AdapterStateReset {
            state_epoch: Some(self.context.state_epoch.to_string()),
            reason: Some(reason.to_owned()),
            snapshot_required: Some(snapshot_required),
        };
        let envelope = self.envelope(
            self.adapter_event_id(event),
            event,
            0,
            None,
            EventSource::Adapter,
            event_envelope::Data::AdapterStateReset(Box::new(data)),
            observed_at,
        );
        self.build(
            EventSubject::new(self.context.host.clone(), EventTarget::Adapter, event)?,
            envelope,
        )
    }

    pub fn adapter_stopping(&self, adapter_instance: &str, reason: &str) -> Result<NormalizedEvent, NormalizeError> {
        let event = EventKind::AdapterStopping;
        let observed_at = self.now();
        let data = AdapterStopping {
            adapter_instance: Some(adapter_instance.to_owned()),
            reason: Some(reason.to_owned()),
        };
        let envelope = self.envelope(
            self.adapter_event_id(event),
            event,
            0,
            None,
            EventSource::Adapter,
            event_envelope::Data::AdapterStopping(Box::new(data)),
            observed_at,
        );
        self.build(
            EventSubject::new(self.context.host.clone(), EventTarget::Adapter, event)?,
            envelope,
        )
    }

    /// Extracts a live-only redraw hint from the Rex events that carry one.
    /// The payload's terminal contents are never copied.
    pub fn screen_invalidated(&self, raw: &RexEvent) -> Option<ScreenInvalidated> {
        let parsed = RawRexEvent::parse(&raw.payload).ok()?;
        let (session_id, block_id) = match parsed.kind {
            "screen_invalidated" => (
                parsed.payload.get("session_id")?.as_str()?.to_owned(),
                parsed.payload.get("block_id")?.as_str()?.to_owned(),
            ),
            "block_event" => {
                let envelope = BlockEventEnvelope::parse(parsed.payload).ok()?;
                screen_invalidation_ids(None, envelope)?
            }
            "session_event" => {
                let envelope = SessionEventEnvelope::parse(parsed.payload).ok()?;
                if envelope.event.kind != "block_event" {
                    return None;
                }
                let block = BlockEventEnvelope::parse(envelope.event.payload).ok()?;
                screen_invalidation_ids(Some(envelope.session_id), block)?
            }
            _ => return None,
        };
        Some(ScreenInvalidated {
            session_id: Some(session_id),
            block_id: Some(block_id),
            observed_at: MessageField::some(self.now()),
        })
    }

    /// Builds a deterministic event for adapter-originated or reconciliation
    /// state. `discriminator` separates events that share a subject, such as
    /// two program-status records on one block.
    #[allow(clippy::too_many_arguments)]
    pub fn derived_event(
        &self,
        event: EventKind,
        target: EventTarget,
        subject_key: &str,
        discriminator: &str,
        session_revision: Option<u64>,
        source: EventSource,
        data: event_envelope::Data,
    ) -> Result<NormalizedEvent, NormalizeError> {
        let observed_at = self.now();
        let target_key = format!("{subject_key}/{discriminator}");
        let envelope = self.envelope(
            self.event_id(0, 0, event, &target_key),
            event,
            0,
            session_revision,
            source,
            data,
            observed_at,
        );
        self.build(EventSubject::new(self.context.host.clone(), target, event)?, envelope)
    }

    /// Normalizes one raw Rex event. An unknown event yields an empty vector.
    pub async fn normalize(
        &self,
        raw: &RexEvent,
        held: &HeldState,
        enrichment: &dyn EventEnrichment,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        let observed_at = self.now();
        let parsed = RawRexEvent::parse(&raw.payload)?;

        match parsed.kind {
            "session_created" => self.session_created(raw, parsed.payload, observed_at),
            "session_destroyed" => self.session_destroyed(raw, parsed.payload, observed_at),
            "session_event" => {
                let envelope = SessionEventEnvelope::parse(parsed.payload)?;
                self.session_event(raw, envelope, held, enrichment, observed_at).await
            }
            "block_event" => {
                let envelope = BlockEventEnvelope::parse(parsed.payload)?;
                let session_id = envelope.session_id.unwrap_or_default().to_owned();
                self.block_event(raw, session_id, None, envelope, held, observed_at)
                    .await
            }
            // Rex reports an oversized or lost event this way. The caller
            // must re-read state rather than trust the projection.
            "event_dropped" => Err(NormalizeError::EventsDropped),
            _ => Ok(Vec::new()),
        }
    }

    fn session_created(
        &self,
        raw: &RexEvent,
        payload: &Value,
        observed_at: Timestamp,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        let payload: SessionCreatedPayload = decode(payload)?;
        let session_id = payload.session.session_id;
        let session = SessionKey::new(key_part(&session_id)).map_err(|_| NormalizeError::InvalidTargetId {
            kind: "session",
            id: session_id.clone(),
        })?;
        let event = EventKind::SessionCreated;
        let target = format!("session:{session_id}");
        let data = SessionCreated {
            session_id: Some(session_id),
            display_name: Some(payload.session.label),
        };
        let envelope = self.envelope(
            self.event_id(raw.seq, 0, event, &target),
            event,
            raw.seq,
            None,
            EventSource::Rex,
            event_envelope::Data::SessionCreated(Box::new(data)),
            observed_at,
        );
        let subject = EventSubject::new(self.context.host.clone(), EventTarget::Session(session), event)?;
        Ok(vec![self.build(subject, envelope)?])
    }

    fn session_destroyed(
        &self,
        raw: &RexEvent,
        payload: &Value,
        observed_at: Timestamp,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        let payload: SessionDestroyedPayload = decode(payload)?;
        let session_id = payload.session_id;
        let session = SessionKey::new(key_part(&session_id)).map_err(|_| NormalizeError::InvalidTargetId {
            kind: "session",
            id: session_id.clone(),
        })?;
        let event = EventKind::SessionDestroyed;
        let target = format!("session:{session_id}");
        let data = SessionDestroyed {
            session_id: Some(session_id),
            reason: Some("rex".to_owned()),
        };
        let envelope = self.envelope(
            self.event_id(raw.seq, 0, event, &target),
            event,
            raw.seq,
            None,
            EventSource::Rex,
            event_envelope::Data::SessionDestroyed(Box::new(data)),
            observed_at,
        );
        let subject = EventSubject::new(self.context.host.clone(), EventTarget::Session(session), event)?;
        Ok(vec![self.build(subject, envelope)?])
    }

    async fn session_event(
        &self,
        raw: &RexEvent,
        envelope: SessionEventEnvelope<'_>,
        held: &HeldState,
        enrichment: &dyn EventEnrichment,
        observed_at: Timestamp,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        let session_id = envelope.session_id.to_owned();
        let session = SessionKey::new(key_part(&session_id)).map_err(|_| NormalizeError::InvalidTargetId {
            kind: "session",
            id: session_id.clone(),
        })?;
        match envelope.event.kind {
            "session_label_changed" => {
                let payload: SessionLabelChangedPayload = decode(envelope.event.payload)?;
                let event = EventKind::SessionRenamed;
                let target = format!("session:{session_id}");
                let data = SessionRenamed {
                    session_id: Some(session_id),
                    display_name: Some(payload.label),
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::SessionRenamed(Box::new(data)),
                    observed_at,
                );
                let subject = EventSubject::new(self.context.host.clone(), EventTarget::Session(session), event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "session_view_changed" => {
                let payload: SessionViewChangedPayload = decode(envelope.event.payload)?;
                if held.session_revision.is_some_and(|held| payload.revision <= held) {
                    return Ok(Vec::new());
                }
                let view = match enrichment.session_view(&session_id).await {
                    Ok(view) => view,
                    // The session is gone; its session_destroyed event
                    // carries the state change.
                    Err(EnrichmentError::NotFound(_)) => return Ok(Vec::new()),
                    Err(EnrichmentError::Failed(error)) => return Err(NormalizeError::Enrichment(error)),
                };
                let Some(view) = view.filter(|view| view.revision.is_some_and(|revision| revision >= payload.revision))
                else {
                    return Ok(vec![self.resync_required(
                        raw,
                        &session_id,
                        session,
                        payload.revision,
                        observed_at,
                    )?]);
                };
                let renames = if let Some(held_view) = &held.session_view {
                    self.renames_from_view(raw, &session_id, &session, held_view, &view, observed_at.clone())?
                } else {
                    Vec::new()
                };
                let event = EventKind::SessionViewChanged;
                let target = format!("session:{session_id}");
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    view.revision,
                    EventSource::Rex,
                    SessionViewChanged {
                        view: MessageField::some(view),
                    }
                    .into(),
                    observed_at,
                );
                let subject = EventSubject::new(self.context.host.clone(), EventTarget::Session(session), event)?;
                let mut events = Vec::with_capacity(1 + renames.len());
                events.push(self.build(subject, envelope)?);
                events.extend(renames);
                Ok(events)
            }
            "window_created" => {
                let payload: WindowCreatedPayload = decode(envelope.event.payload)?;
                let event = EventKind::WindowCreated;
                let target = format!("session:{session_id}/window:{}", payload.window_id);
                let data = WindowCreated {
                    session_id: Some(session_id),
                    window_id: Some(payload.window_id),
                    display_name: Some(payload.label),
                    session_revision: held.session_revision,
                };
                self.window_event(
                    raw,
                    session,
                    event,
                    &target,
                    data.into(),
                    held.session_revision,
                    observed_at,
                )
            }
            "window_closed" => {
                let payload: WindowClosedPayload = decode(envelope.event.payload)?;
                let event = EventKind::WindowClosed;
                let target = format!("session:{session_id}/window:{}", payload.window_id);
                let data = WindowClosed {
                    session_id: Some(session_id),
                    window_id: Some(payload.window_id),
                    reason: Some("rex".to_owned()),
                    session_revision: held.session_revision,
                };
                self.window_event(
                    raw,
                    session,
                    event,
                    &target,
                    data.into(),
                    held.session_revision,
                    observed_at,
                )
            }
            "window_label_changed" => {
                let payload: WindowLabelChangedPayload = decode(envelope.event.payload)?;
                let event = EventKind::WindowRenamed;
                let target = format!("session:{session_id}/window:{}", payload.window_id);
                let data = WindowRenamed {
                    session_id: Some(session_id),
                    window_id: Some(payload.window_id),
                    display_name: Some(payload.label),
                    session_revision: held.session_revision,
                };
                self.window_event(
                    raw,
                    session,
                    event,
                    &target,
                    data.into(),
                    held.session_revision,
                    observed_at,
                )
            }
            "active_window_changed" => {
                let payload: ActiveWindowChangedPayload = decode(envelope.event.payload)?;
                let event = EventKind::WindowActiveChanged;
                // The contract addresses this event by the newly active window,
                // so a session left without an active window has no subject.
                // The window_closed event that caused it updates the projection.
                let Some(active_window_id) = payload.window_id else {
                    return Ok(Vec::new());
                };
                let window =
                    WindowKey::new(key_part(&active_window_id)).map_err(|_| NormalizeError::InvalidTargetId {
                        kind: "window",
                        id: active_window_id.clone(),
                    })?;
                let target = format!("session:{session_id}/window:{active_window_id}");
                let data = WindowActiveChanged {
                    session_id: Some(session_id),
                    active_window_id: Some(active_window_id),
                    session_revision: held.session_revision,
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::WindowActiveChanged(Box::new(data)),
                    observed_at,
                );
                let subject = EventSubject::new(
                    self.context.host.clone(),
                    EventTarget::Window { session, window },
                    event,
                )?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "block_created" => {
                let payload: BlockCreatedPayload = decode(envelope.event.payload)?;
                let block_id = payload.block_id;
                let block = BlockKey::new(key_part(&block_id)).map_err(|_| NormalizeError::InvalidTargetId {
                    kind: "block",
                    id: block_id.clone(),
                })?;
                let summary = match enrichment.block_summary(&session_id, &block_id).await {
                    Ok(summary) => summary.unwrap_or_else(|| minimal_block(&session_id, &block_id)),
                    // Publishing the block would resurrect a destroyed
                    // session in the projection.
                    Err(EnrichmentError::NotFound(_)) => return Ok(Vec::new()),
                    Err(EnrichmentError::Failed(error)) => return Err(NormalizeError::Enrichment(error)),
                };
                let event = EventKind::BlockCreated;
                let target = format!("session:{session_id}/block:{block_id}");
                let data = BlockCreated {
                    block: MessageField::some(summary),
                    session_revision: held.session_revision,
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::BlockCreated(Box::new(data)),
                    observed_at,
                );
                let subject =
                    EventSubject::new(self.context.host.clone(), EventTarget::Block { session, block }, event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "block_closed" => {
                let payload: BlockClosedPayload = decode(envelope.event.payload)?;
                let block_id = payload.block_id;
                let block = BlockKey::new(key_part(&block_id)).map_err(|_| NormalizeError::InvalidTargetId {
                    kind: "block",
                    id: block_id.clone(),
                })?;
                let summary = held
                    .block
                    .clone()
                    .unwrap_or_else(|| minimal_block(&session_id, &block_id));
                let event = EventKind::BlockClosed;
                let target = format!("session:{session_id}/block:{block_id}");
                let data = BlockClosed {
                    session_id: Some(session_id),
                    block_id: Some(block_id),
                    display_name: summary.display_name.clone(),
                    creator_name: summary.creator_name.clone(),
                    flavor: summary.flavor.clone(),
                    reason: Some("rex".to_owned()),
                    session_revision: held.session_revision,
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::BlockClosed(Box::new(data)),
                    observed_at,
                );
                let subject =
                    EventSubject::new(self.context.host.clone(), EventTarget::Block { session, block }, event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "block_event" => {
                let envelope = BlockEventEnvelope::parse(envelope.event.payload)?;
                self.block_event(raw, session_id, Some(session), envelope, held, observed_at)
                    .await
            }
            _ => Ok(Vec::new()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn window_event(
        &self,
        raw: &RexEvent,
        session: SessionKey,
        event: EventKind,
        target: &str,
        data: WindowEventData,
        session_revision: Option<u64>,
        observed_at: Timestamp,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        let window = match &data {
            WindowEventData::Created(data) => data.window_id.clone().unwrap_or_default(),
            WindowEventData::Closed(data) => data.window_id.clone().unwrap_or_default(),
            WindowEventData::Renamed(data) => data.window_id.clone().unwrap_or_default(),
        };
        let window = WindowKey::new(key_part(&window)).map_err(|_| NormalizeError::InvalidTargetId {
            kind: "window",
            id: window,
        })?;
        let data = match data {
            WindowEventData::Created(data) => event_envelope::Data::WindowCreated(Box::new(data)),
            WindowEventData::Closed(data) => event_envelope::Data::WindowClosed(Box::new(data)),
            WindowEventData::Renamed(data) => event_envelope::Data::WindowRenamed(Box::new(data)),
        };
        let envelope = self.envelope(
            self.event_id(raw.seq, 0, event, target),
            event,
            raw.seq,
            session_revision,
            EventSource::Rex,
            data,
            observed_at,
        );
        let subject = EventSubject::new(
            self.context.host.clone(),
            EventTarget::Window { session, window },
            event,
        )?;
        Ok(vec![self.build(subject, envelope)?])
    }

    fn resync_required(
        &self,
        raw: &RexEvent,
        session_id: &str,
        session: SessionKey,
        session_revision: u64,
        observed_at: Timestamp,
    ) -> Result<NormalizedEvent, NormalizeError> {
        let event = EventKind::SessionResyncRequired;
        let target = format!("session:{session_id}");
        let data = SessionResyncRequired {
            session_id: Some(session_id.to_owned()),
            session_revision: Some(session_revision),
        };
        let envelope = self.envelope(
            self.event_id(raw.seq, 0, event, &target),
            event,
            raw.seq,
            Some(session_revision),
            EventSource::Rex,
            event_envelope::Data::SessionResyncRequired(Box::new(data)),
            observed_at,
        );
        let subject = EventSubject::new(self.context.host.clone(), EventTarget::Session(session), event)?;
        self.build(subject, envelope)
    }

    fn renames_from_view(
        &self,
        raw: &RexEvent,
        session_id: &str,
        session: &SessionKey,
        held_view: &SessionView,
        new_view: &SessionView,
        observed_at: Timestamp,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        let held_labels = block_labels(held_view);
        let mut events = Vec::new();
        for (block_id, label) in block_labels(new_view) {
            let Some(previous) = held_labels.get(&block_id) else {
                continue;
            };
            if previous == &label {
                continue;
            }
            let block = BlockKey::new(key_part(&block_id)).map_err(|_| NormalizeError::InvalidTargetId {
                kind: "block",
                id: block_id.clone(),
            })?;
            let event = EventKind::BlockRenamed;
            let target = format!("session:{session_id}/block:{block_id}");
            let data = BlockRenamed {
                session_id: Some(session_id.to_owned()),
                block_id: Some(block_id.clone()),
                display_name: Some(label),
                session_revision: new_view.revision,
            };
            let envelope = self.envelope(
                self.event_id(raw.seq, events.len() + 1, event, &target),
                event,
                raw.seq,
                new_view.revision,
                EventSource::Rex,
                event_envelope::Data::BlockRenamed(Box::new(data)),
                observed_at.clone(),
            );
            let subject = EventSubject::new(
                self.context.host.clone(),
                EventTarget::Block {
                    session: session.clone(),
                    block,
                },
                event,
            )?;
            events.push(self.build(subject, envelope)?);
        }
        Ok(events)
    }

    async fn block_event(
        &self,
        raw: &RexEvent,
        session_id: String,
        session: Option<SessionKey>,
        envelope: BlockEventEnvelope<'_>,
        held: &HeldState,
        observed_at: Timestamp,
    ) -> Result<Vec<NormalizedEvent>, NormalizeError> {
        if let Some(creator) = envelope.creator_name
            && creator != TERMINAL_CREATOR
        {
            return Ok(Vec::new());
        }
        let block_id = envelope.block_id.to_owned();
        let block = BlockKey::new(key_part(&block_id)).map_err(|_| NormalizeError::InvalidTargetId {
            kind: "block",
            id: block_id.clone(),
        })?;
        if session_id.is_empty() {
            return Ok(Vec::new());
        }
        let session = match session {
            Some(session) => session,
            None => SessionKey::new(key_part(&session_id)).map_err(|_| NormalizeError::InvalidTargetId {
                kind: "session",
                id: session_id.clone(),
            })?,
        };
        let target = format!("session:{session_id}/block:{block_id}");
        match envelope.name {
            "pwd_changed" => {
                let payload: PwdChangedPayload = decode(envelope.payload)?;
                let event = EventKind::BlockCwdChanged;
                let data = BlockCwdChanged {
                    session_id: Some(session_id),
                    block_id: Some(block_id),
                    pwd: Some(payload.pwd),
                    reporter: payload
                        .owner
                        .map(|owner| MessageField::some(process_identity(owner)))
                        .unwrap_or_default(),
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::BlockCwdChanged(Box::new(data)),
                    observed_at,
                );
                let subject =
                    EventSubject::new(self.context.host.clone(), EventTarget::Block { session, block }, event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "child_exited" => {
                let payload: ChildExitedPayload = decode(envelope.payload)?;
                let event = EventKind::ChildExited;
                let data = ChildExited {
                    session_id: Some(session_id),
                    block_id: Some(block_id),
                    exit_code: Some(payload.exit_code),
                    error: payload.error,
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::ChildExited(Box::new(data)),
                    observed_at,
                );
                let subject =
                    EventSubject::new(self.context.host.clone(), EventTarget::Block { session, block }, event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "program_status_changed" => {
                let payload: ProgramStatusChangedPayload = decode(envelope.payload)?;
                let event = EventKind::ProgramStatusChanged;
                let record = program_status_record(&payload.id, payload.record, observed_at.clone());
                let data = ProgramStatusChanged {
                    session_id: Some(session_id),
                    block_id: Some(block_id),
                    record_id: Some(payload.id),
                    record: MessageField::some(record),
                    reason: Some(payload.reason),
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::ProgramStatusChanged(Box::new(data)),
                    observed_at,
                );
                let subject =
                    EventSubject::new(self.context.host.clone(), EventTarget::Block { session, block }, event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            "program_status_removed" => {
                let payload: ProgramStatusRemovedPayload = decode(envelope.payload)?;
                let event = EventKind::ProgramStatusRemoved;
                let data = ProgramStatusRemoved {
                    session_id: Some(session_id),
                    block_id: Some(block_id),
                    record_keys: payload
                        .ids
                        .into_iter()
                        .map(|id| ProgramStatusKey {
                            record_id: Some(id.clone()),
                            root: Some(id.is_empty()),
                        })
                        .collect(),
                    reason: Some(payload.reason),
                };
                let envelope = self.envelope(
                    self.event_id(raw.seq, 0, event, &target),
                    event,
                    raw.seq,
                    held.session_revision,
                    EventSource::Rex,
                    event_envelope::Data::ProgramStatusRemoved(Box::new(data)),
                    observed_at,
                );
                let subject =
                    EventSubject::new(self.context.host.clone(), EventTarget::Block { session, block }, event)?;
                Ok(vec![self.build(subject, envelope)?])
            }
            _ => Ok(Vec::new()),
        }
    }
}

fn projection_state_to_proto(state: ProjectionState) -> trogonai_proto::rex::v1::ProjectionState {
    match state {
        ProjectionState::Rebuilding => trogonai_proto::rex::v1::ProjectionState::Rebuilding,
        ProjectionState::Live => trogonai_proto::rex::v1::ProjectionState::Live,
        ProjectionState::Resyncing => trogonai_proto::rex::v1::ProjectionState::Resyncing,
    }
}

pub(crate) fn key_part(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, key)| key)
}

fn decode<'a, T: Deserialize<'a>>(value: &'a Value) -> Result<T, NormalizeError> {
    T::deserialize(value).map_err(|error| NormalizeError::Malformed(error.to_string()))
}

pub(crate) fn timestamp_from_system_time(time: std::time::SystemTime) -> Timestamp {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => Timestamp {
            seconds: duration.as_secs() as i64,
            nanos: duration.subsec_nanos() as i32,
            ..Default::default()
        },
        Err(error) => {
            let duration = error.duration();
            let nanos = duration.subsec_nanos() as i32;
            Timestamp {
                seconds: -(duration.as_secs() as i64) - i64::from(nanos != 0),
                nanos: if nanos == 0 { 0 } else { 1_000_000_000 - nanos },
                ..Default::default()
            }
        }
    }
}

pub(crate) fn parse_timestamp(value: &str) -> Option<Timestamp> {
    let parsed = DateTime::parse_from_rfc3339(value).ok()?;
    Some(Timestamp {
        seconds: parsed.timestamp(),
        nanos: parsed.timestamp_subsec_nanos() as i32,
        ..Default::default()
    })
}

pub(crate) fn minimal_block(session_id: &str, block_id: &str) -> BlockSummary {
    BlockSummary {
        block_id: Some(block_id.to_owned()),
        session_id: Some(session_id.to_owned()),
        ..BlockSummary::default()
    }
}

pub(crate) fn process_identity(wire: ProcessIdentityWire) -> trogonai_proto::rex::v1::ProcessIdentity {
    trogonai_proto::rex::v1::ProcessIdentity {
        pid: wire.pid,
        name: wire.name,
    }
}

pub(crate) fn program_status_record(
    record_id: &str,
    wire: ProgramStatusRecordWire,
    observed_at: Timestamp,
) -> ProgramStatusRecord {
    let updated_at = wire
        .updated_at
        .as_deref()
        .and_then(parse_timestamp)
        .unwrap_or(observed_at);
    ProgramStatusRecord {
        record_id: Some(record_id.to_owned()),
        root: Some(wire.root.unwrap_or(record_id.is_empty())),
        state: wire.state,
        kind: wire.kind,
        app: wire.app,
        effective_app: wire.effective_app,
        title: wire.title,
        msg: wire.msg,
        progress: wire.progress,
        owner: wire
            .owner
            .map(|owner| MessageField::some(process_identity(owner)))
            .unwrap_or_default(),
        updated_at: MessageField::some(updated_at),
    }
}

fn block_labels(view: &SessionView) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    for window in &view.windows {
        for layer in &window.layers {
            for block in &layer.blocks {
                if let Some(block_id) = &block.block_id {
                    labels.insert(block_id.clone(), block.display_name.clone().unwrap_or_default());
                }
            }
        }
    }
    labels
}

enum WindowEventData {
    Created(WindowCreated),
    Closed(WindowClosed),
    Renamed(WindowRenamed),
}

impl From<WindowCreated> for WindowEventData {
    fn from(value: WindowCreated) -> Self {
        Self::Created(value)
    }
}

impl From<WindowClosed> for WindowEventData {
    fn from(value: WindowClosed) -> Self {
        Self::Closed(value)
    }
}

impl From<WindowRenamed> for WindowEventData {
    fn from(value: WindowRenamed) -> Self {
        Self::Renamed(value)
    }
}

// Read routing fields without duplicating the JSON tree. Only recognized
// events deserialize their payload, which can contain large terminal data.
struct RawRexEvent<'a> {
    kind: &'a str,
    payload: &'a Value,
}

impl<'a> RawRexEvent<'a> {
    fn parse(value: &'a Value) -> Result<Self, NormalizeError> {
        Ok(Self {
            kind: decode(&value["type"])?,
            payload: &value["payload"],
        })
    }
}

struct SessionEventEnvelope<'a> {
    session_id: &'a str,
    event: RawRexEvent<'a>,
}

impl<'a> SessionEventEnvelope<'a> {
    fn parse(value: &'a Value) -> Result<Self, NormalizeError> {
        Ok(Self {
            session_id: decode(&value["session_id"])?,
            event: RawRexEvent::parse(&value["event"])?,
        })
    }
}

struct BlockEventEnvelope<'a> {
    session_id: Option<&'a str>,
    block_id: &'a str,
    creator_name: Option<&'a str>,
    name: &'a str,
    payload: &'a Value,
}

impl<'a> BlockEventEnvelope<'a> {
    fn parse(value: &'a Value) -> Result<Self, NormalizeError> {
        Ok(Self {
            session_id: decode(&value["session_id"])?,
            block_id: decode(&value["block_id"])?,
            creator_name: decode(&value["creator_name"])?,
            name: decode(&value["name"])?,
            payload: &value["payload"],
        })
    }
}

fn screen_invalidation_ids<'a>(
    session_id: Option<&'a str>,
    envelope: BlockEventEnvelope<'a>,
) -> Option<(String, String)> {
    if envelope.name != "screen_invalidated" {
        return None;
    }
    if let Some(creator) = envelope.creator_name
        && creator != TERMINAL_CREATOR
    {
        return None;
    }
    let session_id = envelope
        .session_id
        .or(session_id)
        .or_else(|| envelope.payload.get("session_id")?.as_str())?;
    Some((session_id.to_owned(), envelope.block_id.to_owned()))
}

#[derive(Debug, Deserialize)]
struct SessionRef {
    session_id: String,
    label: String,
}

#[derive(Debug, Deserialize)]
struct SessionCreatedPayload {
    session: SessionRef,
}

#[derive(Debug, Deserialize)]
struct SessionDestroyedPayload {
    session_id: String,
}

#[derive(Debug, Deserialize)]
struct SessionLabelChangedPayload {
    label: String,
}

#[derive(Debug, Deserialize)]
struct SessionViewChangedPayload {
    revision: u64,
}

#[derive(Debug, Deserialize)]
struct WindowCreatedPayload {
    window_id: String,
    label: String,
}

#[derive(Debug, Deserialize)]
struct WindowClosedPayload {
    window_id: String,
}

#[derive(Debug, Deserialize)]
struct WindowLabelChangedPayload {
    window_id: String,
    label: String,
}

#[derive(Debug, Deserialize)]
struct ActiveWindowChangedPayload {
    #[serde(default)]
    window_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BlockCreatedPayload {
    block_id: String,
}

#[derive(Debug, Deserialize)]
struct BlockClosedPayload {
    block_id: String,
}

#[derive(Debug, Deserialize)]
struct PwdChangedPayload {
    pwd: String,
    #[serde(default)]
    owner: Option<ProcessIdentityWire>,
}

#[derive(Debug, Deserialize)]
struct ChildExitedPayload {
    exit_code: i32,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProgramStatusChangedPayload {
    id: String,
    record: ProgramStatusRecordWire,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Deserialize)]
struct ProgramStatusRemovedPayload {
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    reason: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProcessIdentityWire {
    #[serde(default)]
    pub pid: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProgramStatusRecordWire {
    #[serde(default)]
    pub root: Option<bool>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub effective_app: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(default)]
    pub progress: Option<u32>,
    #[serde(default)]
    pub owner: Option<ProcessIdentityWire>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub record_id: Option<String>,
}

/// Keeps the trait object-safe for the pipeline while allowing tests to use a
/// cheap fixed clock.
pub type SharedClock = Arc<dyn EpochClock>;

#[cfg(test)]
mod tests;
