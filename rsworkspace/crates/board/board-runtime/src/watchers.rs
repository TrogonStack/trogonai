mod audit;
mod constants;
mod egress;
use crate::{
    Store,
    feed::{Cursor, Feed, FeedEvent},
    legacy_bucket,
    legacy_journal::{Journal, LegacyEvent, LegacyRecord, legacy_event},
    reactors::{self, FaultPoint, ProcessManager, ReactorKind},
};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use async_nats::{
    HeaderMap,
    jetstream::{self, context::GetStreamByNameErrorKind, kv},
};
use board_domain::{
    board::{AccessContext, BoardEvent, BoardEventCase},
    reactor::{Pending, ReactorDecideError, Retry as LaneRetry, StepCommand, StepOutcome},
    watcher::{Owner, Target, Watcher},
    watcher_dead_letter::{DeadLetter, DeadLetterDecideError, DeadLetterDelivery, LegacyDeadLetter},
};
use constants::{ATTEMPT_LEASE, DEAD_LETTER_PREFIX, DEAD_LETTER_RETRIES, DEAD_LETTER_STREAM, LEGACY_STATE_BUCKET};
pub use egress::Egress;
use futures_util::StreamExt;
use serde::Deserialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Mutex;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::ensure_stream;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};

/// Dead letters recorded before the decider runtime are JSON [`LegacyDeadLetter`] records.
fn legacy(record: LegacyRecord<'_>) -> Result<LegacyEvent, String> {
    legacy_event(
        &LegacyDeadLetter::decode(record.payload)
            .map_err(|error| error.to_string())?
            .into_event(record.message_id),
    )
}

/// The JSON delivery state watchers kept in KV before their lanes moved into the reactor stream.
#[derive(Clone, Debug, Deserialize)]
struct DeliveryState {
    after: Cursor,
    retry: Option<Retry>,
}

#[derive(Clone, Debug, Deserialize)]
struct Retry {
    cursor: Cursor,
    failures: u32,
    next_at_ms: u64,
}

/// One watcher lane step and what it needs to run its command.
struct Delivery<'a> {
    board: &'a str,
    id: &'a str,
    registration: u64,
    lane: &'a str,
    after: &'a str,
    target: &'a Target,
    retry_limit: u32,
    initial_backoff: Duration,
}

/// The outcome a settled step reports. A lane that only observed a step has nothing to report.
fn settled(outcome: Option<StepOutcome>) -> DeliveryOutcome {
    match outcome {
        Some(StepOutcome::Delivered) => DeliveryOutcome::Delivered,
        Some(StepOutcome::Skipped) => DeliveryOutcome::Skipped,
        Some(StepOutcome::DeadLettered) => DeliveryOutcome::DeadLettered,
        Some(StepOutcome::Revoked | StepOutcome::Canceled) | None => DeliveryOutcome::Idle,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Idle,
    Skipped,
    Delivered,
    Retry,
    DeadLettered,
}

#[derive(Clone)]
pub struct Watchers {
    store: Store,
    reactor: ProcessManager,
    /// The delivery cursors an older release kept in KV, read once to seed a new lane.
    legacy_cursors: Option<kv::Store>,
    /// How long a step holds a delivery before another worker may take it over.
    attempt_lease: Duration,
    dead_letters: Journal,
    egress: Egress,
    audit: Option<Arc<audit::WatcherAudit>>,
    registrations: Arc<Mutex<Registrations>>,
}

#[derive(Default)]
struct Registrations {
    last: u64,
    active: BTreeMap<(String, String), (Watcher, u64)>,
}

impl Watchers {
    pub async fn open(store: &Store) -> Result<Self> {
        Self::with_egress(store, Egress::from_environment()?).await
    }
    pub async fn with_egress(store: &Store, egress: Egress) -> Result<Self> {
        let legacy_cursors = legacy_bucket::open(&store.js, LEGACY_STATE_BUCKET).await?;
        let dead_letters = ensure_stream(
            &store.js,
            jetstream::stream::Config {
                name: DEAD_LETTER_STREAM.into(),
                subjects: vec![format!("{DEAD_LETTER_PREFIX}.*")],
                ..Default::default()
            },
        )
        .await?;
        Ok(Self {
            store: store.clone(),
            reactor: ProcessManager::open(store, ReactorKind::Watchers).await?,
            legacy_cursors,
            attempt_lease: ATTEMPT_LEASE,
            dead_letters: Journal::new(store.js.clone(), dead_letters, DEAD_LETTER_STREAM, legacy),
            egress,
            audit: None,
            registrations: Default::default(),
        })
    }

    /// Sets how long a step holds a delivery before another worker may take it over.
    pub fn with_attempt_lease(mut self, lease: Duration) -> Self {
        self.attempt_lease = lease;
        self
    }

    pub fn with_platform_audit(mut self, tenant: &str, project: &str) -> Result<Self> {
        self.audit = Some(Arc::new(audit::WatcherAudit::new(
            self.store.js.clone(),
            tenant,
            project,
        )?));
        Ok(self)
    }

    pub async fn drain_audit(&self) {
        if let Some(audit) = &self.audit {
            audit.drain().await;
        }
    }

    async fn record_egress(&self, target: &Target, permitted: bool) -> Result<()> {
        if let Some(audit) = &self.audit {
            audit.decision(target, permitted).await?;
        }
        Ok(())
    }

    async fn refresh(&self) -> Result<()> {
        let mut cache = self.registrations.lock().await;
        let start_sequence = cache
            .last
            .checked_add(1)
            .context("watcher projection sequence exhausted")?;
        let consumer = self
            .store
            .stream()
            .create_consumer(pull::OrderedConfig {
                filter_subject: "trogonai.board.v1.events.*.board.*".into(),
                deliver_policy: DeliverPolicy::ByStartSequence { start_sequence },
                ..Default::default()
            })
            .await?;
        let count = consumer.cached_info().num_pending;
        if count == 0 {
            return Ok(());
        }
        let mut events = consumer.messages().await?;
        for _ in 0..count {
            let record = events.next().await.context("watcher registration consumer ended")??;
            let board = record
                .subject
                .as_str()
                .rsplit('.')
                .next()
                .context("invalid watcher board subject")?;
            crate::board_id(board)?;
            ensure!(
                record.subject.as_str() == format!("trogonai.board.v1.events.{board}.board.{board}"),
                "watcher board scope mismatch"
            );
            let kind = record
                .headers
                .as_ref()
                .and_then(|h| h.get(trogon_decider_nats::TROGON_EVENT_TYPE))
                .context("missing watcher event type")?;
            let pos = record
                .info()
                .map_err(|e| anyhow::anyhow!("invalid watcher delivery metadata: {e}"))?
                .stream_sequence;
            match BoardEvent::decode(EventData::new(kind.as_str(), &record.payload))?
                .into_decoded()
                .and_then(|event| event.event)
            {
                Some(BoardEventCase::WatcherRegistered(event)) => {
                    let watcher =
                        Watcher::try_from(event.watcher.as_option().context("watcher event missing watcher")?)?;
                    cache.active.insert((board.into(), watcher.id.clone()), (watcher, pos));
                }
                Some(BoardEventCase::WatcherRevoked(event)) => {
                    let id = event.id;
                    cache.active.remove(&(board.into(), id));
                }
                _ => {}
            }
            cache.last = pos;
        }
        Ok(())
    }

    pub async fn active(&self) -> Result<Vec<(String, String)>> {
        self.refresh().await?;
        Ok(self.registrations.lock().await.active.keys().cloned().collect())
    }

    async fn registration(&self, board: &str, id: &str) -> Result<Option<(Watcher, u64)>> {
        self.refresh().await?;
        Ok(self
            .registrations
            .lock()
            .await
            .active
            .get(&(board.into(), id.into()))
            .cloned())
    }

    /// Performs one bounded delivery step. An interrupted publish is retried with the same cursor.
    pub async fn step<A>(
        &self,
        board: &str,
        id: &str,
        authenticate: A,
        retry_limit: u32,
        initial_backoff: Duration,
    ) -> Result<DeliveryOutcome>
    where
        A: AsyncFn(&Owner) -> Result<Option<AccessContext>>,
    {
        let Some((watcher, registration)) = self.registration(board, id).await? else {
            return Ok(DeliveryOutcome::Idle);
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let current_access = async || {
            if watcher.owner.delegated_until.is_some_and(|expiry| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .is_ok_and(|now| now.as_secs() >= expiry)
            }) {
                return Ok(None);
            }
            let Some(access) = authenticate(&watcher.owner).await? else {
                return Ok(None);
            };
            ensure!(
                access.principal == watcher.owner.principal,
                "watcher owner identity mismatch"
            );
            Ok(Some(match &watcher.owner.delegated_cap {
                Some(cap) => access.narrow(cap),
                None => access,
            }))
        };
        let Some(access) = current_access().await? else {
            return Ok(DeliveryOutcome::Idle);
        };
        let lane_id = format!("{id}.{registration}");
        let lane = self.reactor.lane(board, &lane_id).await?;
        let legacy = if lane.is_new() {
            self.legacy_state(board, id, registration).await?
        } else {
            None
        };
        let after = lane
            .after
            .clone()
            .map(Cursor)
            .or_else(|| legacy.as_ref().map(|state| state.after.clone()))
            .unwrap_or_else(|| Cursor::at(board, registration));
        let retry = lane.retry.clone().or_else(|| {
            legacy
                .as_ref()
                .and_then(|state| state.retry.as_ref())
                .map(|retry| LaneRetry {
                    step: retry.cursor.0.clone(),
                    failures: retry.failures,
                    next_at_ms: retry.next_at_ms,
                })
        });
        let now: u64 = now.as_millis().try_into()?;
        if lane.pending.is_none() && retry.as_ref().is_some_and(|r| r.next_at_ms > now) {
            return Ok(DeliveryOutcome::Idle);
        }
        let (scanned, visible) = Feed::new(&self.store)
            .scan_for_watcher(board, &access, &after, &watcher.filter, current_access)
            .await?;
        let delivery = Delivery {
            board,
            id,
            registration,
            lane: &lane_id,
            after: &after.0,
            target: &watcher.target,
            retry_limit,
            initial_backoff,
        };
        let visible = visible.filter(|event| event.watcher_origin.as_deref() != Some(id));
        if let Some(pending) = lane.pending {
            return self.take_over(&delivery, pending, visible).await;
        }
        let Some(cursor) = scanned else {
            return Ok(DeliveryOutcome::Idle);
        };
        let Some(event) = visible else {
            reactors::fault(board, FaultPoint::Observed).await?;
            return self.settle(&delivery, &cursor.0, StepOutcome::Skipped, None).await;
        };
        let failures = retry
            .as_ref()
            .filter(|retry| retry.step == event.cursor.0)
            .map_or(0, |retry| retry.failures);
        reactors::fault(board, FaultPoint::Observed).await?;
        // The lease and the takeover check run on the clock at issue time, not at observation
        // time: a worker that stalled after observing must not record a lease that already lapsed
        // or judge a newer attempt's lease by a reading taken before that attempt existed.
        let issued_at = clock_ms()?;
        let pending = Pending {
            step: event.cursor.0.clone(),
            command: StepCommand::DeliverEvent,
            command_id: event.cursor.0.clone(),
            failures,
            attempt: ulid::Ulid::new().to_string(),
            lease_until_ms: self.lease_until(issued_at),
        };
        match self
            .reactor
            .issue(board, &lane_id, Some(&after.0), pending.clone(), None, issued_at)
            .await?
        {
            Ok(()) => {}
            // Another worker moved the lane to a later step; this observation is out of date.
            Err(ReactorDecideError::InFlight(recorded)) if recorded.step != event.cursor.0 => {
                return Ok(DeliveryOutcome::Idle);
            }
            Err(ReactorDecideError::InFlight(recorded)) => {
                return self.take_over(&delivery, recorded, Some(event)).await;
            }
            Err(ReactorDecideError::Settled(outcome)) => return Ok(settled(outcome)),
            Err(ReactorDecideError::Stale) => return Ok(DeliveryOutcome::Idle),
        }
        reactors::fault(board, FaultPoint::Issued).await?;
        self.resume(&delivery, pending, Some(event)).await
    }

    fn lease_until(&self, now: u64) -> u64 {
        now.saturating_add(u64::try_from(self.attempt_lease.as_millis()).unwrap_or(u64::MAX))
    }

    /// Takes over the command another attempt recorded once its lease lapsed, then runs it. Only
    /// one worker wins a takeover, so only the current holder ever sends. `event` is the visible
    /// feed event the step observed.
    async fn take_over(
        &self,
        delivery: &Delivery<'_>,
        recorded: Pending,
        event: Option<FeedEvent>,
    ) -> Result<DeliveryOutcome> {
        reactors::fault(delivery.board, FaultPoint::Resumed).await?;
        let taken_at = clock_ms()?;
        let held = Pending {
            attempt: ulid::Ulid::new().to_string(),
            lease_until_ms: self.lease_until(taken_at),
            ..recorded.clone()
        };
        match self
            .reactor
            .issue(
                delivery.board,
                delivery.lane,
                None,
                held.clone(),
                Some(&recorded.attempt),
                taken_at,
            )
            .await?
        {
            Ok(()) => {
                let event = event.filter(|event| event.cursor.0 == held.step);
                self.resume(delivery, held, event).await
            }
            Err(ReactorDecideError::Settled(outcome)) => Ok(settled(outcome)),
            Err(_) => Ok(DeliveryOutcome::Idle),
        }
    }

    /// Reads the delivery state a watcher kept before its lane moved into the reactor stream.
    /// The record is only read, never written, and stops mattering once the lane records a step.
    async fn legacy_state(&self, board: &str, id: &str, registration: u64) -> Result<Option<DeliveryState>> {
        let Some(bucket) = &self.legacy_cursors else {
            return Ok(None);
        };
        match bucket.entry(format!("{board}.{id}.{registration}")).await? {
            Some(entry) if entry.operation == kv::Operation::Put => Ok(Some(serde_json::from_slice(&entry.value)?)),
            _ => Ok(None),
        }
    }

    /// Runs the command this attempt holds. `event` is the feed event at the recorded step when
    /// the owner can still see it.
    async fn resume(
        &self,
        delivery: &Delivery<'_>,
        pending: Pending,
        event: Option<FeedEvent>,
    ) -> Result<DeliveryOutcome> {
        let board = delivery.board;
        if pending.command == StepCommand::DeadLetterEvent {
            return self.dead_letter_step(delivery, &pending).await;
        }
        let Some(event) = event else {
            return self
                .settle(delivery, &pending.step, StepOutcome::Skipped, Some(&pending.attempt))
                .await;
        };
        if !self
            .registration(board, delivery.id)
            .await?
            .is_some_and(|(_, seq)| seq == delivery.registration)
        {
            return Ok(DeliveryOutcome::Idle);
        }
        // A worker that took the command over after this attempt's lease lapsed sends it under
        // the same delivery id. Checking right before the send keeps a late attempt from resending
        // a delivery another attempt already settled.
        if self
            .reactor
            .lane(board, delivery.lane)
            .await?
            .pending
            .is_none_or(|current| current.attempt != pending.attempt)
        {
            return Ok(DeliveryOutcome::Idle);
        }
        let delivered = self.deliver(delivery.target, delivery.board, delivery.id, &event).await;
        reactors::fault(board, FaultPoint::Ran).await?;
        let failed_at = clock_ms()?;
        if delivered.is_ok() {
            return self
                .settle(delivery, &pending.step, StepOutcome::Delivered, Some(&pending.attempt))
                .await;
        }
        let failures = pending.failures.saturating_add(1);
        if failures > delivery.retry_limit {
            let held = pending.attempt.clone();
            let dead = Pending {
                command: StepCommand::DeadLetterEvent,
                failures,
                ..pending
            };
            return match self
                .reactor
                .issue(board, delivery.lane, None, dead.clone(), Some(&held), failed_at)
                .await?
            {
                Ok(()) => self.dead_letter_step(delivery, &dead).await,
                Err(ReactorDecideError::Settled(outcome)) => Ok(settled(outcome)),
                Err(_) => Ok(DeliveryOutcome::Idle),
            };
        }
        let base = u64::try_from(delivery.initial_backoff.as_millis()).unwrap_or(u64::MAX);
        let delay = base.saturating_mul(1u64 << failures.saturating_sub(1).min(62));
        let retry = LaneRetry {
            step: pending.step,
            failures,
            next_at_ms: failed_at.saturating_add(delay),
        };
        Ok(
            match self.reactor.fail(board, delivery.lane, retry, &pending.attempt).await? {
                Ok(()) => DeliveryOutcome::Retry,
                Err(ReactorDecideError::Settled(outcome)) => settled(outcome),
                Err(_) => DeliveryOutcome::Idle,
            },
        )
    }

    async fn dead_letter_step(&self, delivery: &Delivery<'_>, pending: &Pending) -> Result<DeliveryOutcome> {
        self.dead_letter(DeadLetterDelivery {
            subject: format!("{DEAD_LETTER_PREFIX}.{}", delivery.id),
            dead_letter: DeadLetter {
                delivery_id: format!(
                    "{}.{}.{}.{}",
                    delivery.board, delivery.id, delivery.registration, pending.step
                ),
                board: delivery.board.to_owned(),
                watcher: delivery.id.to_owned(),
                cursor: pending.step.clone(),
                attempts: pending.failures,
            },
        })
        .await?;
        reactors::fault(delivery.board, FaultPoint::Ran).await?;
        self.settle(
            delivery,
            &pending.step,
            StepOutcome::DeadLettered,
            Some(&pending.attempt),
        )
        .await
    }

    async fn settle(
        &self,
        delivery: &Delivery<'_>,
        step: &str,
        outcome: StepOutcome,
        attempt: Option<&str>,
    ) -> Result<DeliveryOutcome> {
        Ok(
            match self
                .reactor
                .settle(
                    delivery.board,
                    delivery.lane,
                    Some(delivery.after),
                    step,
                    outcome,
                    attempt,
                )
                .await?
            {
                Ok(()) => settled(Some(outcome)),
                Err(ReactorDecideError::Settled(recorded)) => settled(recorded),
                Err(_) => DeliveryOutcome::Idle,
            },
        )
    }

    /// Records a dead letter once per delivery id, however often a step retries it.
    async fn dead_letter(&self, command: DeadLetterDelivery) -> Result<()> {
        let execution = CommandExecution::new(&self.dead_letters, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(DEAD_LETTER_RETRIES)?);
        match Box::pin(execution.execute()).await {
            Ok(_) | Err(CommandError::Decide(DeadLetterDecideError::AlreadyDeadLettered)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Sends one feed event to a watcher target. Every send of the same event to the same watcher
    /// carries the same delivery id, so a receiver drops the copy a resumed step sends again.
    async fn deliver(&self, target: &Target, board: &str, id: &str, event: &FeedEvent) -> Result<()> {
        let delivery_id = delivery_id(board, id, &event.cursor)?;
        match target {
            Target::Nats(subject) => {
                let permitted = self.egress.permits_subject(subject);
                self.record_egress(target, permitted).await?;
                ensure!(permitted, "watcher subject is outside permitted output prefixes");
                let mut headers = HeaderMap::new();
                headers.insert("Nats-Msg-Id", delivery_id.as_str());
                headers.insert("Idempotency-Key", delivery_id.as_str());
                headers.insert("Board-Watcher", id);
                let payload = serde_json::to_vec(event)?.into();
                match self.store.js.stream_by_subject(subject.as_str()).await {
                    // A stream captures the subject: its acknowledgement proves the event is stored,
                    // and its duplicate window drops a resent delivery id.
                    Ok(_) => {
                        self.store
                            .js
                            .publish_with_headers(subject.clone(), headers, payload)
                            .await?
                            .await?;
                    }
                    Err(error) if matches!(error.kind(), GetStreamByNameErrorKind::NotFound) => {
                        let client = self.store.js.client();
                        client.publish_with_headers(subject.clone(), headers, payload).await?;
                        client.flush().await?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Target::Http(url) => {
                let client = self.egress.http_client(url).await;
                self.record_egress(target, client.is_ok()).await?;
                let response = client?
                    .post(url.clone())
                    .header("Idempotency-Key", &delivery_id)
                    .header("Board-Watcher", id)
                    .json(event)
                    .send()
                    .await
                    .context("watcher HTTP delivery failed")?;
                ensure!(response.status().is_success(), "watcher HTTP rejected delivery");
            }
        }
        Ok(())
    }
}

/// The id every send of `cursor`'s event to watcher `id` carries: the board, the watcher, and the
/// board stream sequence of the event. The sequence alone names the event, since one board stream
/// holds every board event, so it also fixes the source subject.
pub fn delivery_id(board: &str, id: &str, cursor: &Cursor) -> Result<String> {
    Ok(format!("{board}.{id}.{}", cursor.position(board)?))
}

/// Milliseconds since the Unix epoch on the wall clock.
fn clock_ms() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?)
}
