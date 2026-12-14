//! One shared notion of "now" for outbox leases, taken from NATS server time.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

const OFFSET_WINDOW: usize = 32;

/// How often the background task re-probes the server clock.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(30);

/// Deliveries older than this stop counting, so a backward step of the server
/// clock stops inflating the estimate once the samples taken before it expire.
const DELIVERY_MAX_AGE_MS: i64 = 2 * PROBE_INTERVAL.as_millis() as i64;

/// Wall time passing this much faster than monotonic time between two reads
/// means the monotonic clock stood still while the machine slept.
const SUSPEND_GAP_MS: i64 = 1_000;

type WallSource = Arc<dyn Fn() -> i64 + Send + Sync>;
type MonotonicSource = Arc<dyn Fn() -> MonotonicMillis + Send + Sync>;

/// A local clock reading that only moves forward, in milliseconds from an
/// arbitrary origin. Steps of the wall clock never move it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonotonicMillis(pub i64);

impl MonotonicMillis {
    pub fn now() -> Self {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        let elapsed = ORIGIN.get_or_init(Instant::now).elapsed();
        Self(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
    }

    fn midpoint(self, later: Self) -> Self {
        Self(self.0 + (later.0 - self.0) / 2)
    }
}

/// Where a [`ServerClock`] reads local time: the wall clock in epoch
/// milliseconds, used until the first sample arrives, and a monotonic clock
/// that every sample is measured against.
#[derive(Clone)]
pub struct LocalSources {
    wall: WallSource,
    monotonic: MonotonicSource,
}

impl LocalSources {
    pub fn new(
        wall: impl Fn() -> i64 + Send + Sync + 'static,
        monotonic: impl Fn() -> MonotonicMillis + Send + Sync + 'static,
    ) -> Self {
        Self {
            wall: Arc::new(wall),
            monotonic: Arc::new(monotonic),
        }
    }

    pub fn system() -> Self {
        Self::new(
            || chrono::Utc::now().timestamp_millis(),
            MonotonicMillis::now,
        )
    }
}

/// How far the NATS server clock runs ahead of this process's monotonic clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ClockOffset(i64);

impl ClockOffset {
    fn between(server_millis: i64, local: MonotonicMillis) -> Self {
        Self(server_millis - local.0)
    }

    fn applied_to(self, local: MonotonicMillis) -> i64 {
        local.0 + self.0
    }
}

/// A server timestamp together with the local times bracketing the round trip
/// that fetched it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockProbe {
    pub sent: MonotonicMillis,
    pub received: MonotonicMillis,
    pub server_millis: i64,
}

impl ClockProbe {
    pub fn local_midpoint(&self) -> MonotonicMillis {
        self.sent.midpoint(self.received)
    }
}

/// How many times this clock has seen the machine wake from sleep. A probe
/// whose round trip saw it change measured across the pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WakeCount(u64);

/// The wall and monotonic clocks read together.
#[derive(Debug, Clone, Copy)]
struct LocalReading {
    wall: i64,
    monotonic: MonotonicMillis,
}

impl LocalReading {
    /// Wall time that passed since `earlier` without the monotonic clock seeing it.
    fn unseen_since(&self, earlier: &Self) -> i64 {
        (self.wall - earlier.wall) - (self.monotonic.0 - earlier.monotonic.0)
    }
}

#[derive(Debug, Clone, Copy)]
struct Delivery {
    received: MonotonicMillis,
    offset: ClockOffset,
}

impl Delivery {
    fn is_fresh_at(&self, now: MonotonicMillis) -> bool {
        now.0 - self.received.0 <= DELIVERY_MAX_AGE_MS
    }
}

#[derive(Debug, Default)]
struct Samples {
    probe: Option<ClockOffset>,
    deliveries: VecDeque<Delivery>,
    last_read: Option<LocalReading>,
    measured_since: Option<MonotonicMillis>,
    wakes: WakeCount,
}

impl Samples {
    /// Forgets every offset when the monotonic clock paused since the last
    /// read. Returns whether it did.
    fn detect_suspend(&mut self, reading: LocalReading) -> bool {
        let suspended = self
            .last_read
            .is_some_and(|last| reading.unseen_since(&last) > SUSPEND_GAP_MS);
        self.last_read = Some(reading);
        if suspended {
            self.probe = None;
            self.deliveries.clear();
            self.measured_since = Some(reading.monotonic);
            self.wakes.0 += 1;
        }
        suspended
    }

    fn measured_after_suspend(&self, local: MonotonicMillis) -> bool {
        self.measured_since.is_none_or(|since| local >= since)
    }

    fn record_probe(&mut self, probe: ClockProbe) {
        if self.measured_after_suspend(probe.sent) {
            let offset = ClockOffset::between(probe.server_millis, probe.local_midpoint());
            self.probe = Some(offset);
        }
    }

    fn record_delivery(&mut self, offset: ClockOffset, received: MonotonicMillis) {
        if !self.measured_after_suspend(received) {
            return;
        }
        self.deliveries.retain(|d| d.is_fresh_at(received));
        if self.deliveries.len() == OFFSET_WINDOW {
            self.deliveries.pop_front();
        }
        self.deliveries.push_back(Delivery { received, offset });
    }

    fn estimate_at(&self, now: MonotonicMillis) -> Option<ClockOffset> {
        self.deliveries
            .iter()
            .filter(|d| d.is_fresh_at(now))
            .map(|d| d.offset)
            .chain(self.probe)
            .max()
    }
}

/// Estimate of the NATS server clock, in epoch milliseconds.
///
/// Every first delivery carries the time the server stamped on the request.
/// Receiving it later than it was stamped can only make the measured offset
/// too small, so the largest offset among recent deliveries and the latest
/// probe is the least delayed one and the best estimate. The probe is kept
/// apart from the delivery window so a backlog of late deliveries cannot push
/// it out. Deliveries expire after [`DELIVERY_MAX_AGE_MS`], so once a later
/// probe lands, a backward step of the server clock is followed within that
/// age. Offsets are measured against a monotonic clock, so stepping the local
/// wall clock leaves the estimate where it was. The monotonic clock stops while
/// the machine sleeps; when the wall clock shows it did, every offset is
/// dropped, the clock falls back to wall time and asks for an early probe.
/// Servers that each follow the NATS clock agree on whether a lease is live
/// whatever their own clocks say.
#[derive(Clone)]
pub struct ServerClock {
    local: LocalSources,
    samples: Arc<Mutex<Samples>>,
    syncing: Arc<AtomicBool>,
    resync: Arc<Notify>,
}

/// Held by the one task that probes a clock; dropping it lets another start.
pub struct SyncGuard(Arc<AtomicBool>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl ServerClock {
    pub fn new() -> Self {
        Self::with_sources(LocalSources::system())
    }

    /// The clock every transport of this process shares.
    pub fn process() -> Self {
        static PROCESS: OnceLock<ServerClock> = OnceLock::new();
        PROCESS.get_or_init(Self::new).clone()
    }

    /// A clock whose wall and monotonic readings both come from `local`.
    pub fn with_local_source(local: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        let local = Arc::new(local);
        let monotonic = Arc::clone(&local);
        Self::with_sources(LocalSources::new(
            move || local(),
            move || MonotonicMillis(monotonic()),
        ))
    }

    pub fn with_sources(local: LocalSources) -> Self {
        Self {
            local,
            samples: Arc::new(Mutex::new(Samples::default())),
            syncing: Arc::new(AtomicBool::new(false)),
            resync: Arc::new(Notify::new()),
        }
    }

    /// Claims the right to probe this clock, or `None` when a task already does.
    pub fn begin_sync(&self) -> Option<SyncGuard> {
        (!self.syncing.swap(true, Ordering::SeqCst)).then(|| SyncGuard(Arc::clone(&self.syncing)))
    }

    pub fn monotonic_now(&self) -> MonotonicMillis {
        self.read().1.monotonic
    }

    /// Resolves once the clock has dropped its offsets and wants a probe
    /// sooner than the regular interval.
    pub async fn resync_requested(&self) {
        self.resync.notified().await;
    }

    pub fn wake_count(&self) -> WakeCount {
        self.samples().wakes
    }

    pub fn deadline_now(&self) -> Option<i64> {
        Some(self.now())
    }

    pub fn now(&self) -> i64 {
        let (samples, reading) = self.read();
        match samples.estimate_at(reading.monotonic) {
            Some(offset) => offset.applied_to(reading.monotonic),
            None => reading.wall,
        }
    }

    /// Records a server timestamp for a message received just now.
    pub fn observe(&self, server_millis: i64) {
        let (mut samples, reading) = self.read();
        samples.record_delivery(
            ClockOffset::between(server_millis, reading.monotonic),
            reading.monotonic,
        );
    }

    /// Records a probe of the server clock. The server stamped it somewhere
    /// between send and receive, so the midpoint is the local time it pairs with.
    pub fn observe_probe(&self, probe: ClockProbe) {
        self.read().0.record_probe(probe);
    }

    /// Records a server timestamp for a message received at `local`.
    pub fn observe_at(&self, server_millis: i64, local: MonotonicMillis) {
        self.read()
            .0
            .record_delivery(ClockOffset::between(server_millis, local), local);
    }

    fn read(&self) -> (std::sync::MutexGuard<'_, Samples>, LocalReading) {
        let mut samples = self.samples();
        let reading = LocalReading {
            wall: (self.local.wall)(),
            monotonic: (self.local.monotonic)(),
        };
        if samples.detect_suspend(reading) {
            tracing::warn!("local monotonic clock paused; resyncing with the server clock");
            self.resync.notify_one();
        }
        (samples, reading)
    }

    fn samples(&self) -> std::sync::MutexGuard<'_, Samples> {
        self.samples.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn estimate(&self) -> Option<ClockOffset> {
        self.samples().estimate_at((self.local.monotonic)())
    }
}

impl Default for ServerClock {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ServerClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerClock")
            .field("offset", &self.estimate())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;

    fn probe_at(local: i64, server_millis: i64) -> ClockProbe {
        ClockProbe {
            sent: MonotonicMillis(local),
            received: MonotonicMillis(local),
            server_millis,
        }
    }

    #[test]
    fn probe_pairs_the_server_stamp_with_the_round_trip_midpoint() {
        let clock = ServerClock::with_local_source(|| 1_000);
        clock.observe_probe(ClockProbe {
            sent: MonotonicMillis(1_000),
            received: MonotonicMillis(1_040),
            server_millis: 6_020,
        });
        assert_eq!(clock.now(), 1_000 + 5_000);
    }

    #[test]
    fn probe_offset_is_negative_when_the_server_runs_behind() {
        let clock = ServerClock::with_local_source(|| 10_000);
        clock.observe_probe(probe_at(10_000, 7_000));
        assert_eq!(clock.now(), 7_000);
    }

    #[test]
    fn probe_competes_with_deliveries_under_the_max_offset_rule() {
        let clock = ServerClock::with_local_source(|| 0);
        clock.observe_at(500, MonotonicMillis(0));
        clock.observe_probe(probe_at(0, 200));
        assert_eq!(clock.now(), 500);
    }

    #[test]
    fn a_backlog_of_late_deliveries_does_not_drag_the_clock_behind_the_probe() {
        let clock = ServerClock::with_local_source(|| 0);
        clock.observe_probe(probe_at(0, 0));
        for _ in 0..OFFSET_WINDOW * 4 {
            clock.observe_at(-6_000, MonotonicMillis(0));
        }
        assert_eq!(clock.now(), 0);
    }

    #[test]
    fn stepping_the_wall_clock_leaves_a_synced_estimate_in_place() {
        let wall = Arc::new(AtomicI64::new(1_000_000));
        let monotonic = Arc::new(AtomicI64::new(50));
        let clock = ServerClock::with_sources(LocalSources::new(
            {
                let wall = Arc::clone(&wall);
                move || wall.load(Ordering::SeqCst)
            },
            {
                let monotonic = Arc::clone(&monotonic);
                move || MonotonicMillis(monotonic.load(Ordering::SeqCst))
            },
        ));
        clock.observe(1_000_000);

        wall.fetch_add(60_000, Ordering::SeqCst);
        monotonic.fetch_add(100, Ordering::SeqCst);
        clock.observe(1_000_100);

        assert_eq!(clock.now(), 1_000_100);
    }

    struct ManualSources {
        wall: Arc<AtomicI64>,
        monotonic: Arc<AtomicI64>,
    }

    impl ManualSources {
        fn new(wall: i64, monotonic: i64) -> Self {
            Self {
                wall: Arc::new(AtomicI64::new(wall)),
                monotonic: Arc::new(AtomicI64::new(monotonic)),
            }
        }

        fn clock(&self) -> ServerClock {
            let wall = Arc::clone(&self.wall);
            let monotonic = Arc::clone(&self.monotonic);
            ServerClock::with_sources(LocalSources::new(
                move || wall.load(Ordering::SeqCst),
                move || MonotonicMillis(monotonic.load(Ordering::SeqCst)),
            ))
        }

        fn advance(&self, millis: i64) {
            self.wall.fetch_add(millis, Ordering::SeqCst);
            self.monotonic.fetch_add(millis, Ordering::SeqCst);
        }

        fn sleep(&self, millis: i64) {
            self.wall.fetch_add(millis, Ordering::SeqCst);
        }

        fn step_wall(&self, millis: i64) {
            self.wall.fetch_add(millis, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_backward_server_step_is_followed_once_older_deliveries_expire() {
        let local = ManualSources::new(0, 0);
        let clock = local.clock();
        clock.observe(10_000);
        clock.observe_probe(probe_at(0, 10_000));

        local.advance(PROBE_INTERVAL.as_millis() as i64);
        let stepped_back = clock.monotonic_now().0 + 5_000;
        clock.observe_probe(probe_at(clock.monotonic_now().0, stepped_back));
        clock.observe(stepped_back);

        local.advance(DELIVERY_MAX_AGE_MS - PROBE_INTERVAL.as_millis() as i64 + 1);
        assert_eq!(clock.now(), clock.monotonic_now().0 + 5_000);
    }

    #[test]
    fn a_backlog_cannot_drag_the_clock_behind_the_probe_after_deliveries_expire() {
        let local = ManualSources::new(0, 0);
        let clock = local.clock();
        clock.observe(0);

        local.advance(DELIVERY_MAX_AGE_MS * 2);
        let at = clock.monotonic_now().0;
        clock.observe_probe(probe_at(at, at));
        for _ in 0..OFFSET_WINDOW * 4 {
            clock.observe(at - 6_000);
        }
        assert_eq!(clock.now(), at);
    }

    #[tokio::test]
    async fn waking_from_sleep_drops_offsets_and_asks_for_a_probe() {
        let local = ManualSources::new(1_000_000, 0);
        let clock = local.clock();
        clock.observe_probe(probe_at(0, 1_000_000));
        assert_eq!(clock.now(), 1_000_000);

        local.sleep(600_000);
        assert_eq!(clock.now(), 1_600_000);
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            clock.resync_requested(),
        )
        .await
        .expect("resync requested");
    }

    #[test]
    fn samples_measured_before_a_sleep_are_ignored() {
        let local = ManualSources::new(1_000_000, 0);
        let clock = local.clock();
        clock.observe_probe(probe_at(0, 1_000_000));
        let before_sleep = clock.monotonic_now();
        let wakes = clock.wake_count();

        local.sleep(600_000);
        local.advance(5);
        clock.observe_at(1_000_000, before_sleep);
        clock.observe_probe(probe_at(before_sleep.0, 1_000_000));

        assert_ne!(clock.wake_count(), wakes);
        assert_eq!(clock.now(), 1_600_005);
    }

    #[test]
    fn stepping_the_wall_clock_back_leaves_a_synced_estimate_in_place() {
        let local = ManualSources::new(1_000_000, 0);
        let clock = local.clock();
        clock.observe_probe(probe_at(0, 1_000_000));

        local.step_wall(-600_000);
        local.advance(100);
        assert_eq!(clock.now(), 1_000_100);
    }

    #[test]
    fn falls_back_to_the_wall_clock_before_any_sample() {
        let clock =
            ServerClock::with_sources(LocalSources::new(|| 1_000_000, || MonotonicMillis(7)));
        assert_eq!(clock.now(), 1_000_000);
    }

    #[test]
    fn only_one_task_syncs_a_clock_until_it_lets_go() {
        let clock = ServerClock::with_local_source(|| 0);
        let guard = clock.begin_sync();
        assert!(guard.is_some());
        assert!(clock.clone().begin_sync().is_none());
        drop(guard);
        assert!(clock.begin_sync().is_some());
    }

    #[test]
    fn deadline_clock_uses_only_a_fresh_conservative_probe() {
        let local = ManualSources::new(700_000, 1_000);
        let clock = local.clock();
        clock.observe(900_000);
        assert_eq!(clock.deadline_now(), None);
        clock.observe_probe(ClockProbe {
            sent: MonotonicMillis(0),
            received: MonotonicMillis(1_000),
            server_millis: 50_000,
        });
        assert_eq!(clock.deadline_now(), Some(50_000));
        assert_eq!(clock.now(), 900_000);
        local.step_wall(-400_000);
        local.advance(65_000);
        assert_eq!(clock.deadline_now(), Some(115_000));
        local.advance(1);
        assert_eq!(clock.deadline_now(), None);
        clock.observe_probe(probe_at(66_001, 115_100));
        assert_eq!(clock.deadline_now(), Some(115_100));
        local.sleep(100_000);
        assert_eq!(clock.deadline_now(), None);
    }

    #[test]
    fn deadline_clock_rejects_uncertain_samples() {
        let clock = ServerClock::with_local_source(|| 2_000);
        clock.observe_probe(ClockProbe {
            sent: MonotonicMillis(999),
            received: MonotonicMillis(2_000),
            server_millis: 10_000,
        });
        assert_eq!(clock.deadline_now(), None);
    }
}
