//! Delivers Board events to watchers as they are stored.

use std::time::Duration;

use anyhow::Result;
use async_nats::jetstream::{Message, consumer::DeliverPolicy};
use board_domain::{board::AccessContext, watcher::Owner};
use futures_util::{FutureExt, StreamExt};
use tokio::time::MissedTickBehavior;

use super::{
    DeliveryOutcome, Watchers, clock_ms,
    constants::{STEPS_PER_TURN, SWEEP_INTERVAL, WAKE_BATCH, WATCHED_EVENTS},
};
use crate::{
    constants::DURABLE_REOPEN_DELAY,
    durable::{Durable, Next, settle},
};

/// Starts at new events: a watcher's own cursor says where it continues, so the first sweep
/// delivers what was stored before.
const WAKE: Durable = Durable {
    name: "board_watchers",
    filter: WATCHED_EVENTS,
    deliver: DeliverPolicy::New,
};

/// How a failed delivery is retried before it becomes a dead letter.
#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    pub limit: u32,
    pub initial_backoff: Duration,
}

impl Watchers {
    /// Delivers to every watcher until the process stops. `authenticate` returns the current access
    /// of a watcher's owner on a board, or `None` when the owner lost it.
    pub async fn run<A>(&self, authenticate: A, retry: RetryPolicy)
    where
        A: AsyncFn(&str, &Owner) -> Result<Option<AccessContext>>,
    {
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if let Err(error) = self.follow(&authenticate, retry, &mut sweep).await {
                tracing::warn!(%error, "watcher deliveries stopped and will resume");
            }
            tokio::time::sleep(DURABLE_REOPEN_DELAY).await;
        }
    }

    async fn follow<A>(&self, authenticate: &A, retry: RetryPolicy, sweep: &mut tokio::time::Interval) -> Result<()>
    where
        A: AsyncFn(&str, &Owner) -> Result<Option<AccessContext>>,
    {
        let mut events = WAKE.open(self.store.stream()).await?.messages().await?;
        loop {
            let first = tokio::select! {
                event = events.next() => match event {
                    Some(event) => Some(event?),
                    None => return Ok(()),
                },
                _ = sweep.tick() => None,
            };
            let mut batch: Vec<Message> = first.into_iter().collect();
            while !batch.is_empty() && batch.len() < WAKE_BATCH {
                match events.next().now_or_never() {
                    Some(Some(event)) => batch.push(event?),
                    _ => break,
                }
            }
            let next = self.deliver_new(authenticate, retry).await;
            // Every watcher ran up to the end of the stream, so one event is enough to come back for
            // what is left.
            let last = batch.pop();
            for event in &batch {
                settle(event, Ok(Next::Done)).await;
            }
            match (last, next) {
                (Some(event), next) => settle(&event, next).await,
                (None, Err(error)) => tracing::warn!(%error, "watcher deliveries will retry"),
                (None, Ok(_)) => {}
            }
        }
    }

    /// Runs every watcher until it has nothing left to deliver now, and returns when to run them
    /// again. One watcher's failure does not hold the others back.
    pub async fn deliver_new<A>(&self, authenticate: A, retry: RetryPolicy) -> Result<Next>
    where
        A: AsyncFn(&str, &Owner) -> Result<Option<AccessContext>>,
    {
        self.drain_audit().await;
        let mut soonest: Option<Duration> = None;
        let mut failed = None;
        for (board, id) in self.active().await? {
            let access = async |owner: &Owner| authenticate(&board, owner).await;
            match Box::pin(self.deliver_to(&board, &id, access, retry)).await {
                Ok(Next::Done) => {}
                Ok(Next::Again(delay)) => soonest = Some(soonest.map_or(delay, |soonest| soonest.min(delay))),
                Err(error) => failed = Some(error.context(format!("watcher '{id}' on {board}"))),
            }
        }
        match failed {
            Some(error) => Err(error),
            None => Ok(soonest.map_or(Next::Done, Next::Again)),
        }
    }

    async fn deliver_to<A>(&self, board: &str, id: &str, authenticate: A, retry: RetryPolicy) -> Result<Next>
    where
        A: AsyncFn(&Owner) -> Result<Option<AccessContext>>,
    {
        for _ in 0..STEPS_PER_TURN {
            match Box::pin(self.step(board, id, &authenticate, retry.limit, retry.initial_backoff)).await? {
                DeliveryOutcome::Skipped | DeliveryOutcome::Delivered | DeliveryOutcome::DeadLettered => {}
                DeliveryOutcome::Retry | DeliveryOutcome::Idle => return self.waits_for(board, id).await,
            }
        }
        Ok(Next::Again(Duration::from_millis(1)))
    }

    /// When a watcher that stopped can continue: after its retry backoff, or once the lease of the
    /// attempt that holds its delivery lapses.
    async fn waits_for(&self, board: &str, id: &str) -> Result<Next> {
        let Some((_, registration)) = self.registration(board, id).await? else {
            return Ok(Next::Done);
        };
        let lane = self.reactor.lane(board, &format!("{id}.{registration}")).await?;
        let until = match (lane.pending, lane.retry) {
            (Some(pending), _) => pending.lease_until_ms,
            (None, Some(retry)) => retry.next_at_ms,
            (None, None) => 0,
        };
        let wait = until.saturating_sub(clock_ms()?);
        Ok(if wait == 0 {
            Next::Done
        } else {
            Next::Again(Duration::from_millis(wait))
        })
    }
}
