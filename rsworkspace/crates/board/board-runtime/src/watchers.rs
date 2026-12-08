mod audit;
mod constants;
mod egress;
use crate::{
    Store,
    feed::{Cursor, Feed, FeedEvent},
    legacy_journal::{Journal, LegacyEvent, LegacyRecord, legacy_event},
};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use async_nats::{
    HeaderMap,
    jetstream::{self, kv},
};
use board_domain::{
    board::{AccessContext, BoardEvent, BoardEventCase},
    watcher::{Owner, Target, Watcher},
    watcher_dead_letter::{DeadLetter, DeadLetterDecideError, DeadLetterDelivery, LegacyDeadLetter},
};
use constants::{DEAD_LETTER_PREFIX, DEAD_LETTER_RETRIES, DEAD_LETTER_STREAM};
pub use egress::Egress;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Mutex;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::{ensure_bucket, ensure_stream};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};

/// Dead letters recorded before the decider runtime are JSON [`LegacyDeadLetter`] records.
fn legacy(record: LegacyRecord<'_>) -> Result<LegacyEvent, String> {
    legacy_event(
        &LegacyDeadLetter::decode(record.payload)
            .map_err(|error| error.to_string())?
            .into_event(record.message_id),
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DeliveryState {
    after: Cursor,
    retry: Option<Retry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Retry {
    cursor: Cursor,
    failures: u32,
    next_at_ms: u64,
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
    state: kv::Store,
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
        let state = ensure_bucket(
            &store.js,
            kv::Config {
                bucket: "board-watcher-state".into(),
                history: 1,
                ..Default::default()
            },
        )
        .await?;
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
            state,
            dead_letters: Journal::new(store.js.clone(), dead_letters, DEAD_LETTER_STREAM, legacy),
            egress,
            audit: None,
            registrations: Default::default(),
        })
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
        let key = format!("{board}.{id}.{registration}");
        let entry = self.state.entry(&key).await?;
        let revision = entry.as_ref().map_or(0, |e| e.revision);
        let mut state: DeliveryState = match entry {
            Some(entry) if entry.operation == kv::Operation::Put => serde_json::from_slice(&entry.value)?,
            _ => DeliveryState {
                after: Cursor::at(board, registration),
                retry: None,
            },
        };
        let now: u64 = now.as_millis().try_into()?;
        if state.retry.as_ref().is_some_and(|r| r.next_at_ms > now) {
            return Ok(DeliveryOutcome::Idle);
        }
        let (scanned, visible) = Feed::new(&self.store)
            .scan_for_watcher(board, &access, &state.after, &watcher.filter, current_access)
            .await?;
        let Some(cursor) = scanned else {
            return Ok(DeliveryOutcome::Idle);
        };
        let mut outcome = DeliveryOutcome::Skipped;
        if let Some(event) = visible
            && event.watcher_origin.as_deref() != Some(id)
        {
            if !self
                .registration(board, id)
                .await?
                .is_some_and(|(_, seq)| seq == registration)
            {
                return Ok(DeliveryOutcome::Idle);
            }
            match self.deliver(&watcher.target, id, &event).await {
                Ok(()) => outcome = DeliveryOutcome::Delivered,
                Err(_) => {
                    let failures = state
                        .retry
                        .as_ref()
                        .filter(|r| r.cursor == cursor)
                        .map_or(0, |r| r.failures)
                        .saturating_add(1);
                    if failures > retry_limit {
                        self.dead_letter(DeadLetterDelivery {
                            subject: format!("{DEAD_LETTER_PREFIX}.{id}"),
                            dead_letter: DeadLetter {
                                delivery_id: format!("{key}.{}", cursor.0),
                                board: board.to_owned(),
                                watcher: id.to_owned(),
                                cursor: cursor.0.clone(),
                                attempts: failures,
                            },
                        })
                        .await?;
                        outcome = DeliveryOutcome::DeadLettered;
                    } else {
                        let base = u64::try_from(initial_backoff.as_millis()).unwrap_or(u64::MAX);
                        let delay = base.saturating_mul(1u64 << failures.saturating_sub(1).min(62));
                        state.retry = Some(Retry {
                            cursor: cursor.clone(),
                            failures,
                            next_at_ms: now.saturating_add(delay),
                        });
                        outcome = DeliveryOutcome::Retry;
                    }
                }
            }
        }
        if outcome != DeliveryOutcome::Retry {
            state.after = cursor;
            state.retry = None;
        }
        match self
            .state
            .update(&key, serde_json::to_vec(&state)?.into(), revision)
            .await
        {
            Ok(_) => Ok(outcome),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(outcome),
            Err(error) => Err(error.into()),
        }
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

    async fn deliver(&self, target: &Target, id: &str, event: &FeedEvent) -> Result<()> {
        match target {
            Target::Nats(subject) => {
                let permitted = self.egress.permits_subject(subject);
                self.record_egress(target, permitted).await?;
                ensure!(permitted, "watcher subject is outside permitted output prefixes");
                let mut headers = HeaderMap::new();
                headers.insert("Nats-Msg-Id", event.cursor.0.as_str());
                headers.insert("Board-Watcher", id);
                let client = self.store.js.client();
                client
                    .publish_with_headers(subject.clone(), headers, serde_json::to_vec(event)?.into())
                    .await?;
                client.flush().await?;
            }
            Target::Http(url) => {
                let client = self.egress.http_client(url).await;
                self.record_egress(target, client.is_ok()).await?;
                let response = client?
                    .post(url.clone())
                    .header("Idempotency-Key", &event.cursor.0)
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
