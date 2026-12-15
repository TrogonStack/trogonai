//! The event loop that keeps the projection in step with Rex.
//!
//! The driver owns the rebuild lifecycle: it buffers live Rex events while a
//! rebuild reads state, applies only the buffered events above the rebuild's
//! `snapshot_seq`, and publishes best-effort live signals.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use buffa::MessageField;
use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::task::JoinHandle;
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_proto::rex::v1::{Heartbeat, ScreenInvalidated};

use super::AdapterError;
use crate::constants::{MAX_PENDING_SIGNALS, MAX_REBUILD_EVENTS, REBUILD_RETRY_INITIAL, REBUILD_RETRY_MAX};
use crate::event_sink::EventSink;
use crate::events::{NormalizeError, timestamp_from_system_time};
use crate::projection::{
    EventPipeline, PendingRebuild, PipelineError, Projection, RebuildReason, RexClientStateSource,
};
use crate::rex_client::{RexClient, RexClientError, RexConnection, RexEvent};
use crate::signals::SignalPublisher;
use crate::subjects::HostAlias;

/// The rebuild lifecycle of one driver run.
struct Rebuild {
    task: Option<JoinHandle<Result<PendingRebuild, PipelineError>>>,
    generation: Option<u64>,
    discarded_through: u64,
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
            generation: None,
            discarded_through: 0,
            active: false,
            dirty: false,
            awaiting_reconnect: false,
            reason: RebuildReason::AdapterStart,
            retry: None,
            retry_delay: REBUILD_RETRY_INITIAL,
        }
    }
}

impl Rebuild {
    fn buffer(&mut self, queue: &mut Vec<RexEvent>, event: RexEvent) {
        if self.awaiting_reconnect {
            return;
        }
        if self.task.is_some() && !self.dirty {
            if queue.len() < MAX_REBUILD_EVENTS {
                queue.push(event);
                return;
            }
            self.dirty = true;
            self.reason = RebuildReason::RexEventGap;
        }
        // During backoff or after overflow, only a newer baseline can replace
        // the discarded events. Keep their sequence boundary, not their data.
        self.discarded_through = self.discarded_through.max(event.seq);
        self.discard(queue);
    }

    fn discard(&mut self, queue: &mut Vec<RexEvent>) {
        for event in queue.drain(..) {
            self.discarded_through = self.discarded_through.max(event.seq);
        }
    }
}

enum Signal {
    Heartbeat,
    Screen(ScreenInvalidated),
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

        let mut pending_signals = FuturesUnordered::new();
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
                    let result = match result {
                        Ok(pending) => {
                            let generation = rebuild.generation;
                            let current = || generation.is_some() && self.rex_client.connection_generation() == generation;
                            if !current() {
                                self.await_reconnect(&mut rebuild, &mut queue);
                                continue;
                            }
                            if let Some(reason) = self.apply_queued(pending.snapshot_seq, &mut queue).await {
                                self.request_rebuild(&mut rebuild, reason);
                                continue;
                            }
                            self.pipeline.finish_rebuild(pending, current).await.map_err(|error| error.to_string())
                        }
                        Err(error) => Err(error),
                    };
                    match result {
                        Ok(_) => {
                            rebuild.retry_delay = REBUILD_RETRY_INITIAL;
                            rebuild.active = false;
                            rebuild.discarded_through = 0;
                        }
                        Err(error) => {
                            rebuild.discard(&mut queue);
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
                    let reason = rebuild.reason;
                    self.request_rebuild(&mut rebuild, reason);
                }
                item = events.next() => {
                    match item {
                        Some(Ok(event)) => {
                            if pending_signals.len() < MAX_PENDING_SIGNALS
                                && let Some(screen) = self.pipeline.current_normalizer().screen_invalidated(&event)
                            {
                                pending_signals.push(self.publish_signal(Signal::Screen(screen)));
                            }
                            if rebuild.active {
                                rebuild.buffer(&mut queue, event);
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
                    rebuild.discarded_through = 0;
                    queue.clear();
                    events = self.rex_client.subscribe_events().await?;
                    self.request_rebuild(&mut rebuild, RebuildReason::RexReconnect);
                }
                _ = pending_signals.next(), if !pending_signals.is_empty() => {}
                _ = heartbeat.tick() => {
                    if pending_signals.len() < MAX_PENDING_SIGNALS {
                        pending_signals.push(self.publish_signal(Signal::Heartbeat));
                    }
                }
            }
        }
        Ok(())
    }

    /// Stop following the dropped connection until Rex re-establishes it.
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
            rebuild.generation = self.rex_client.connection_generation();
            rebuild.task = Some(self.spawn_rebuild(reason, rebuild.discarded_through));
        }
    }

    fn spawn_rebuild(
        &self,
        reason: RebuildReason,
        discarded_through: u64,
    ) -> JoinHandle<Result<PendingRebuild, PipelineError>> {
        let pipeline = self.pipeline.clone();
        let source = self.state_source();
        tokio::spawn(async move { pipeline.prepare_rebuild(reason, &source, discarded_through).await })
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

    async fn publish_signal(&self, signal: Signal) {
        let result = match signal {
            Signal::Screen(invalidated) => self.signals.screen_invalidated(&self.host_alias, &invalidated).await,
            Signal::Heartbeat => {
                let projection = self.pipeline.projection().status();
                let heartbeat = Heartbeat {
                    adapter_instance: Some(self.adapter_instance.clone()),
                    state_epoch: Some(projection.state_epoch.to_string()),
                    host_revision: Some(projection.host_revision.get()),
                    observed_at: MessageField::some(timestamp_from_system_time(SystemClock.system_time())),
                };
                self.signals.heartbeat(&self.host_alias, &heartbeat).await
            }
        };
        if let Err(error) = result {
            tracing::warn!(error = %error, "failed to publish Rex signal");
        }
    }
}

#[cfg(test)]
mod tests;
