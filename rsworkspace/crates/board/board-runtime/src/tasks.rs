use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{kv, stream::RawMessageErrorKind};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{AccessContext, ChannelPath},
    task::{TaskCommand, VercelTaskCommand, VercelTaskStart},
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::Instant;
use trogon_decider::{EventData, EventDecode, Events, Evolve};
use trogon_decider_nats::{StreamSubject, TROGON_EVENT_TYPE, ensure_bucket, subject_current_position};
use trogon_decider_runtime::{ExecutionResult, StreamPosition};

use crate::{Store, board_id, thread_id};

mod index;
mod plan;
mod projection;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Candidate {
    thread: String,
    revision: u64,
}

#[derive(Serialize, Deserialize)]
struct Reservation {
    request: ClaimNext,
    candidate: Option<Candidate>,
    won: bool,
}

pub(crate) use crate::dependency_action::changes_dependencies;

#[derive(Serialize, Deserialize)]
struct GraphIntent {
    command: ThreadCommand,
    expected: Option<StreamPosition>,
}

pub struct TaskQueue<'a> {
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
        Ok(Self { store, ready, needs })
    }

    /// Refresh projections and dispatch due or dependency-driven transitions. Safe to retry.
    pub async fn tick_tenant(&self) -> Result<()> {
        for board in self.store.tenant_board_ids().await? {
            self.tick(&board).await?;
        }
        Ok(())
    }

    pub async fn tick(&self, board: &str) -> Result<()> {
        self.store.reconcile_issue_deletions(board).await?;
        self.store.recover_issue_roots(board).await?;
        self.recover_vercel_batches(board).await?;
        if let Err(error) = self.store.reconcile_recorded_work_links(board).await {
            tracing::warn!(board, reason = %error, "work-link reconciliation will retry");
        }
        self.tick_rows(board).await
    }

    async fn react(&self, board: &str, thread: &str, command: TaskCommand, now_ms: u64) -> Result<()> {
        let cmd = ThreadCommand {
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: true,
            thread_id: thread.into(),
            actor: "board.reactor".into(),
            idempotency_key: None,
            action: ThreadAction::Task { command, now_ms },
        };
        if let Err(err) = self.store.thread(board, &cmd).await {
            let state = self.store.thread_state(board, thread).await?;
            match state.decide(&cmd) {
                Err(ThreadError::NoChange | ThreadError::Deleted) => {}
                Ok(events) if events.is_empty() => {}
                _ => return Err(err),
            }
        }
        Ok(())
    }

    pub async fn validate_needs(&self, board: &str, thread: &str, needs: &BTreeSet<String>) -> Result<()> {
        thread_id(thread)?;
        self.project_rows(board).await?;
        self.check_needs_rows(board, thread, needs, false).await
    }

    async fn subject(&self, board: &str, thread: &str) -> Result<StreamSubject> {
        board_id(board)?;
        thread_id(thread)?;
        let board = self.store.issue_storage_home(board, thread).await?;
        Ok(StreamSubject::new(format!(
            "trogonai.board.v1.events.{board}.thread.{thread}"
        ))?)
    }

    // Helpers can finish a peer's accepted graph change after its process exits.
    pub(crate) async fn graph_command(
        &self,
        board: &str,
        cmd: &ThreadCommand,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        let subject = self.subject(board, &cmd.thread_id).await?;
        let key = format!("graph.{board}");
        loop {
            let (rev, stored) = load::<Option<GraphIntent>>(&self.needs, &key).await?;
            if let Some(intent) = stored.flatten() {
                match self.finish_graph(board, &key, rev, &intent).await {
                    Ok(_) => {}
                    Err(error) => {
                        // A peer's obsolete intent can be cleared once its fenced append is impossible.
                        let (latest, _) = load::<Option<GraphIntent>>(&self.needs, &key).await?;
                        if rev == latest {
                            return Err(error);
                        }
                    }
                }
                continue;
            }
            self.project_rows(board).await?;
            let mut command = cmd.clone();
            let vercel = matches!(
                &command.action,
                ThreadAction::VercelTask { .. } | ThreadAction::StartVercelTask { .. }
            );
            let needs = match &mut command.action {
                ThreadAction::CreateTask { needs, .. } => needs,
                ThreadAction::Task {
                    command: TaskCommand::SetNeeds { needs, completed },
                    ..
                }
                | ThreadAction::VercelTask {
                    command: VercelTaskCommand::SetNeeds { needs, completed },
                    ..
                }
                | ThreadAction::StartVercelTask {
                    start: VercelTaskStart { needs, completed, .. },
                    ..
                } => {
                    completed.clear();
                    for id in needs.iter() {
                        if self.completed_row(board, id).await? {
                            completed.insert(id.clone());
                        }
                    }
                    needs
                }
                _ => anyhow::bail!("expected dependency graph command"),
            };
            for id in needs.iter() {
                thread_id(id)?;
            }
            let needs = needs.clone();
            let expected = subject_current_position(self.store.stream(), &subject).await?;
            if command.idempotency_key.is_none() {
                command.idempotency_key = Some(format!("board.graph.{rev}"));
            }
            let state = self.store.thread_state(board, &command.thread_id).await?;
            // Preserve the original receipt even when the graph later changed.
            if state.decide(&command)?.is_empty() {
                return Err(ThreadError::NoChange.into());
            }
            self.check_needs_rows(board, &command.thread_id, &needs, vercel).await?;
            let intent = GraphIntent { command, expected };
            match self.needs.update(&key, serde_json::to_vec(&intent)?.into(), rev).await {
                Ok(locked) => return self.finish_graph(board, &key, locked, &intent).await,
                Err(err) if err.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }

    async fn finish_graph(
        &self,
        board: &str,
        key: &str,
        revision: u64,
        intent: &GraphIntent,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        let result = match self.store.append_thread(board, &intent.command, intent.expected).await {
            Ok(value) => Ok(value),
            Err(error) => {
                let subject = self.subject(board, &intent.command.thread_id).await?;
                let position = subject_current_position(self.store.stream(), &subject).await?;
                if position == intent.expected {
                    return Err(error);
                }
                // The guarded append may already have succeeded before its acknowledgement arrived.
                self.recovered_graph_result(board, intent).await?.ok_or(error)
            }
        };
        save(&self.needs, key, revision, &Option::<GraphIntent>::None).await?;
        result
    }

    async fn recovered_graph_result(
        &self,
        board: &str,
        intent: &GraphIntent,
    ) -> Result<Option<ExecutionResult<ThreadState, ThreadEvent>>> {
        let subject = self.subject(board, &intent.command.thread_id).await?;
        let Some(last) = subject_current_position(self.store.stream(), &subject).await? else {
            return Ok(None);
        };
        let mut from = 1;
        let mut state = ThreadState::default();
        let mut batch = Vec::new();
        let expected = intent.expected.map_or(0, |p| p.as_u64());
        loop {
            if from > last.as_u64() {
                return Ok(None);
            }
            let raw = match self
                .store
                .stream()
                .raw_message_builder()
                .sequence(from)
                .next_by_subject(subject.as_str())
                .send()
                .await
            {
                Ok(raw) => raw,
                Err(err) if err.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(err) => return Err(err.into()),
            };
            let kind = raw
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("missing graph event type")?
                .as_str();
            if crate::issues::deletion::is_issue_fence(kind) {
                from = raw
                    .sequence
                    .checked_add(1)
                    .context("exhausted transfer fence sequence")?;
                continue;
            }
            let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?
                .into_decoded()
                .context("unknown graph event")?;
            state = state.evolve(&event)?;
            if raw.sequence > expected {
                let found = event.actor == intent.command.actor
                    && event
                        .receipt()
                        .is_some_and(|r| Some(&r.key) == intent.command.idempotency_key.as_ref());
                batch.push(event);
                if found {
                    return Ok(Some(ExecutionResult {
                        stream_position: StreamPosition::try_new(raw.sequence)?,
                        events: Events::from_vec(batch).context("missing graph command events")?,
                        state,
                    }));
                }
                if batch.last().is_some_and(|e| e.receipt().is_some()) {
                    return Ok(None);
                }
            }
            from = raw.sequence.checked_add(1).context("exhausted stream sequence")?;
        }
    }

    /// Caller authenticates the actor and authorizes read and post in the requested channel.
    pub async fn claim_next(&self, board: &str, req: &ClaimNext) -> Result<Option<(String, ThreadState)>> {
        self.claim(board, req, || std::future::ready(Ok(None))).await
    }

    pub async fn claim_next_checked<F, Fut>(
        &self,
        board: &str,
        req: &ClaimNext,
        authorize: F,
    ) -> Result<Option<(String, ThreadState)>>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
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
            let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?
                .into_decoded()
                .context("invalid claim event")?;
            state = state.evolve(&event)?;
            if event.kind() == "task.claimed"
                && event.actor == req.actor
                && event.receipt().is_some_and(|receipt| receipt.key == receipt_key)
            {
                let current = self.store.thread_state(board, thread).await?;
                for entry in &mut state.messages {
                    let Some(old) = entry.message.as_option_mut() else {
                        continue;
                    };
                    if let Some(tombstone) = current.message(&entry.id).filter(|m| m.is_deleted()) {
                        old.clone_from(tombstone);
                    }
                }
                if state.root().is_some_and(|m| m.is_deleted()) {
                    state.set_task(None);
                }
                return Ok(state);
            }
            sequence = raw.sequence.checked_add(1).context("exhausted sequence space")?;
        }
    }

    async fn claim<F, Fut>(&self, board: &str, req: &ClaimNext, authorize: F) -> Result<Option<(String, ThreadState)>>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<Option<AccessContext>>>,
    {
        board_id(board)?;
        let channel: ChannelPath = req.channel.parse()?;
        ensure!(
            !req.actor.trim().is_empty() && !req.idempotency_key.trim().is_empty() && req.lease_ms > 0,
            "actor, idempotency key and positive lease are required"
        );
        let end = Instant::now()
            .checked_add(Duration::from_millis(req.wait_ms))
            .context("invalid wait duration")?;
        let key = format!(
            "claim.{board}.{}.{}",
            URL_SAFE_NO_PAD.encode(&req.actor),
            URL_SAFE_NO_PAD.encode(&req.idempotency_key)
        );
        let mut watch = self
            .ready
            .watch(format!("v2.wake.{}", channel_key(board, &req.channel)))
            .await?;
        loop {
            let (can_write_locked, actor_is_workload) = if let Some(caller) = authorize().await? {
                let current = self.store.board_state(board).await?.resolve(&caller, &channel);
                if !current.allows_reply() {
                    return Err(crate::access::AccessError::Denied.into());
                }
                (
                    current.permissions.contains(&board_domain::board::Permission::Manage),
                    matches!(caller.principal, board_domain::board::Principal::Workload(_)),
                )
            } else {
                (false, false)
            };
            let (rev, stored) = load::<Reservation>(&self.needs, &key).await?;
            let mut receipt = stored.unwrap_or_else(|| Reservation {
                request: req.clone(),
                candidate: None,
                won: false,
            });
            ensure!(
                &receipt.request == req,
                "claim idempotency key reused for different request"
            );
            if let Some(candidate) = receipt.candidate.as_ref() {
                if receipt.won {
                    let state = self.claimed_state(board, &candidate.thread, req).await?;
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
                    return Ok(Some((candidate.thread.clone(), state)));
                }
                let cmd = ThreadCommand {
                    actor_profile: None,
                    actor_is_workload,
                    can_write_locked,
                    thread_id: candidate.thread.clone(),
                    actor: req.actor.clone(),
                    idempotency_key: Some(format!("board.claim-next.{}", req.idempotency_key)),
                    action: ThreadAction::ClaimReady {
                        if_revision: candidate.revision,
                        lease_ms: req.lease_ms,
                        now_ms: clock_ms()?,
                    },
                };
                if !self
                    .store
                    .linked_task_claims(
                        board,
                        std::slice::from_ref(&candidate.thread),
                        &req.actor,
                        actor_is_workload,
                    )
                    .await?
                    .is_empty()
                {
                    receipt.candidate = None;
                    save(&self.needs, &key, rev, &receipt).await?;
                    continue;
                }
                match self.store.thread(board, &cmd).await {
                    Ok(_) => receipt.won = true,
                    Err(error) => {
                        let state = self.store.thread_state(board, &candidate.thread).await?;
                        match state.decide(&cmd) {
                            Err(ThreadError::AlreadyApplied { .. }) => receipt.won = true,
                            Err(
                                ThreadError::RevisionConflict
                                | ThreadError::HistoricalRootConflict { .. }
                                | ThreadError::Locked
                                | ThreadError::WorkloadRequired
                                | ThreadError::Deleted
                                | ThreadError::NoThread
                                | ThreadError::Task(board_domain::task::TaskError::InvalidState),
                            ) => receipt.candidate = None,
                            _ => return Err(error),
                        }
                    }
                }
                save(&self.needs, &key, rev, &receipt).await?;
                continue;
            }
            self.tick(board).await?;
            if let Some(candidate) = self
                .choose_rows(board, req, can_write_locked, actor_is_workload)
                .await?
            {
                receipt.candidate = Some(candidate);
                save(&self.needs, &key, rev, &receipt).await?;
                continue;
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
