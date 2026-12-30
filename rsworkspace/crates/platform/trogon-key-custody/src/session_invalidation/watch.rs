use std::sync::atomic::{AtomicU64, Ordering};

use async_nats::jetstream::{
    self, kv,
    stream::{LastRawMessageError, LastRawMessageErrorKind},
};
use futures::StreamExt as _;
use nkeys::{KeyPair, KeyPairType};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use trogon_nats::{
    NatsToken,
    jetstream::{NativeKvKey, NativeKvScope},
};
use trogon_sealing::{SeriesId, StoreName};

use super::constants::{
    HEALTH_PROBE_INTERVAL, MINIMUM_REPLICAS, SEALING_KEY_INVALIDATIONS_BUCKET, SESSION_EVENTS_STREAM,
};
use super::profile::{InvalidationProfile, ProfileError};
use super::state::{
    SessionInvalidationDenied, SessionInvalidationReady, SessionInvalidationUnhealthy, SessionInvalidationWatchState,
};

/// Failure while binding or running a Session invalidation watch.
#[derive(Debug, thiserror::Error)]
pub enum SessionInvalidationWatchError {
    #[error("only a checksummed account NKey series for the bound stream is supported")]
    Series,
    #[error("the sealing key invalidation stream does not meet its protected KV profile")]
    Configuration,
    #[error("the sealing key invalidation stream incarnation changed")]
    StreamChanged,
    #[error("the sealing key invalidation stream could not be inspected")]
    Stream(#[source] jetstream::context::GetStreamError),
    #[error("the sealing key invalidation bucket could not be opened")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the sealing key invalidation leader last-key could not be read")]
    LastKey(#[source] LastRawMessageError),
    #[error("the sealing key invalidation watch could not be opened")]
    Watch(#[source] kv::WatchError),
}

impl From<ProfileError> for SessionInvalidationWatchError {
    fn from(error: ProfileError) -> Self {
        match error {
            ProfileError::Configuration => Self::Configuration,
            ProfileError::StreamChanged => Self::StreamChanged,
            ProfileError::Stream(error) => Self::Stream(error),
        }
    }
}

/// Series-bound receiver that refuses authorization when the watch sender drops
/// or when a health generation change proves an Unhealthy transition was missed.
#[derive(Clone, Debug)]
pub struct SessionInvalidationReceiver {
    series: SeriesId,
    inner: watch::Receiver<SessionInvalidationWatchState>,
}

impl SessionInvalidationReceiver {
    pub(crate) fn new(series: SeriesId, inner: watch::Receiver<SessionInvalidationWatchState>) -> Self {
        Self { series, inner }
    }

    pub fn series(&self) -> &SeriesId {
        &self.series
    }

    /// Latest snapshot. Channel closure is Unhealthy(WatchLost).
    pub fn state(&self) -> Result<SessionInvalidationWatchState, SessionInvalidationDenied> {
        if self.inner.has_changed().is_err() {
            return Err(SessionInvalidationDenied::Unhealthy(
                SessionInvalidationUnhealthy::WatchLost,
            ));
        }
        Ok(*self.inner.borrow())
    }

    /// Denies until Ready. Callers retain [`SessionInvalidationReady::health_generation`]
    /// and re-check with [`Self::authority_changed`].
    pub fn require_ready(&self) -> Result<SessionInvalidationReady, SessionInvalidationDenied> {
        self.state()?.require_ready()
    }

    /// True when the sender closed or `health_generation` moved since `generation`.
    ///
    /// A quick Unhealthy→Ready resume can coalesce away the Unhealthy snapshot; the
    /// raised generation still forces withdrawal of grants issued under the prior one.
    pub fn authority_changed(&self, generation: u64) -> bool {
        self.inner.has_changed().is_err() || self.inner.borrow().health_generation() != generation
    }

    /// Waits for the next published state. Closed sender yields WatchLost.
    pub async fn changed(&mut self) -> Result<(), SessionInvalidationDenied> {
        self.inner
            .changed()
            .await
            .map_err(|_| SessionInvalidationDenied::Unhealthy(SessionInvalidationUnhealthy::WatchLost))
    }

    pub fn borrow_and_update(&mut self) -> Result<SessionInvalidationWatchState, SessionInvalidationDenied> {
        if self.inner.has_changed().is_err() {
            return Err(SessionInvalidationDenied::Unhealthy(
                SessionInvalidationUnhealthy::WatchLost,
            ));
        }
        Ok(*self.inner.borrow_and_update())
    }
}

/// Blocks `open_resume` after the replacement subscription is live and before the
/// exact leader last-key read so tests can publish a missed same-key update.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
pub struct ResumeProbe {
    entered: std::sync::Arc<std::sync::atomic::AtomicBool>,
    entered_signal: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<std::sync::atomic::AtomicBool>,
    release_signal: std::sync::Arc<tokio::sync::Notify>,
}

#[cfg(any(test, feature = "test-support"))]
impl ResumeProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn wait_entered(&self) {
        loop {
            if self.entered.load(Ordering::Acquire) {
                return;
            }
            self.entered_signal.notified().await;
        }
    }

    pub fn release(&self) {
        self.release.store(true, Ordering::Release);
        self.release_signal.notify_one();
    }

    async fn wait_release(&self) {
        loop {
            if self.release.swap(false, Ordering::AcqRel) {
                return;
            }
            self.release_signal.notified().await;
        }
    }

    fn mark_entered(&self) {
        self.entered.store(true, Ordering::Release);
        self.entered_signal.notify_one();
    }
}

/// Bound watch over one tenant `SESSION_EVENTS` series in `SEALING_KEY_INVALIDATIONS`.
///
/// Secrets service and holders subscribe to [`Self::subscribe`] for ready/unhealthy
/// transitions and watermark changes that drive grant withdrawal. The watch never
/// creates the bucket and keeps all mutable state on this instance.
pub struct SessionInvalidationWatch {
    context: jetstream::Context,
    store: kv::Store,
    scope: NativeKvScope,
    kv_key: NativeKvKey,
    profile: InvalidationProfile,
    series: SeriesId,
    key: String,
    states: watch::Sender<SessionInvalidationWatchState>,
    health_generation: AtomicU64,
    #[cfg(any(test, feature = "test-support"))]
    resume_probe: Option<ResumeProbe>,
}

enum Terminal {
    Done,
    Err(SessionInvalidationWatchError),
}

impl SessionInvalidationWatch {
    /// Opens an existing protected bucket for one Session series. Provisioning owns creation.
    ///
    /// Production requires at least three replicas.
    pub async fn bind(context: jetstream::Context, series: SeriesId) -> Result<Self, SessionInvalidationWatchError> {
        Self::open(context, series, SESSION_EVENTS_STREAM, MINIMUM_REPLICAS).await
    }

    /// Test/support binding that may lower the replica floor against a single-node JetStream.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_with_replicas(
        context: jetstream::Context,
        series: SeriesId,
        replicas: usize,
    ) -> Result<Self, SessionInvalidationWatchError> {
        if replicas < 1 {
            return Err(SessionInvalidationWatchError::Configuration);
        }
        Self::open(context, series, SESSION_EVENTS_STREAM, replicas).await
    }

    /// Opens an existing protected bucket for one series whose store token is `expected_stream`.
    ///
    /// Public Session constructors stay `SESSION_EVENTS`-only; journal invalidation uses this
    /// privately with a boot-pinned provider journal stream name.
    pub(crate) async fn bind_for_stream(
        context: jetstream::Context,
        series: SeriesId,
        expected_stream: &'static str,
    ) -> Result<Self, SessionInvalidationWatchError> {
        Self::open(context, series, expected_stream, MINIMUM_REPLICAS).await
    }

    /// Test/support binding for a non-Session stream against a single-node JetStream.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) async fn bind_for_stream_with_replicas(
        context: jetstream::Context,
        series: SeriesId,
        expected_stream: &'static str,
        replicas: usize,
    ) -> Result<Self, SessionInvalidationWatchError> {
        if replicas < 1 {
            return Err(SessionInvalidationWatchError::Configuration);
        }
        Self::open(context, series, expected_stream, replicas).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_resume_probe(mut self, probe: ResumeProbe) -> Self {
        self.resume_probe = Some(probe);
        self
    }

    async fn open(
        context: jetstream::Context,
        series: SeriesId,
        expected_stream: &str,
        replicas: usize,
    ) -> Result<Self, SessionInvalidationWatchError> {
        #[cfg(not(any(test, feature = "test-support")))]
        if replicas < MINIMUM_REPLICAS {
            return Err(SessionInvalidationWatchError::Configuration);
        }

        let key = series_key(&series, expected_stream)?;
        let kv_key = NativeKvKey::new(key.as_str()).map_err(|_| SessionInvalidationWatchError::Configuration)?;
        let bucket = NatsToken::new(SEALING_KEY_INVALIDATIONS_BUCKET)
            .map_err(|_| SessionInvalidationWatchError::Configuration)?;
        let scope = NativeKvScope::new(bucket).map_err(|_| SessionInvalidationWatchError::Configuration)?;
        let profile = InvalidationProfile::bind(&context, &scope, replicas).await?;
        let store = context
            .get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET)
            .await
            .map_err(SessionInvalidationWatchError::Bucket)?;
        let (states, _) = watch::channel(SessionInvalidationWatchState::default());
        Ok(Self {
            context,
            store,
            scope,
            kv_key,
            profile,
            series,
            key,
            states,
            health_generation: AtomicU64::new(0),
            #[cfg(any(test, feature = "test-support"))]
            resume_probe: None,
        })
    }

    pub fn series(&self) -> &SeriesId {
        &self.series
    }

    /// Latest typed state. Prefer [`SessionInvalidationReceiver::require_ready`] for grants.
    pub fn state(&self) -> SessionInvalidationWatchState {
        *self.states.borrow()
    }

    /// Series-bound change notifications for issuer grant withdrawal and holder fence updates.
    pub fn subscribe(&self) -> SessionInvalidationReceiver {
        SessionInvalidationReceiver::new(self.series.clone(), self.states.subscribe())
    }

    /// Runs catch-up, live watch, and same-process resume until `shutdown` cancels.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), SessionInvalidationWatchError> {
        // Establish the watch before any leader read so catch-up cannot race ahead of the subscription.
        let mut watch = self
            .store
            .watch_with_history(self.key.as_str())
            .await
            .map_err(SessionInvalidationWatchError::Watch)?;

        let mut applied = 0_u64;
        let boundary = match self.inspect_boundary(applied).await {
            Ok(boundary) => boundary,
            Err(Terminal::Done) => return Ok(()),
            Err(Terminal::Err(error)) => return Err(error),
        };
        self.publish(SessionInvalidationWatchState::catching_up(
            boundary,
            applied,
            self.health_generation(),
        ));

        // Exact-key leader read (non-direct stream get) after the subscription is live.
        // Highest per-series revision is enough for monotone evictions; undecodable values still count.
        // Subscribe-before-leader means retained history is covered without a timed drain.
        match self.leader_last_revision().await {
            Ok(Some(revision)) => {
                applied = apply_revision(applied, revision);
                self.publish(SessionInvalidationWatchState::catching_up(
                    boundary,
                    applied,
                    self.health_generation(),
                ));
            }
            Ok(None) => {}
            Err(error) => return Err(error),
        }

        self.profile.inspect(&self.context, &self.scope).await?;
        if shutdown.is_cancelled() {
            return Ok(());
        }
        self.publish(SessionInvalidationWatchState::ready(
            boundary,
            applied,
            self.health_generation(),
        ));

        loop {
            match self.drive_live(&mut watch, boundary, &mut applied, &shutdown).await {
                Ok(LiveOutcome::Resume) => match self.open_resume(boundary, &mut applied, &shutdown).await {
                    Ok(Some(next_watch)) => watch = next_watch,
                    Ok(None) => return Ok(()),
                    Err(error) => return Err(error),
                },
                Ok(LiveOutcome::Done) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    async fn drive_live(
        &self,
        watch: &mut kv::Watch,
        boundary: u64,
        applied: &mut u64,
        shutdown: &CancellationToken,
    ) -> Result<LiveOutcome, SessionInvalidationWatchError> {
        // Keep receiving invalidations while the stream health request is in flight.
        let probe = async {
            let mut health = tokio::time::interval_at(
                tokio::time::Instant::now() + HEALTH_PROBE_INTERVAL,
                HEALTH_PROBE_INTERVAL,
            );
            health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                health.tick().await;
                if let Err(error) = self.profile.inspect(&self.context, &self.scope).await {
                    break error;
                }
            }
        };
        tokio::pin!(probe);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    self.mark_unhealthy(SessionInvalidationUnhealthy::WatchLost, boundary, *applied);
                    return Ok(LiveOutcome::Done);
                }
                error = &mut probe => {
                    let (reason, outcome) = match error {
                        ProfileError::StreamChanged => (SessionInvalidationUnhealthy::StreamChanged, LiveOutcome::Done),
                        ProfileError::Configuration => (SessionInvalidationUnhealthy::Configuration, LiveOutcome::Done),
                        ProfileError::Stream(_) => (SessionInvalidationUnhealthy::ConnectionLost, LiveOutcome::Resume),
                    };
                    self.mark_unhealthy(reason, boundary, *applied);
                    return Ok(outcome);
                }
                next = watch.next() => {
                    match next {
                        Some(Ok(entry)) => {
                            *applied = self.apply_live(boundary, *applied, entry);
                        }
                        Some(Err(_)) => {
                            self.mark_unhealthy(SessionInvalidationUnhealthy::WatchLost, boundary, *applied);
                            return Ok(LiveOutcome::Resume);
                        }
                        None => {
                            self.mark_unhealthy(SessionInvalidationUnhealthy::ConnectionLost, boundary, *applied);
                            return Ok(LiveOutcome::Resume);
                        }
                    }
                }
            }
        }
    }

    async fn open_resume(
        &self,
        boundary: u64,
        applied: &mut u64,
        shutdown: &CancellationToken,
    ) -> Result<Option<kv::Watch>, SessionInvalidationWatchError> {
        if shutdown.is_cancelled() {
            return Ok(None);
        }
        // Same-leader catch-up: incarnation must still match. The fixed catch-up
        // boundary never rises. Global sequence advances from unrelated series are
        // not a per-series history gap.
        match self.inspect_boundary(*applied).await {
            Ok(_) => {}
            Err(Terminal::Done) => return Ok(None),
            Err(Terminal::Err(error)) => return Err(error),
        }

        let resume_from = applied.saturating_add(1);
        let watch = match self.store.watch_from_revision(self.key.as_str(), resume_from).await {
            Ok(watch) => watch,
            Err(_) => {
                self.mark_unhealthy(SessionInvalidationUnhealthy::WatchLost, boundary, *applied);
                return Ok(None);
            }
        };

        #[cfg(any(test, feature = "test-support"))]
        if let Some(probe) = &self.resume_probe {
            probe.mark_entered();
            tokio::select! {
                () = shutdown.cancelled() => return Ok(None),
                () = probe.wait_release() => {}
            }
            if shutdown.is_cancelled() {
                return Ok(None);
            }
        }

        // Stay unavailable until the exact leader last-key accounts for retained
        // events published during the outage. Idle resume needs no new watch event.
        match self.leader_last_revision().await {
            Ok(Some(revision)) => {
                *applied = apply_revision(*applied, revision);
            }
            Ok(None) => {}
            Err(_) => {
                self.mark_unhealthy(SessionInvalidationUnhealthy::ConnectionLost, boundary, *applied);
                return Ok(None);
            }
        }

        self.profile.inspect(&self.context, &self.scope).await?;
        if shutdown.is_cancelled() {
            return Ok(None);
        }
        self.publish(SessionInvalidationWatchState::ready(
            boundary,
            *applied,
            self.health_generation(),
        ));
        Ok(Some(watch))
    }

    /// Advances the per-series watermark before any health roundtrip so an incoming
    /// invalidation cannot sit behind a network inspect.
    fn apply_live(&self, boundary: u64, applied: u64, entry: kv::Entry) -> u64 {
        // Put/Delete/Purge and undecodable bodies all raise the per-series watermark.
        let next = apply_revision(applied, entry.revision);
        self.publish(SessionInvalidationWatchState::ready(
            boundary,
            next,
            self.health_generation(),
        ));
        next
    }

    /// Non-direct stream last-by-subject read against the KV stream leader.
    ///
    /// `kv::Store::entry` may use `allow_direct` and answer from a follower; this
    /// path always asks the stream leader for the exact series key.
    async fn leader_last_revision(&self) -> Result<Option<u64>, SessionInvalidationWatchError> {
        let subject = self.scope.subject(&self.kv_key);
        match self
            .store
            .stream
            .get_last_raw_message_by_subject(subject.as_str())
            .await
        {
            Ok(message) => Ok(Some(message.sequence)),
            Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
            Err(error) => Err(SessionInvalidationWatchError::LastKey(error)),
        }
    }

    async fn inspect_boundary(&self, applied: u64) -> Result<u64, Terminal> {
        match self.profile.inspect(&self.context, &self.scope).await {
            Ok(boundary) => Ok(boundary),
            Err(ProfileError::StreamChanged) => {
                self.mark_unhealthy(SessionInvalidationUnhealthy::StreamChanged, 0, applied);
                Err(Terminal::Done)
            }
            Err(ProfileError::Configuration) => {
                self.mark_unhealthy(SessionInvalidationUnhealthy::Configuration, 0, applied);
                Err(Terminal::Done)
            }
            Err(error) => Err(Terminal::Err(error.into())),
        }
    }

    fn mark_unhealthy(&self, reason: SessionInvalidationUnhealthy, boundary: u64, applied: u64) {
        let generation = self.health_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.publish(SessionInvalidationWatchState::unhealthy(
            reason, boundary, applied, generation,
        ));
    }

    fn health_generation(&self) -> u64 {
        self.health_generation.load(Ordering::Acquire)
    }

    fn publish(&self, state: SessionInvalidationWatchState) {
        self.states.send_replace(state);
    }
}

enum LiveOutcome {
    Resume,
    Done,
}

pub(crate) fn series_key(series: &SeriesId, expected_stream: &str) -> Result<String, SessionInvalidationWatchError> {
    if !matches!(series.store(), StoreName::Stream(stream) if stream.as_str() == expected_stream) {
        return Err(SessionInvalidationWatchError::Series);
    }
    if !KeyPair::from_public_key(series.tenant().as_str()).is_ok_and(|key| key.key_pair_type() == KeyPairType::Account)
    {
        return Err(SessionInvalidationWatchError::Series);
    }
    Ok(series.to_string())
}

fn apply_revision(applied: u64, revision: u64) -> u64 {
    applied.max(revision)
}

#[cfg(test)]
mod unit_tests;
