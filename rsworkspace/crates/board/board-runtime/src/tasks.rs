use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::ChannelPath,
    task_claim::TaskClaimState,
    thread::{ActorProfile, ThreadCommand, ThreadError, ThreadEvent, ThreadState},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::Instant;
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::{StreamSubject, TROGON_EVENT_TYPE, ensure_bucket};
use trogon_decider_runtime::StreamPosition;

use trogonai_board_coordination_proto::tasks::v1::ClaimPinned;

use crate::{
    Store,
    access::Caller,
    board_id,
    presence::{PresenceSignal, WorkRequest},
    thread_id,
};

mod claims;
mod constants;
pub use claims::ClaimRetention;
#[cfg(all(test, feature = "test-support"))]
pub(crate) use claims::claim_id;
mod graph;
mod index;
mod plan;
mod projection;
mod reactor;
mod vercel_batch;
pub use plan::{PlanNeed, PlanTask};
pub use vercel_batch::{VercelBatch, VercelBatchReceipt, VercelBatchTask};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimNext {
    pub actor: String,
    pub channel: String,
    pub labels: BTreeMap<String, String>,
    pub lease_ms: u64,
    pub wait_ms: u64,
    pub idempotency_key: String,
}

/// What the claim loop learned about its caller the last time it authorized them.
#[derive(Clone, Debug, Default)]
struct Claimant {
    can_write_locked: bool,
    is_workload: bool,
    profile: Option<ActorProfile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    thread: String,
    revision: u64,
}

pub(crate) use crate::dependency_action::changes_dependencies;

struct GraphIntent {
    command: ThreadCommand,
    expected: Option<StreamPosition>,
}

#[cfg(feature = "test-support")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskInterruption {
    AfterPin,
    AfterThreadAppend,
    AfterProposal,
    AfterGraphThreadAppend,
    BeforeReactionSettle,
    AfterExpiryPlan,
}

pub struct TaskQueue<'a> {
    #[cfg(feature = "test-support")]
    interrupt_at: Option<TaskInterruption>,
    store: &'a Store,
    ready: kv::Store,
    needs: kv::Store,
}

pub(crate) use crate::clock::clock_ms;

fn channel_key(board: &str, path: &str) -> String {
    format!("{board}.{}", URL_SAFE_NO_PAD.encode(Sha256::digest(path)))
}

async fn load<T: DeserializeOwned>(bucket: &kv::Store, key: &str) -> Result<(u64, Option<T>)> {
    match bucket.entry(key).await? {
        Some(entry) if entry.operation == kv::Operation::Put => {
            Ok((entry.revision, Some(serde_json::from_slice(&entry.value)?)))
        }
        Some(entry) => Ok((entry.revision, None)),
        None => Ok((0, None)),
    }
}

async fn save<T: Serialize>(bucket: &kv::Store, key: &str, revision: u64, value: &T) -> Result<bool> {
    let value = serde_json::to_vec(value)?.into();
    match bucket.update(key, value, revision).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl<'a> TaskQueue<'a> {
    pub async fn open(store: &'a Store) -> Result<Self> {
        let bucket = |name: &str| kv::Config {
            bucket: name.into(),
            history: 1,
            ..Default::default()
        };
        let ready = ensure_bucket(&store.js, bucket("board-ready-tasks")).await?;
        let needs = ensure_bucket(&store.js, bucket("board-task-needs")).await?;
        Ok(Self {
            store,
            ready,
            needs,
            #[cfg(feature = "test-support")]
            interrupt_at: None,
        })
    }

    #[cfg(feature = "test-support")]
    pub fn interrupt_at(&mut self, point: TaskInterruption) {
        self.interrupt_at = Some(point);
    }

    /// Refresh projections and dispatch due or dependency-driven transitions. Safe to retry.
    pub async fn tick_tenant(&self) -> Result<()> {
        for board in self.store.tenant_board_ids().await? {
            Box::pin(self.tick(&board)).await?;
        }
        Ok(())
    }

    pub async fn tick(&self, board: &str) -> Result<()> {
        if let Err(error) = self.store.reconcile_issue_deletions(board).await {
            tracing::warn!(board, reason = %error, "issue deletion reconciliation will retry");
        }
        if let Err(error) = Box::pin(self.store.recover_issue_roots(board)).await {
            if !error.is::<trogonai_board_issues_proto::IssueBookEventPayloadError>() {
                return Err(error);
            }
            tracing::warn!(board, reason = %error, "issue root recovery could not replay the issue ledger");
        }
        if let Err(error) = Box::pin(self.recover_vercel_batches(board)).await {
            tracing::warn!(board, %error, "Batch recovery scan will retry");
        }
        self.recover_graph(board).await?;
        if let Err(error) = self.store.reconcile_recorded_work_links(board).await {
            tracing::warn!(board, reason = %error, "work-link reconciliation will retry");
        }
        Box::pin(self.tick_rows(board)).await
    }

    pub async fn validate_needs(&self, board: &str, thread: &str, needs: &BTreeSet<String>) -> Result<()> {
        thread_id(thread)?;
        self.project_rows(board).await?;
        self.check_needs_rows(board, thread, needs, false).await
    }

    async fn subject(&self, board: &str, thread: &str) -> Result<StreamSubject> {
        board_id(board)?;
        thread_id(thread)?;
        let board = self
            .store
            .issue_storage_home(board, &crate::issues::issue_for_thread(thread)?)
            .await?;
        Ok(StreamSubject::new(format!(
            "trogonai.board.v1.events.{board}.thread.{thread}"
        ))?)
    }

    /// Caller authenticates the actor and authorizes read and post in the requested channel.
    pub async fn claim_next(&self, board: &str, req: &ClaimNext) -> Result<Option<(String, ThreadState)>> {
        Box::pin(self.claim(board, req, || std::future::ready(Ok(None)))).await
    }

    pub async fn claim_next_checked<F, Fut>(
        &self,
        board: &str,
        req: &ClaimNext,
        authorize: F,
    ) -> Result<Option<(String, ThreadState)>>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<Caller>>,
    {
        self.claim(board, req, || async { Ok(Some(authorize().await?)) }).await
    }

    async fn claimed_state(&self, board: &str, thread: &str, req: &ClaimNext) -> Result<ThreadState> {
        anyhow::ensure!(
            self.store.logical_content_board(board, thread).await?.as_deref() == Some(board),
            ThreadError::NoThread
        );
        let subject = self.subject(board, thread).await?;
        let receipt_key = format!("board.claim-next.{}", req.idempotency_key);
        let mut state = ThreadState::default();
        let mut sequence = 1;
        loop {
            let raw = self
                .store
                .stream()
                .raw_message_builder()
                .sequence(sequence)
                .next_by_subject(subject.as_str())
                .send()
                .await?;
            let kind = raw
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("claim event missing event type")?
                .as_str();
            if crate::issues::deletion::is_issue_fence(kind) {
                sequence = raw
                    .sequence
                    .checked_add(1)
                    .context("exhausted transfer fence sequence")?;
                continue;
            }
            let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?.context("invalid claim event")?;
            state = state.evolve(&event)?;
            if event.kind() == "task.claimed"
                && event.actor == req.actor
                && event.receipt().is_some_and(|receipt| receipt.key == receipt_key)
            {
                let current = self.store.thread_state(board, thread).await?;
                let mut snapshot = board_domain::thread::state_v1::ThreadStateSnapshot::from(state);
                for entry in &mut snapshot.messages {
                    let Some(old) = entry.message.as_option_mut() else {
                        continue;
                    };
                    if let Some(tombstone) = current.message(&entry.id).filter(|m| m.is_deleted()) {
                        old.clone_from(tombstone);
                    }
                }
                if current.root().is_some_and(|m| m.is_deleted()) {
                    snapshot.task = Default::default();
                }
                return Ok(ThreadState::try_from(snapshot)?);
            }
            sequence = raw.sequence.checked_add(1).context("exhausted sequence space")?;
        }
    }

    async fn claim<F, Fut>(&self, board: &str, req: &ClaimNext, authorize: F) -> Result<Option<(String, ThreadState)>>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<Option<Caller>>>,
    {
        board_id(board)?;
        let channel: ChannelPath = req.channel.parse()?;
        ensure!(
            !req.actor.trim().is_empty() && !req.idempotency_key.trim().is_empty(),
            "actor and idempotency key are required"
        );
        let end = Instant::now()
            .checked_add(Duration::from_millis(req.wait_ms))
            .context("invalid wait duration")?;
        let id = claims::claim_id(req)?;
        let mut opened = false;
        let asked = WorkRequest {
            actor: &req.actor,
            channel: &req.channel,
            labels: &req.labels,
        };
        let mut presence = PresenceSignal::new(self.store, board, asked, &id)?;
        let mut watch = self
            .ready
            .watch(format!("v2.wake.{}", channel_key(board, &req.channel)))
            .await?;
        loop {
            let caller = authorize().await?;
            let claimant = if let Some(caller) = &caller {
                let current = self.store.board_state(board).await?.resolve(&caller.access, &channel);
                if !current.allows_reply() {
                    return Err(crate::access::AccessError::Denied.into());
                }
                Claimant {
                    can_write_locked: current.permissions.contains(&board_domain::board::Permission::Manage),
                    is_workload: matches!(caller.access.principal, board_domain::board::Principal::Workload(_)),
                    profile: caller.actor_profile(),
                }
            } else {
                Claimant::default()
            };
            let Claimant {
                can_write_locked,
                is_workload: actor_is_workload,
                ..
            } = claimant;
            if req.lease_ms == 0 || clock_ms()?.checked_add(req.lease_ms).is_none() {
                return Err(board_domain::task::TaskError::InvalidDuration.into());
            }
            if !opened
                && let Some(mode) =
                    Box::pin(self.opening_for_poll(board, &id, req, can_write_locked, actor_is_workload)).await?
            {
                #[cfg(feature = "test-support")]
                let first_pin = matches!(mode, claims::Opening::FirstPin(_));
                opened = self.open_claim(board, &id, req, mode).await?;
                #[cfg(feature = "test-support")]
                ensure!(
                    !opened || !first_pin || self.interrupt_at != Some(TaskInterruption::AfterPin),
                    "interrupted after claim pin"
                );
                if !opened {
                    continue;
                }
            }
            if opened {
                let (state, pin_sequence) = self.claim_state(board, &id).await?;
                match state {
                    TaskClaimState::Empty => continue,
                    TaskClaimState::Won(winner) => {
                        let pin = &winner.pin;
                        let state = self.claimed_state(board, &pin.thread, req).await?;
                        if state
                            .task()
                            .and_then(|task| task.lease_is_workload)
                            .is_some_and(|kind| kind != actor_is_workload)
                        {
                            return Err(crate::access::AccessError::Denied.into());
                        }
                        if state.task().is_some_and(|task| task.workload_only()) && !actor_is_workload {
                            return Err(crate::access::AccessError::Denied.into());
                        }
                        if caller.is_some() {
                            presence.won(clock_ms()?);
                        }
                        return Ok(Some((pin.thread.clone(), state)));
                    }
                    TaskClaimState::Pinned { pin, .. } => {
                        self.finish_pin(board, &id, req, (&pin, pin_sequence), &claimant)
                            .await?;
                        continue;
                    }
                    TaskClaimState::Idle { last_attempt, .. } => {
                        Box::pin(self.tick(board)).await?;
                        if let Some(candidate) = self
                            .choose_rows(board, req, can_write_locked, actor_is_workload)
                            .await?
                        {
                            self.advance_claim(
                                board,
                                &id,
                                ClaimPinned {
                                    attempt: last_attempt.checked_add(1).context("claim attempts exhausted")?,
                                    root_revision: candidate.revision,
                                    thread: candidate.thread,
                                    now_ms: clock_ms()?,
                                },
                            )
                            .await?;
                            #[cfg(feature = "test-support")]
                            ensure!(
                                self.interrupt_at != Some(TaskInterruption::AfterPin),
                                "interrupted after claim pin"
                            );
                            continue;
                        }
                    }
                }
            }
            if let Some(caller) = &caller {
                presence.waiting(caller, clock_ms()?);
            }
            if Instant::now() >= end {
                return Ok(None);
            }
            let next_tick = end.min(Instant::now() + Duration::from_millis(250));
            if let Ok(next) = tokio::time::timeout_at(next_tick, watch.next()).await {
                next.context("ready task projection watch ended")??;
            }
        }
    }
}
