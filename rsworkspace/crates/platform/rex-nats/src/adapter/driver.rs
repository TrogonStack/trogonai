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
use tokio::sync::mpsc;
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
        // Install the reconnect listener first. A disconnect during event
        // subscription must not leave the driver waiting for a missed signal.
        let mut reconnects = self.rex_client.reconnect_signal();
        let mut reason = RebuildReason::AdapterStart;
        let mut connected = true;
        loop {
            tokio::select! {
                biased;
                _ = &mut *shutdown => return Ok(()),
                reconnect = reconnects.next() => {
                    let Some(reconnect) = reconnect else {
                        return Err(AdapterError::Rex(RexClientError::NotConnected));
                    };
                    tracing::info!(generation = reconnect.generation, reason = %reconnect.reason, "Rex reconnected");
                    reason = RebuildReason::RexReconnect;
                    connected = true;
                }
                result = self.drive_connection(reason), if connected => {
                    result?;
                    connected = false;
                }
            }
            self.pipeline.projection().mark_resyncing();
        }
    }

    /// The driver owns all work for this connection. Dropping the future on
    /// reconnect or shutdown cancels pending reads and publishes before cleanup.
    async fn drive_connection(&self, mut reason: RebuildReason) -> Result<(), AdapterError> {
        let Some(generation) = self.rex_client.connection_generation() else {
            return Ok(());
        };
        self.pipeline
            .projection()
            .bind_connection(self.rex_client.clone(), generation);
        let mut events = self.rex_client.subscribe_events().await?;
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pending_signals = FuturesUnordered::new();
        let mut discarded_through = 0;

        'rebuild: loop {
            self.pipeline.projection().mark_resyncing();
            let (sender, queue) = mpsc::channel(MAX_REBUILD_EVENTS);
            let work = self.synchronize(generation, reason, discarded_through, queue);
            tokio::pin!(work);
            loop {
                tokio::select! {
                    () = &mut work => return Ok(()),
                    item = events.next() => {
                        let event = match item {
                            Some(Ok(event)) => event,
                            Some(Err(RexClientError::Connect(_) | RexClientError::EventSequence { .. })) => return Ok(()),
                            Some(Err(error)) => {
                                tracing::warn!(%error, "Rex event stream failed; rebuilding state");
                                events = self.rex_client.subscribe_events().await?;
                                reason = RebuildReason::RexEventGap;
                                continue 'rebuild;
                            }
                            None => return Err(AdapterError::Rex(RexClientError::EventStreamEnded)),
                        };
                        if self.rex_client.connection_generation() != Some(generation) {
                            return Ok(());
                        }
                        if pending_signals.len() < MAX_PENDING_SIGNALS
                            && let Some(screen) = self.pipeline.current_normalizer().screen_invalidated(&event)
                        {
                            pending_signals.push(self.publish_signal(Signal::Screen(screen)));
                        }
                        if let Err(error) = sender.try_send(event) {
                            // The stream is ordered. A new baseline must cover
                            // every dropped event, including the one that overflowed.
                            discarded_through = error.into_inner().seq;
                            reason = RebuildReason::RexEventGap;
                            continue 'rebuild;
                        }
                    }
                    _ = pending_signals.next(), if !pending_signals.is_empty() => {}
                    _ = heartbeat.tick() => {
                        if pending_signals.len() < MAX_PENDING_SIGNALS {
                            pending_signals.push(self.publish_signal(Signal::Heartbeat));
                        }
                    }
                }
            }
        }
    }

    async fn synchronize(
        &self,
        generation: u64,
        mut reason: RebuildReason,
        mut discarded_through: u64,
        mut queue: mpsc::Receiver<RexEvent>,
    ) {
        let current = || self.rex_client.connection_generation() == Some(generation);
        let mut retry_delay = REBUILD_RETRY_INITIAL;
        'rebuild: while current() {
            self.pipeline.projection().mark_resyncing();
            let mut source = self.state_source();
            let result = async {
                let server_revision = source.refresh_version().await?;
                let pending: PendingRebuild = self
                    .pipeline
                    .prepare_rebuild(reason, &source, discarded_through, Some(server_revision), current)
                    .await?;
                let floor = pending.snapshot_seq;
                if let Some(retry) = self.catch_up(&mut queue, floor, &source, current).await {
                    return Ok(Err(retry));
                }
                let outcome = self.pipeline.finish_rebuild(pending, current).await?;
                // The driver continues to queue events while JetStream
                // acknowledges the announcement. Drain them before serving.
                if let Some(retry) = self.catch_up(&mut queue, floor, &source, current).await {
                    return Ok(Err(retry));
                }
                self.pipeline.projection().complete_catch_up(&outcome.state_epoch)?;
                Ok::<_, PipelineError>(Ok(floor))
            }
            .await;
            let floor = match result {
                Ok(Ok(floor)) => {
                    retry_delay = REBUILD_RETRY_INITIAL;
                    floor
                }
                Ok(Err(retry)) => {
                    reason = retry;
                    continue;
                }
                Err(error) => {
                    if !current() {
                        return;
                    }
                    self.pipeline.projection().mark_resyncing();
                    tracing::warn!(%error, retry_in_ms = retry_delay.as_millis() as u64, "Rex state rebuild failed; retrying");
                    tokio::time::sleep(retry_delay).await;
                    retry_delay = (retry_delay * 2).min(REBUILD_RETRY_MAX);
                    while let Ok(event) = queue.try_recv() {
                        discarded_through = discarded_through.max(event.seq);
                    }
                    continue;
                }
            };
            let mut recovery = tokio::time::interval(REBUILD_RETRY_INITIAL);
            recovery.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    item = queue.recv() => {
                        let Some(event) = item else { return };
                        if !current() {
                            return;
                        }
                        if event.seq > floor && let Some(retry) = self.apply_live(event, &source, current).await {
                            reason = retry;
                            continue 'rebuild;
                        }
                    }
                    _ = recovery.tick() => {
                        if let Err(error) = self.pipeline.recover_views(&source, current).await {
                            tracing::warn!(%error, "could not recover session view; rebuilding state");
                            reason = match error {
                                PipelineError::StateSource(_) => RebuildReason::RexEventGap,
                                _ => RebuildReason::PublishFailure,
                            };
                            continue 'rebuild;
                        }
                    }
                }
            }
        }
    }

    async fn catch_up(
        &self,
        queue: &mut mpsc::Receiver<RexEvent>,
        floor: u64,
        source: &RexClientStateSource<R>,
        current: impl Fn() -> bool + Copy,
    ) -> Option<RebuildReason> {
        while let Ok(event) = queue.try_recv() {
            if event.seq > floor
                && let Some(retry) = self.apply_live(event, source, current).await
            {
                return Some(retry);
            }
        }
        None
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
    async fn apply_live(
        &self,
        event: RexEvent,
        source: &RexClientStateSource<R>,
        current: impl Fn() -> bool,
    ) -> Option<RebuildReason> {
        match self.pipeline.apply_rex_event_if_current(&event, source, current).await {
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
