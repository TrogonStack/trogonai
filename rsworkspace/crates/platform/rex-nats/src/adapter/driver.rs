//! The event loop that keeps the projection in step with Rex.
//!
//! The driver owns the rebuild lifecycle: it buffers live Rex events while a
//! rebuild reads state, applies only the buffered events above the rebuild's
//! `snapshot_seq`, and publishes best-effort live signals.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use buffa::MessageField;
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_proto::rex::v1::Heartbeat;

use super::AdapterError;

/// First delay before retrying a failed rebuild. It doubles on each further
/// failure up to [`REBUILD_RETRY_MAX`].
const REBUILD_RETRY_INITIAL: Duration = Duration::from_millis(100);
const REBUILD_RETRY_MAX: Duration = Duration::from_secs(5);
use crate::event_sink::EventSink;
use crate::events::{NormalizeError, timestamp_from_system_time};
use crate::projection::{
    EventPipeline, PipelineError, Projection, RebuildOutcome, RebuildReason, RexClientStateSource,
};
use crate::rex_client::{RexClient, RexClientError, RexConnection, RexEvent};
use crate::signals::SignalPublisher;
use crate::subjects::HostAlias;

/// The rebuild lifecycle of one driver run.
struct Rebuild {
    task: Option<JoinHandle<Result<RebuildOutcome, PipelineError>>>,
    /// Whether live events are buffered because the projection is not live.
    active: bool,
    /// Whether another rebuild must start once the one in flight ends.
    dirty: bool,
    /// Whether the Rex connection dropped and the driver waits for the
    /// reconnect signal before rebuilding.
    awaiting_reconnect: bool,
    reason: RebuildReason,
    retry: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    retry_delay: Duration,
}

impl Default for Rebuild {
    fn default() -> Self {
        Self {
            task: None,
            active: false,
            dirty: false,
            awaiting_reconnect: false,
            reason: RebuildReason::AdapterStart,
            retry: None,
            retry_delay: REBUILD_RETRY_INITIAL,
        }
    }
}

pub(crate) struct EventDriver<S, R, P> {
    pub(crate) pipeline: Arc<EventPipeline<S, SystemClock>>,
    pub(crate) rex_client: Arc<R>,
    pub(crate) signals: P,
    pub(crate) host_alias: HostAlias,
    pub(crate) adapter_instance: String,
    pub(crate) rex_version: String,
    pub(crate) connection: RexConnection,
    pub(crate) heartbeat_interval: Duration,
}

impl<S, R, P> EventDriver<S, R, P>
where
    S: EventSink + 'static,
    R: RexClient + 'static,
    P: SignalPublisher,
{
    pub(crate) async fn run<F>(&self, shutdown: &mut std::pin::Pin<Box<F>>) -> Result<(), AdapterError>
    where
        F: Future<Output = ()> + Send,
    {
        let mut events = self.rex_client.subscribe_events().await?;
        let mut reconnects = self.rex_client.reconnect_signal();
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut queue = Vec::new();
        let mut rebuild = Rebuild::default();
        self.request_rebuild(&mut rebuild, RebuildReason::AdapterStart);

        loop {
            tokio::select! {
                _ = &mut *shutdown => {
                    if let Some(task) = rebuild.task.take() {
                        task.abort();
                    }
                    break;
                }
                joined = async {
                    match rebuild.task.as_mut() {
                        Some(task) => task.await,
                        None => std::future::pending().await,
                    }
                }, if rebuild.task.is_some() => {
                    rebuild.task = None;
                    let result = match joined {
                        Ok(result) => result.map_err(|error| error.to_string()),
                        Err(error) => Err(error.to_string()),
                    };
                    if rebuild.awaiting_reconnect {
                        // The rebuild may have read state from the dropped
                        // connection; the reconnect starts the next one.
                        rebuild.dirty = false;
                        self.pipeline.projection().mark_resyncing();
                        continue;
                    }
                    if rebuild.dirty {
                        rebuild.dirty = false;
                        let reason = rebuild.reason;
                        self.request_rebuild(&mut rebuild, reason);
                        continue;
                    }
                    match result {
                        Ok(outcome) => {
                            rebuild.retry_delay = REBUILD_RETRY_INITIAL;
                            match self.apply_queued(outcome.snapshot_seq, &mut queue).await {
                                None => rebuild.active = false,
                                Some(reason) => self.request_rebuild(&mut rebuild, reason),
                            }
                        }
                        Err(error) => {
                            // A rebuild failure is transient: the projection
                            // stays resyncing and the rebuild is retried.
                            tracing::warn!(
                                error = %error,
                                retry_in_ms = rebuild.retry_delay.as_millis() as u64,
                                "Rex state rebuild failed; retrying"
                            );
                            self.pipeline.projection().mark_resyncing();
                            rebuild.retry = Some(Box::pin(tokio::time::sleep(rebuild.retry_delay)));
                            rebuild.retry_delay = (rebuild.retry_delay * 2).min(REBUILD_RETRY_MAX);
                        }
                    }
                }
                _ = async {
                    match rebuild.retry.as_mut() {
                        Some(sleep) => sleep.await,
                        None => std::future::pending().await,
                    }
                }, if rebuild.retry.is_some() => {
                    rebuild.retry = None;
                    rebuild.task = Some(self.spawn_rebuild(rebuild.reason));
                }
                item = events.next() => {
                    match item {
                        Some(Ok(event)) => {
                            self.publish_screen_invalidation(&event).await;
                            if rebuild.active {
                                queue.push(event);
                            } else if let Some(reason) = self.apply_live(event).await {
                                self.request_rebuild(&mut rebuild, reason);
                            }
                        }
                        Some(Err(RexClientError::Connect(_))) => {
                            tracing::warn!("Rex control connection dropped; waiting for reconnect");
                            self.await_reconnect(&mut rebuild, &mut queue);
                        }
                        Some(Err(RexClientError::EventSequence { expected, actual })) => {
                            tracing::warn!(expected, actual, "Rex event sequence discontinuity; waiting for reconnect");
                            self.await_reconnect(&mut rebuild, &mut queue);
                        }
                        Some(Err(error)) => {
                            tracing::warn!(error = %error, "Rex event stream failed; rebuilding state");
                            queue.clear();
                            events = self.rex_client.subscribe_events().await?;
                            self.request_rebuild(&mut rebuild, RebuildReason::RexEventGap);
                        }
                        None => return Err(AdapterError::Rex(RexClientError::EventStreamEnded)),
                    }
                }
                reconnect = reconnects.next() => {
                    let Some(reconnect) = reconnect else {
                        return Err(AdapterError::Rex(RexClientError::NotConnected));
                    };
                    tracing::info!(generation = reconnect.generation, reason = %reconnect.reason, "Rex reconnected");
                    rebuild.awaiting_reconnect = false;
                    queue.clear();
                    events = self.rex_client.subscribe_events().await?;
                    self.request_rebuild(&mut rebuild, RebuildReason::RexReconnect);
                }
                _ = heartbeat.tick() => {
                    self.publish_heartbeat().await;
                }
            }
        }
        Ok(())
    }

    /// Stops following the dropped connection. Events that still arrive on
    /// the current stream belong to the next connection and its epoch, so
    /// they are buffered and discarded when the reconnect signal arrives.
    fn await_reconnect(&self, rebuild: &mut Rebuild, queue: &mut Vec<RexEvent>) {
        self.pipeline.projection().mark_resyncing();
        rebuild.active = true;
        rebuild.awaiting_reconnect = true;
        rebuild.retry = None;
        queue.clear();
    }

    /// Marks the projection resyncing and starts a rebuild, or schedules one
    /// after the rebuild already in flight.
    fn request_rebuild(&self, rebuild: &mut Rebuild, reason: RebuildReason) {
        self.pipeline.projection().mark_resyncing();
        rebuild.active = true;
        rebuild.reason = reason;
        if rebuild.task.is_some() {
            rebuild.dirty = true;
        } else {
            rebuild.retry = None;
            rebuild.task = Some(self.spawn_rebuild(reason));
        }
    }

    fn spawn_rebuild(&self, reason: RebuildReason) -> JoinHandle<Result<RebuildOutcome, PipelineError>> {
        let pipeline = self.pipeline.clone();
        let source = self.state_source();
        tokio::spawn(async move { pipeline.rebuild(reason, &source).await })
    }

    fn state_source(&self) -> RexClientStateSource<R> {
        let connection = self.rex_client.connection().unwrap_or_else(|| self.connection.clone());
        let api_revision = connection.api_revision;
        RexClientStateSource::new(
            self.rex_client.clone(),
            connection,
            self.rex_version.clone(),
            api_revision,
        )
    }

    /// Applies one live Rex event. Returns the reason to rebuild when the
    /// projection can no longer follow Rex from live events alone. No error
    /// here stops the driver.
    async fn apply_live(&self, event: RexEvent) -> Option<RebuildReason> {
        let source = self.state_source();
        match self.pipeline.apply_rex_event(&event, &source).await {
            Ok(_) => None,
            Err(PipelineError::Normalize(NormalizeError::Enrichment(error))) => {
                tracing::warn!(seq = event.seq, error = %error, "Rex enrichment failed; rebuilding state");
                Some(RebuildReason::RexEventGap)
            }
            Err(PipelineError::Normalize(NormalizeError::EventsDropped)) => {
                tracing::warn!(seq = event.seq, "Rex dropped events; rebuilding state");
                Some(RebuildReason::RexEventGap)
            }
            Err(PipelineError::Normalize(error)) => {
                tracing::warn!(seq = event.seq, error = %error, "skipping a Rex event that cannot be normalized");
                None
            }
            Err(error @ (PipelineError::Sink(_) | PipelineError::Projection(_))) => {
                tracing::warn!(seq = event.seq, error = %error, "event publication failed; rebuilding state");
                Some(RebuildReason::PublishFailure)
            }
            Err(PipelineError::StateSource(error)) => {
                tracing::warn!(seq = event.seq, error = %error, "Rex state read failed; rebuilding state");
                Some(RebuildReason::RexEventGap)
            }
        }
    }

    /// Applies the events buffered during a rebuild. On a failure the events
    /// not yet applied stay queued for the next rebuild to filter.
    async fn apply_queued(&self, snapshot_seq: u64, queue: &mut Vec<RexEvent>) -> Option<RebuildReason> {
        queue.sort_by_key(|event| event.seq);
        queue.dedup_by_key(|event| event.seq);
        queue.retain(|event| event.seq > snapshot_seq);
        let mut pending = std::mem::take(queue).into_iter();
        while let Some(event) = pending.next() {
            if let Some(reason) = self.apply_live(event).await {
                queue.extend(pending);
                return Some(reason);
            }
        }
        None
    }

    async fn publish_screen_invalidation(&self, event: &RexEvent) {
        let Some(invalidated) = self.pipeline.current_normalizer().screen_invalidated(event) else {
            return;
        };
        if let Err(error) = self.signals.screen_invalidated(&self.host_alias, &invalidated).await {
            tracing::warn!(error = %error, "failed to publish Rex screen invalidation");
        }
    }

    async fn publish_heartbeat(&self) {
        let projection = self.pipeline.projection();
        let heartbeat = Heartbeat {
            adapter_instance: Some(self.adapter_instance.clone()),
            state_epoch: Some(projection.state_epoch().to_string()),
            host_revision: Some(projection.host_revision().get()),
            observed_at: MessageField::some(timestamp_from_system_time(SystemClock.system_time())),
        };
        if let Err(error) = self.signals.heartbeat(&self.host_alias, &heartbeat).await {
            tracing::warn!(error = %error, "failed to publish Rex heartbeat");
        }
    }
}

#[cfg(test)]
mod tests;
