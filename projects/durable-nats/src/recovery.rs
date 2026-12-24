//! Resends outboxes that committed requests could not publish, without waiting
//! for new traffic on their origin.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_nats::jetstream::kv::{Operation, Store};
use tokio::sync::{watch, Notify};
use tokio::time::Instant;

use crate::clock::ServerClock;
use crate::constants::STREAM_NAME;
use crate::constants::{
    OUTBOX_RECOVERY_HANDOVER_CHECK, OUTBOX_RETRY_ATTEMPTS, OUTBOX_RETRY_BASE, OUTBOX_RETRY_MAX,
    OUTBOX_SWEEP_INTERVAL, OUTBOX_SWEEP_KEY, OUTBOX_SWEEP_LEASE,
};
use crate::debug::DebugMode;
use crate::events::{self, OperationalEvent, RecoveryPassKind};
use crate::pipeline::{flush_outbox, has_sendable, NatsIo, OutboxStatus, PipelineIo};
use crate::protocol::OutgoingTimeout;
use crate::store::{load_state_bounded, save_state_bounded, Cache, PayloadLimit, StoreError};

const TIMER_REPAIR_BATCH: usize = 64;

/// Origins whose outbox is waiting to be resent, shared by every transport of
/// one process.
#[derive(Clone, Default)]
pub struct OutboxRecovery {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    scheduled: Mutex<HashSet<String>>,
    wake: Notify,
    running: AtomicBool,
}

/// Held by the one task that resends a recovery's outboxes.
pub struct RecoveryGuard(Arc<Inner>);

impl Drop for RecoveryGuard {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::SeqCst);
    }
}

impl OutboxRecovery {
    pub fn new() -> Self {
        Self::default()
    }

    /// The recovery every transport of this process shares.
    pub fn process() -> Self {
        static PROCESS: OnceLock<OutboxRecovery> = OnceLock::new();
        PROCESS.get_or_init(Self::new).clone()
    }

    pub fn schedule(&self, origin: &str) {
        self.scheduled().insert(origin.to_owned());
        self.inner.wake.notify_one();
    }

    pub fn is_scheduled(&self, origin: &str) -> bool {
        self.scheduled().contains(origin)
    }

    /// Claims the right to resend this recovery's outboxes, or `None` when a
    /// task already does.
    pub fn begin(&self) -> Option<RecoveryGuard> {
        (!self.inner.running.swap(true, Ordering::SeqCst))
            .then(|| RecoveryGuard(Arc::clone(&self.inner)))
    }

    fn scheduled(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.inner
            .scheduled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn take_scheduled(&self) -> Vec<String> {
        self.scheduled().drain().collect()
    }

    /// Flushes every scheduled origin, backing off between failed attempts,
    /// until `ctx` signals shutdown. Gives an origin up after
    /// [`OUTBOX_RETRY_ATTEMPTS`]; the periodic sweep picks it up again.
    pub async fn run<IO: PipelineIo>(
        &self,
        io: &IO,
        clock: &ServerClock,
        debug_mode: &DebugMode,
        ctx: watch::Receiver<bool>,
    ) {
        self.run_until(io, clock, debug_mode, shutdown(ctx)).await;
    }

    /// Resends this recovery's outboxes through `io` whenever no other
    /// transport of this process does, until `ctx` signals shutdown. While
    /// `connected` reports `io` unusable, it leaves the work to a transport
    /// whose connection is.
    pub async fn supervise<IO: PipelineIo>(
        &self,
        io: &IO,
        clock: &ServerClock,
        debug_mode: &DebugMode,
        ctx: watch::Receiver<bool>,
        connected: impl Fn() -> bool,
    ) {
        loop {
            let guard = loop {
                if let Some(guard) = connected().then(|| self.begin()).flatten() {
                    break guard;
                }
                tokio::select! {
                    _ = shutdown(ctx.clone()) => return,
                    _ = tokio::time::sleep(OUTBOX_RECOVERY_HANDOVER_CHECK) => {}
                }
            };
            self.run_until(io, clock, debug_mode, async {
                tokio::select! {
                    _ = shutdown(ctx.clone()) => {}
                    _ = disconnected(&connected) => {}
                }
            })
            .await;
            drop(guard);
            if is_shut_down(&ctx) {
                return;
            }
        }
    }

    async fn run_until<IO: PipelineIo>(
        &self,
        io: &IO,
        clock: &ServerClock,
        debug_mode: &DebugMode,
        stop: impl std::future::Future<Output = ()>,
    ) {
        let mut stop = std::pin::pin!(stop);
        let mut retries: HashMap<String, Retry> = HashMap::new();
        loop {
            let now = Instant::now();
            for origin in self.take_scheduled() {
                retries.entry(origin).or_insert_with(|| Retry::first(now));
            }
            let next_due = retries.values().map(|retry| retry.due).min();
            tokio::select! {
                _ = self.inner.wake.notified() => continue,
                _ = sleep_until(next_due) => {}
                _ = &mut stop => break,
            }
            let now = Instant::now();
            let due: Vec<String> = retries
                .iter()
                .filter(|(_, retry)| retry.due <= now)
                .map(|(origin, _)| origin.clone())
                .collect();
            for origin in due {
                if debug_mode.is_active() {
                    retries.remove(&origin);
                    continue;
                }
                let mut cache = HashMap::new();
                let repaired = match io.reconcile_timers(&mut cache, &origin, clock).await {
                    Ok(repaired) => repaired,
                    Err(e) => {
                        tracing::warn!(err = %e, origin = %origin, "timer reconciliation stalled");
                        match retries.get(&origin).and_then(|r| r.next(Instant::now())) {
                            Some(next) => {
                                retries.insert(origin, next);
                            }
                            None => {
                                tracing::warn!(origin = %origin, "timer reconciliation gave up; leaving it to the sweep");
                                retries.remove(&origin);
                            }
                        }
                        continue;
                    }
                };
                if repaired {
                    // A repair can fill only one bounded batch. Retry
                    // immediately after flushing so the next batch does not
                    // wait for the periodic sweep.
                    let status = flush_outbox(io, &mut cache, &origin, clock).await;
                    schedule_timer_repair_retry(&mut retries, origin, Instant::now(), status);
                    continue;
                }
                if flush_outbox(io, &mut cache, &origin, clock).await == OutboxStatus::Empty {
                    retries.remove(&origin);
                    continue;
                }
                match retries.get(&origin).and_then(|r| r.next(Instant::now())) {
                    Some(next) => {
                        retries.insert(origin, next);
                    }
                    None => {
                        tracing::warn!(origin = %origin, "outbox recovery gave up; leaving it to the sweep");
                        retries.remove(&origin);
                    }
                }
            }
        }
        self.scheduled().extend(retries.into_keys());
    }
}

async fn shutdown(mut ctx: watch::Receiver<bool>) {
    while *ctx.borrow_and_update() {
        if ctx.changed().await.is_err() {
            return;
        }
    }
}

fn is_shut_down(ctx: &watch::Receiver<bool>) -> bool {
    !*ctx.borrow() || ctx.has_changed().is_err()
}

async fn disconnected(connected: &impl Fn() -> bool) {
    while connected() {
        tokio::time::sleep(OUTBOX_RECOVERY_HANDOVER_CHECK).await;
    }
}

async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

#[derive(Debug, Clone, Copy)]
struct Retry {
    attempt: u32,
    due: Instant,
}

impl Retry {
    fn first(now: Instant) -> Self {
        Self {
            attempt: 0,
            due: now + backoff(0),
        }
    }

    fn next(self, now: Instant) -> Option<Self> {
        let attempt = self.attempt + 1;
        (attempt < OUTBOX_RETRY_ATTEMPTS).then(|| Self {
            attempt,
            due: now + backoff(attempt),
        })
    }
}

fn backoff(attempt: u32) -> Duration {
    OUTBOX_RETRY_BASE
        .saturating_mul(1u32 << attempt.min(16))
        .min(OUTBOX_RETRY_MAX)
}

fn schedule_timer_repair_retry(
    retries: &mut HashMap<String, Retry>,
    origin: String,
    now: Instant,
    status: OutboxStatus,
) {
    if status == OutboxStatus::Empty {
        retries.insert(origin, Retry::first(now));
        return;
    }

    match retries.get(&origin).and_then(|retry| retry.next(now)) {
        Some(next) => {
            retries.insert(origin, next);
        }
        None => {
            tracing::warn!(origin = %origin, "timer repair outbox flush gave up; leaving it to the sweep");
            retries.remove(&origin);
        }
    }
}

/// When the server holding the cluster's outbox sweep gives it up, in
/// milliseconds on the shared [`ServerClock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SweepLease {
    expires_at: i64,
}

impl SweepLease {
    fn from(now: i64) -> Self {
        let length = i64::try_from(OUTBOX_SWEEP_LEASE.as_millis()).unwrap_or(i64::MAX);
        Self {
            expires_at: now.saturating_add(length),
        }
    }

    fn decode(value: &[u8]) -> Option<Self> {
        let expires_at = std::str::from_utf8(value).ok()?.parse().ok()?;
        Some(Self { expires_at })
    }

    fn encode(self) -> bytes::Bytes {
        self.expires_at.to_string().into()
    }

    fn is_held_at(self, now: i64) -> bool {
        now < self.expires_at
    }
}

/// Claims the cluster's next outbox sweep for [`OUTBOX_SWEEP_LEASE`], so the
/// servers sharing a bucket scan it once per interval between them. False
/// when another server's claim is still live or won the race for this one.
pub async fn claim_sweep(kv: &Store, clock: &ServerClock) -> bool {
    let now = clock.now();
    let claim = SweepLease::from(now).encode();
    let claimed = match kv.entry(OUTBOX_SWEEP_KEY).await {
        Ok(None) => kv
            .create(OUTBOX_SWEEP_KEY, claim)
            .await
            .map_err(|e| e.to_string()),
        Ok(Some(entry)) => {
            let live = !matches!(entry.operation, Operation::Delete | Operation::Purge)
                && SweepLease::decode(&entry.value).is_some_and(|lease| lease.is_held_at(now));
            if live {
                return false;
            }
            kv.update(OUTBOX_SWEEP_KEY, claim, entry.revision)
                .await
                .map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    };
    match claimed {
        Ok(_) => true,
        Err(e) => {
            tracing::debug!(err = %e, "outbox sweep left to another server");
            false
        }
    }
}

/// Origins holding outbox entries a request could claim now. Reads every
/// origin's state, so callers keep it off any hot path.
pub async fn origins_with_sendable_outbox(kv: &Store, clock: &ServerClock) -> Vec<String> {
    matching_origins(kv, |state| has_sendable(state, clock.now())).await
}

async fn matching_origins(
    kv: &Store,
    matches: impl Fn(&crate::store::OriginState) -> bool,
) -> Vec<String> {
    let mut origins = Vec::new();
    if let Err(error) = crate::inventory::scan(kv, |state| {
        if matches(state) {
            origins.push(state.origin.clone());
        }
    })
    .await
    {
        tracing::error!(%error, "incomplete origin scan");
    }
    origins
}

fn has_timer_candidates(state: &crate::store::OriginState) -> bool {
    state.timeouts.is_empty()
        && !matches!(
            &state.timeout_namespace,
            crate::timer_migration::TimeoutNamespace::Legacy { .. }
        )
        && !crate::schedules::has_pending_catch_up(state)
        && (!state.schedules.is_empty()
            || state.promises.values().any(|promise| promise.is_pending()))
        && !expected_timer_outbox(state).is_empty()
}

/// Reconciles scoped timer registrations after an outbox was cleared. A
/// registration is rebuilt only when the retained workflow stream has no
/// matching record for its subject. Any direct-read error or mismatched record
/// fails closed and leaves the origin for a later operator-guided repair.
pub async fn reconcile_missing_timers(
    io: &NatsIo<'_>,
    cache: &mut Cache,
    origin: &str,
    clock: &ServerClock,
) -> Result<bool, StoreError> {
    let started = std::time::Instant::now();
    events::emit(OperationalEvent::RecoveryPassStarted {
        kind: RecoveryPassKind::TimerReconciliation,
    });
    let mut items_examined = 0;
    let mut items_repaired = 0;
    let result = reconcile_missing_timers_inner(
        io,
        cache,
        origin,
        clock,
        &mut items_examined,
        &mut items_repaired,
    )
    .await;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    events::emit(OperationalEvent::RecoveryPassFinished {
        kind: RecoveryPassKind::TimerReconciliation,
        items_examined,
        items_repaired,
        duration_ms,
    });
    result
}

async fn reconcile_missing_timers_inner(
    io: &NatsIo<'_>,
    cache: &mut Cache,
    origin: &str,
    _clock: &ServerClock,
    items_examined: &mut u64,
    items_repaired: &mut u64,
) -> Result<bool, StoreError> {
    cache.remove(origin);
    load_state_bounded(
        io.kv,
        cache,
        origin,
        PayloadLimit::from_max_payload(io.nc.server_info().max_payload),
    )
    .await?;
    let entry = cache
        .get(origin)
        .ok_or_else(|| StoreError::Kv("state missing from cache after timer load".to_owned()))?;
    let revision = entry.revision;
    let state = entry.state.clone();
    if !state.timeouts.is_empty()
        || matches!(
            &state.timeout_namespace,
            crate::timer_migration::TimeoutNamespace::Legacy { .. }
        )
        || crate::schedules::has_pending_catch_up(&state)
    {
        return Ok(false);
    }
    let expected = expected_timer_outbox(&state);
    if expected.is_empty() {
        return Ok(false);
    }
    *items_examined = u64::try_from(expected.len()).unwrap_or(u64::MAX);
    let stream = io
        .js
        .get_stream(STREAM_NAME)
        .await
        .map_err(|e| StoreError::Kv(format!("timer reconciliation stream: {e}")))?;
    let mut missing = Vec::new();
    for timer in expected {
        match stream
            .direct_get_last_for_subject(timer.subject.clone())
            .await
        {
            Ok(message) if timer_matches(&timer, &message) => {}
            Ok(_) => {
                return Err(StoreError::Kv(format!(
                    "timer registration mismatch for {}",
                    timer.subject
                )))
            }
            Err(error)
                if error.kind() == async_nats::jetstream::stream::DirectGetErrorKind::NotFound =>
            {
                // Check the full set for mismatches before publishing any repair.
                // A later pass skips restored subjects and advances to the next batch.
                if missing.len() < TIMER_REPAIR_BATCH {
                    missing.push(timer);
                }
            }
            Err(error) => {
                return Err(StoreError::Kv(format!(
                    "timer reconciliation direct read for {}: {error}",
                    timer.subject
                )))
            }
        }
    }
    if missing.is_empty() {
        return Ok(false);
    }
    let missing_count = u64::try_from(missing.len()).unwrap_or(u64::MAX);

    let mut repaired = state;
    for timer in missing {
        crate::tasks::upsert_timeout(&mut repaired, timer);
    }
    save_state_bounded(
        io.kv,
        cache,
        origin,
        &repaired,
        revision,
        PayloadLimit::from_max_payload(io.nc.server_info().max_payload),
    )
    .await
    .map(|_| {
        *items_repaired = missing_count;
        true
    })
}

fn expected_timer_outbox(state: &crate::store::OriginState) -> Vec<OutgoingTimeout> {
    let mut projected = state.clone();
    projected.timeouts.clear();
    for (id, promise) in &state.promises {
        if promise.is_pending() {
            crate::promises::append_promise_timeout(&mut projected, id);
        }
    }
    for (id, task) in &state.tasks {
        if matches!(task.state.as_str(), "pending" | "acquired")
            && task.timeout_at.is_some()
            && state.promises.get(id).is_some_and(|p| p.is_pending())
        {
            let kind = if task.state == "acquired" {
                crate::protocol::TASK_TIMEOUT_TYPE_LEASE
            } else {
                crate::protocol::TASK_TIMEOUT_TYPE_RETRY
            };
            crate::tasks::append_task_timeout(&mut projected, id, kind);
        }
    }
    for id in state.schedules.keys() {
        crate::schedules::append_schedule_timeout(&mut projected, id);
    }
    projected
        .timeouts
        .into_iter()
        .filter(|timer| timer.op == "publish")
        .collect()
}

fn timer_matches(
    expected: &OutgoingTimeout,
    message: &async_nats::jetstream::message::StreamMessage,
) -> bool {
    message.subject.as_str() == expected.subject
        && message
            .headers
            .get_last("Nats-Schedule-Target")
            .is_some_and(|value| value.as_str() == expected.target)
        && message
            .headers
            .get_last("Nats-Schedule")
            .is_some_and(|value| !value.as_str().is_empty())
        && expected.message.as_ref().is_some_and(|body| {
            let Ok(mut expected) = serde_json::from_str::<serde_json::Value>(body.get()) else {
                return false;
            };
            let Ok(mut actual) = serde_json::from_slice::<serde_json::Value>(&message.payload)
            else {
                return false;
            };
            for value in [&mut expected, &mut actual] {
                if let Some(head) = value.get_mut("head").and_then(|head| head.as_object_mut()) {
                    head.remove("corrId");
                }
            }
            expected == actual
        })
}

/// Offers this transport to the process's outbox recovery and runs its share
/// of the periodic sweep, until `ctx` signals shutdown. One transport of the
/// process resends at a time; another takes over when it stops or loses its
/// connection.
pub fn start(
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: Store,
    debug_mode: DebugMode,
    ctx: watch::Receiver<bool>,
) {
    let recovery = OutboxRecovery::process();
    let clock = ServerClock::process();
    tokio::spawn(sweep(
        recovery.clone(),
        kv.clone(),
        clock.clone(),
        debug_mode.clone(),
        ctx.clone(),
    ));
    tokio::spawn(async move {
        let io = NatsIo {
            nc: &nc,
            js: &js,
            kv: &kv,
        };
        let connected = || nc.connection_state() == async_nats::connection::State::Connected;
        recovery
            .supervise(&io, &clock, &debug_mode, ctx, connected)
            .await;
    });
}

async fn sweep(
    recovery: OutboxRecovery,
    kv: Store,
    clock: ServerClock,
    debug_mode: DebugMode,
    mut ctx: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval_at(
        Instant::now() + OUTBOX_SWEEP_INTERVAL,
        OUTBOX_SWEEP_INTERVAL,
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if debug_mode.is_active() || !claim_sweep(&kv, &clock).await {
                    continue;
                }
                let scan = crate::inventory::scan(&kv, |state| {
                    if has_sendable(state, clock.now()) || has_timer_candidates(state) {
                        recovery.schedule(&state.origin);
                    }
                });
                tokio::select! {
                    _ = shutdown(ctx.clone()) => return,
                    result = scan => if let Err(error) = result {
                        tracing::error!(%error, "incomplete recovery scan");
                    }
                }
            }
            changed = ctx.changed() => {
                if changed.is_err() || !*ctx.borrow() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_its_ceiling() {
        assert_eq!(backoff(0), OUTBOX_RETRY_BASE);
        assert_eq!(backoff(1), OUTBOX_RETRY_BASE * 2);
        assert_eq!(backoff(30), OUTBOX_RETRY_MAX);
    }

    #[test]
    fn retries_stop_after_the_attempt_budget() {
        let now = Instant::now();
        let mut retry = Retry::first(now);
        let mut attempts = 1;
        while let Some(next) = retry.next(now) {
            retry = next;
            attempts += 1;
        }
        assert_eq!(attempts, OUTBOX_RETRY_ATTEMPTS);
    }

    #[test]
    fn a_stalled_timer_repair_flush_uses_backoff() {
        let now = Instant::now();
        let origin = "timer-repair".to_owned();
        let mut retries = HashMap::from([(origin.clone(), Retry::first(now))]);

        schedule_timer_repair_retry(&mut retries, origin.clone(), now, OutboxStatus::Stalled);

        let retry = retries.get(&origin).unwrap();
        assert_eq!(retry.attempt, 1);
        assert_eq!(retry.due, now + OUTBOX_RETRY_BASE * 2);
    }

    #[test]
    fn a_sweep_claim_holds_until_its_lease_runs_out() {
        let lease = SweepLease::decode(&SweepLease::from(1_000).encode()).unwrap();
        let length = i64::try_from(OUTBOX_SWEEP_LEASE.as_millis()).unwrap();
        assert!(lease.is_held_at(1_000 + length - 1));
        assert!(!lease.is_held_at(1_000 + length));
    }
}
