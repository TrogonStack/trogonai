use std::time::Duration;

use async_nats::jetstream::consumer::DeliverPolicy;

use crate::durable::Durable;

pub(super) const DEAD_LETTER_STREAM: &str = "BOARD_WATCHER_DLQ";
pub(super) const DEAD_LETTER_PREFIX: &str = "trogonai.board.v1.watchers.dlq";
pub(super) const DEAD_LETTER_RETRIES: u32 = 8;
/// How long a worker holds a delivery before another worker may take it over. Longer than the
/// HTTP egress timeout, so a worker still sending is never taken over.
pub(super) const ATTEMPT_LEASE: Duration = Duration::from_secs(60);

/// Every Board event that can register or revoke a watcher, across boards.
pub(super) const BOARD_EVENTS: &str = "trogonai.board.v1.events.*.board.*";
/// Wakes the watchers for every event one of them can see. It starts at new events: a watcher's own
/// cursor says where it continues, so the first sweep delivers what was stored before.
pub(super) const WAKE: Durable = Durable {
    name: "board_watchers",
    filter: "trogonai.board.v1.events.>",
    deliver: DeliverPolicy::New,
};
/// How many events that are ready at once wake the watchers together.
pub(super) const WAKE_BATCH: usize = 64;
/// How many steps one watcher takes before the other watchers get their turn.
pub(super) const STEPS_PER_TURN: usize = 32;
/// How often watchers run without a new event. An owner can regain access, and a crashed attempt's
/// lease can lapse, without one.
pub(super) const SWEEP_INTERVAL: Duration = Duration::from_secs(30);
