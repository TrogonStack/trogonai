//! What a lease did recently, per destination, as the proxy saw it: the
//! summary a decider is shown with each question so it can weigh a request
//! against what came before it.
//!
//! The log is in memory and bounded. It tracks at most
//! [`MAX_TRACKED_DESTINATIONS`], forgetting the one seen longest ago to make
//! room, and a summary lists only the most recent of them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use trogon_sandbox_contract::{LeaseActivity, MAX_ACTIVITY_DESTINATIONS, SecretName};

mod constants;
mod noted_denials;
mod tally;

pub use constants::MAX_TRACKED_DESTINATIONS;
pub(crate) use noted_denials::NotedDenials;
use tally::Tally;

type Destination = (String, u16);

#[derive(Default)]
pub struct ActivityLog {
    destinations: Mutex<HashMap<Destination, Tally>>,
    /// Orders updates, so the most recent destination is known exactly.
    clock: AtomicU64,
}

impl std::fmt::Debug for ActivityLog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActivityLog")
            .field("destinations", &self.destinations().len())
            .finish()
    }
}

impl ActivityLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts a connection to `host:port` the proxy let through.
    pub(crate) fn connected(&self, host: &str, port: u16) {
        self.update(host, port, |tally| tally.connections += 1);
    }

    /// Counts a request sent to `host:port` and the bindings substituted in it.
    pub(crate) fn requested<'a>(&self, host: &str, port: u16, bindings: impl IntoIterator<Item = &'a SecretName>) {
        self.update(host, port, |tally| {
            tally.requests += 1;
            tally.bind(bindings);
        });
    }

    /// Adds what a finished connection to `host:port` sent upstream.
    pub(crate) fn sent(&self, host: &str, port: u16, bytes: u64) {
        self.update(host, port, |tally| {
            tally.bytes_sent = tally.bytes_sent.saturating_add(bytes)
        });
    }

    /// Counts a connection or request to `host:port` the proxy refused.
    pub(crate) fn denied(&self, host: &str, port: u16) {
        self.update(host, port, |tally| tally.denied += 1);
    }

    /// The destinations seen most recently first, bounded as
    /// [`LeaseActivity::new`] says.
    pub fn summary(&self) -> LeaseActivity {
        let destinations = self.destinations();
        let mut seen: Vec<(&Destination, &Tally)> = destinations.iter().collect();
        seen.sort_unstable_by_key(|(_, tally)| std::cmp::Reverse(tally.last_seen));
        let newest = seen
            .into_iter()
            .take(MAX_ACTIVITY_DESTINATIONS)
            .map(|((host, port), tally)| tally.activity(host, *port))
            .collect();
        LeaseActivity::new(newest, destinations.len())
    }

    fn update(&self, host: &str, port: u16, change: impl FnOnce(&mut Tally)) {
        let mut destinations = self.destinations();
        let key = (host.to_ascii_lowercase(), port);
        if !destinations.contains_key(&key)
            && destinations.len() >= MAX_TRACKED_DESTINATIONS
            && let Some(oldest) = destinations
                .iter()
                .min_by_key(|(_, tally)| tally.last_seen)
                .map(|(key, _)| key.clone())
        {
            destinations.remove(&oldest);
        }
        let tally = destinations.entry(key).or_default();
        change(tally);
        tally.touch(self.clock.fetch_add(1, Ordering::Relaxed));
    }

    fn destinations(&self) -> MutexGuard<'_, HashMap<Destination, Tally>> {
        self.destinations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests;
