//! Drives the Postgres schedules projection from the schedule event stream.
//!
//! This is additive and standalone: it does not touch the NATS KV projector or the
//! event store's append path. It reuses the schedules fold state machine
//! ([`crate::projections::schedules::apply`]) so the Postgres read model is
//! identical to the NATS one — event-for-event.
//!
//! A from-zero rebuild folds the whole log in memory and upserts each row in place
//! (so the table is never emptied — existing rows stay visible and are overwritten),
//! then reconciles away rows the replay did not produce. A resume folds each new
//! event onto the row already in the store. A per-event anomaly (undecodable,
//! foreign subject, misrouted, an invalid transition, a value Postgres cannot store)
//! is logged and skipped, never wedging the projector.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;

use async_nats::jetstream;
use futures::StreamExt;
use trogon_nats::jetstream::JetStreamGetStream;

use crate::error::SchedulerError;
use crate::kv::open_events_stream;
use crate::projections::ordered_event_consumer::OrderedEventConsumer;
use crate::projections::schedules::{
    ProjectionChange, ScheduleStreamState, apply, decode_recorded_delivery_message, event_message_sequence,
    event_names_schedule, event_replay_consumer_config, event_schedule_id, schedule_id_from_event_subject,
};
use crate::queries::ScheduleId;
use crate::{projections_v1, v1};

use super::event_stream_ended_error::EventStreamEndedError;
use super::event_stream_identity::EventStreamIdentity;
use super::store::{PostgresSchedulesProjection, is_unstorable};

/// Projects the schedule event stream into a [`PostgresSchedulesProjection`].
#[derive(Clone)]
pub struct SchedulesProjector {
    store: PostgresSchedulesProjection,
}

impl SchedulesProjector {
    pub fn new(store: PostgresSchedulesProjection) -> Self {
        Self { store }
    }

    /// Folds the event stream from the store's checkpoint up to the current tail,
    /// then returns. Idempotent: re-running re-folds only what is past the
    /// checkpoint, and folding an already-applied event yields the same projection.
    ///
    /// A checkpoint only means something for the stream it was taken from. When the
    /// stream was recreated, or its tail is behind the checkpoint, this rebuilds from
    /// zero instead of serving rows the current events never produced.
    ///
    /// A from-zero rebuild folds in memory and upserts each row in
    /// place — the table is never emptied, so concurrent reads see a complete (if
    /// briefly stale) set rather than partial data — then reconciles away rows the
    /// replay did not produce. The checkpoint advances only after the pass reaches
    /// the tail, so a crash mid-rebuild leaves it untouched and the next start
    /// re-folds idempotently. Ending before the tail is an error: the read model is
    /// not ready to serve.
    pub async fn catch_up<J>(&self, js: &J) -> Result<(), SchedulerError>
    where
        J: JetStreamGetStream<Stream = jetstream::stream::Stream>,
    {
        let stream = open_events_stream(js).await?;
        self.catch_up_stream(&stream).await
    }

    pub(in crate::projections) async fn catch_up_stream<S>(&self, stream: &S) -> Result<(), SchedulerError>
    where
        S: crate::projections::ordered_event_stream::OrderedEventStream,
    {
        let info = stream.get_info().await.map_err(|source| {
            SchedulerError::event_source("failed to query events stream info for projector catch-up", source)
        })?;
        let identity = EventStreamIdentity::from(&info);
        let target = info.state.last_sequence;
        let position = self.store.read_position().await?;
        let from_zero = !position.resumes(identity, target);
        if from_zero && position.sequence > 0 {
            tracing::warn!(
                checkpoint = position.sequence,
                last_sequence = target,
                "schedules read model checkpoint does not match the current event stream; rebuilding"
            );
        }
        if info.state.messages == 0 {
            if from_zero {
                self.store.reconcile(&HashSet::new()).await?;
                self.store.write_rebuilt_checkpoint(identity, 0).await?;
            }
            return Ok(());
        }
        if !from_zero && position.sequence == target {
            return Ok(());
        }

        // Resume after the last folded sequence; the ordered consumer filters to
        // schedule-event subjects and replays in per-subject order.
        let start = if from_zero {
            1
        } else {
            position.sequence.saturating_add(1)
        };
        let consumer = stream
            .create_ordered_consumer(event_replay_consumer_config(start))
            .await
            .map_err(|source| SchedulerError::event_source("failed to create projector catch-up consumer", source))?;
        let mut messages = consumer.messages().await.map_err(|source| {
            SchedulerError::event_source("failed to open projector catch-up message stream", source)
        })?;

        // The message stream can end before the tail is drained. Only advance the
        // checkpoint once `target` is actually folded; otherwise leave it so the
        // next start re-folds the gap instead of declaring it caught up.
        let mut rebuilt = RebuildState::default();
        let mut reached_target = false;
        while let Some(message) = messages.next().await {
            let message = message.map_err(|source| {
                SchedulerError::event_source("failed to read schedule event during projector catch-up", source)
            })?;
            let sequence = event_message_sequence(&message, "failed to read projector catch-up event metadata")?;
            if from_zero {
                self.fold_in_memory(&message, &mut rebuilt).await?;
            } else {
                self.project_message(&message).await?;
            }
            if sequence >= target {
                reached_target = true;
                break;
            }
        }

        if !reached_target {
            return Err(SchedulerError::event_source(
                "projector catch-up ended before reaching the stream tail",
                EventStreamEndedError,
            ));
        }

        if from_zero {
            // The full replay is authoritative for which schedules should exist, so
            // drop any row it did not produce (a reused database, a reset checkpoint).
            self.store.reconcile(&rebuilt.live).await?;
            return self.store.write_rebuilt_checkpoint(identity, target).await;
        }
        self.store.write_checkpoint(target).await
    }

    /// Tails the stream from the store's checkpoint indefinitely, folding each event
    /// as it arrives. Returns only with the error that stopped it, including when the
    /// message stream ends. Call [`Self::catch_up`] before running it again, which
    /// also notices a recreated event stream.
    pub async fn run<J>(&self, js: &J) -> Result<Infallible, SchedulerError>
    where
        J: JetStreamGetStream<Stream = jetstream::stream::Stream>,
    {
        let stream = open_events_stream(js).await?;
        self.run_stream(&stream).await
    }

    pub(in crate::projections) async fn run_stream<S>(&self, stream: &S) -> Result<Infallible, SchedulerError>
    where
        S: crate::projections::ordered_event_stream::OrderedEventStream,
    {
        let start = self.store.read_checkpoint().await?.saturating_add(1);
        let consumer = stream
            .create_ordered_consumer(event_replay_consumer_config(start))
            .await
            .map_err(|source| SchedulerError::event_source("failed to create projector consumer", source))?;
        let mut messages = consumer
            .messages()
            .await
            .map_err(|source| SchedulerError::event_source("failed to open projector message stream", source))?;
        while let Some(message) = messages.next().await {
            let message = message.map_err(|source| {
                SchedulerError::event_source("failed to read schedule event during projector run", source)
            })?;
            let sequence = event_message_sequence(&message, "failed to read projector event metadata")?;
            // A logged-and-skipped anomaly (foreign, malformed, misrouted, or an
            // invalid transition) produces no read-model change, so advancing past
            // it is correct and necessary for liveness — holding would re-skip the
            // same sequence forever. A real store failure returns `Err` from
            // `project_message` and short-circuits via `?` above, leaving the
            // checkpoint unadvanced so the next run re-folds that sequence.
            self.project_message(&message).await?;
            self.store.write_checkpoint(sequence).await?;
        }
        Err(SchedulerError::event_source(
            "projector message stream ended",
            EventStreamEndedError,
        ))
    }

    /// Folds one delivered event onto the schedule's current stored projection
    /// (resume and live paths). Per-event anomalies are logged and skipped; only a
    /// store failure propagates.
    async fn project_message(&self, message: &jetstream::Message) -> Result<(), SchedulerError> {
        let Some(routed) = route(message) else {
            return Ok(());
        };
        let before = self
            .store
            .get_projection(&routed.id)
            .await?
            .map_or(ScheduleStreamState::Initial, ScheduleStreamState::from);
        let after = match apply(&routed.storage_key, before, &routed.event) {
            Ok(after) => after,
            Err(source) => {
                tracing::warn!(schedule_id = %routed.id, %source, "skipping invalid schedule transition during projection");
                return Ok(());
            }
        };
        match ProjectionChange::from(&after) {
            ProjectionChange::Upsert(projection) => {
                self.upsert_if_storable(&routed.id, &projection).await?;
                Ok(())
            }
            // The change always targets this message's schedule, so reuse its id.
            ProjectionChange::Delete(_) => self.store.delete_projection(&routed.id).await,
        }
    }

    /// Writes a row unless Postgres cannot store what the event carries. Such a
    /// schedule keeps its previous row, or stays absent.
    async fn upsert_if_storable(
        &self,
        id: &ScheduleId,
        projection: &projections_v1::ScheduleProjection,
    ) -> Result<bool, SchedulerError> {
        match self.store.upsert_projection(projection).await {
            Ok(()) => Ok(true),
            Err(source) if is_unstorable(&source) => {
                tracing::warn!(schedule_id = %id, %source, "skipping schedule event Postgres cannot store");
                Ok(false)
            }
            Err(source) => Err(source),
        }
    }

    /// Folds one delivered event during a from-zero rebuild: the prior state comes
    /// from the in-memory `states` (so the replay starts from empty and never reads
    /// stale rows), each change is upserted/deleted in place, and `live` tracks the
    /// ids the replay has produced for the closing reconcile.
    async fn fold_in_memory(
        &self,
        message: &jetstream::Message,
        rebuilt: &mut RebuildState,
    ) -> Result<(), SchedulerError> {
        let Some(routed) = route(message) else {
            return Ok(());
        };
        let before = rebuilt
            .states
            .get(&routed.storage_key)
            .cloned()
            .unwrap_or(ScheduleStreamState::Initial);
        let after = match apply(&routed.storage_key, before, &routed.event) {
            Ok(after) => after,
            Err(source) => {
                tracing::warn!(schedule_id = %routed.id, %source, "skipping invalid schedule transition during rebuild");
                return Ok(());
            }
        };
        let change = ProjectionChange::from(&after);
        match &change {
            ProjectionChange::Upsert(projection) => {
                if !self.upsert_if_storable(&routed.id, projection).await? {
                    return Ok(());
                }
                rebuilt.live.insert(routed.id.clone());
            }
            ProjectionChange::Delete(_) => {
                self.store.delete_projection(&routed.id).await?;
                rebuilt.live.remove(&routed.id);
            }
        }
        rebuilt.states.insert(routed.storage_key, after.into());
        Ok(())
    }
}

/// The in-memory fold of a from-zero rebuild: the per-schedule state and the set of
/// ids the replay has produced (for the closing reconcile).
#[derive(Default)]
struct RebuildState {
    states: BTreeMap<String, ScheduleStreamState>,
    live: HashSet<ScheduleId>,
}

/// One delivered event resolved to its schedule.
struct RoutedEvent {
    storage_key: String,
    id: ScheduleId,
    event: v1::ScheduleEvent,
}

/// Decodes and routes a delivered message to its schedule, or `None` (logged) for a
/// per-event anomaly: an undecodable/unparseable payload, a foreign event type, an
/// unrecognized or mismatched subject, or an invalid id.
fn route(message: &jetstream::Message) -> Option<RoutedEvent> {
    let event = match decode_recorded_delivery_message(message) {
        Ok(event) => event,
        Err(source) => {
            tracing::warn!(%source, "skipping undecodable schedule event during projection");
            return None;
        }
    };
    let decoded = match event.decode::<v1::ScheduleEvent>() {
        Ok(decoded) => decoded,
        Err(source) => {
            tracing::warn!(%source, "skipping unparseable schedule event during projection");
            return None;
        }
    };
    // A foreign or newer-than-this-deploy event type: not part of this read model.
    let decoded = decoded.into_decoded()?;
    let subject_schedule_id = match schedule_id_from_event_subject(event.stream_id()) {
        Ok(token) => token,
        Err(source) => {
            tracing::warn!(%source, "skipping schedule event with unrecognized subject during projection");
            return None;
        }
    };
    if !event_names_schedule(&decoded, &subject_schedule_id) {
        tracing::warn!(
            %subject_schedule_id,
            schedule_id = ?event_schedule_id(&decoded),
            "skipping schedule event whose payload id does not route to its subject during projection"
        );
        return None;
    }
    Some(RoutedEvent {
        storage_key: subject_schedule_id.storage_key(),
        id: ScheduleId::from(subject_schedule_id),
        event: decoded,
    })
}
