//! Who may make an outward call: the claim the stream records, and the
//! service's view of how long a claim has been quiet.
//!
//! The domain records who holds a claim and counts claims; it knows no clock.
//! Here the service decides when a claim it did not make has been quiet long
//! enough to take over. A process remembers when it first saw each claim
//! number, so a restart starts the wait again and never takes over early.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use trogon_agent_vault_domain::domain::DispatchId;
use uuid::Uuid;

/// How long a claim held by another instance may stay without an outcome
/// before this instance claims the call again, with the same idempotency key.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(60);

/// What to do about a call that has work due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimStep {
    /// This instance holds the latest claim: make the call.
    Mine,
    /// Nobody holds it, or the holder went quiet: append a claim that has
    /// seen `seen` claims, and make the call if it wins.
    Claim { seen: u32 },
    /// Another instance holds it and is within its time: leave it.
    Wait,
}

pub(crate) struct ClaimBook {
    instance: DispatchId,
    timeout: Duration,
    first_seen: BTreeMap<String, (u32, Instant)>,
}

impl ClaimBook {
    pub(crate) fn new() -> Self {
        Self {
            instance: fresh_instance(),
            timeout: CLAIM_TIMEOUT,
            first_seen: BTreeMap::new(),
        }
    }

    pub(crate) fn configure(&mut self, instance: DispatchId, timeout: Duration) {
        self.instance = instance;
        self.timeout = timeout;
    }

    pub(crate) fn instance(&self) -> DispatchId {
        self.instance.clone()
    }

    /// `key` names the call, `current` is the claim number the stream is at,
    /// and `holder` is who holds it.
    pub(crate) fn step(&mut self, key: &str, current: u32, holder: Option<&DispatchId>) -> ClaimStep {
        if current == 0 {
            return ClaimStep::Claim { seen: 0 };
        }
        if holder == Some(&self.instance) {
            self.first_seen.remove(key);
            return ClaimStep::Mine;
        }
        let entry = self
            .first_seen
            .entry(key.to_owned())
            .and_modify(|(number, since)| {
                if *number != current {
                    *number = current;
                    *since = Instant::now();
                }
            })
            .or_insert_with(|| (current, Instant::now()));
        if entry.1.elapsed() >= self.timeout {
            ClaimStep::Claim { seen: current }
        } else {
            ClaimStep::Wait
        }
    }

    /// Drops what was remembered about `key`, once its call has an outcome.
    pub(crate) fn settled(&mut self, key: &str) {
        self.first_seen.remove(key);
    }
}

fn fresh_instance() -> DispatchId {
    // "instance-" plus a UUID is non-empty and within the id length bound.
    match DispatchId::parse(format!("instance-{}", Uuid::now_v7())) {
        Ok(id) => id,
        Err(_) => unreachable!("an instance id built from a UUID is a valid dispatch id"),
    }
}
