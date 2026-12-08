use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{kv, stream::RawMessageErrorKind};
use board_domain::{
    task::{ReadyCandidate, Task, TaskCommand, TaskError, TaskStatusCase, claim_candidates},
    thread::{Labels, ThreadEvent},
};
use buffa::Message;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_proto::board::threads::{ConversationActionCase, TaskEventCase, ThreadChangeCase};
use trogonai_proto::issues::v1;

use super::{
    Candidate, ClaimNext, TaskQueue, channel_key, clock_ms,
    index::{Index, Version},
    load, save,
};
use crate::{board_id, thread_id};

#[derive(Serialize, Deserialize)]
struct Stamped<T> {
    seq: u64,
    value: T,
}

#[derive(Serialize, Deserialize)]
struct TaskRow {
    #[serde(default)]
    locked: bool,
    revision: u64,
    task: Task,
    labels: BTreeMap<String, String>,
    ready_since: Option<u64>,
    expiry: Option<(u64, u64)>,
}

fn labels_map(labels: &Labels) -> BTreeMap<String, String> {
    labels.iter().map(|(key, value)| (key.clone(), value.clone())).collect()
}

fn row_key(board: &str, id: &str) -> String {
    format!("v2.task.{board}.{id}")
}
fn edge_key(board: &str, need: &str, id: &str) -> String {
    format!("v2.edge.{board}.{need}.{id}")
}
fn expiry_path((at, seq): (u64, u64)) -> [u8; 16] {
    let mut key = [0; 16];
    key[..8].copy_from_slice(&at.to_be_bytes());
    key[8..].copy_from_slice(&seq.to_be_bytes());
    key
}

async fn put<T: DeserializeOwned + Serialize>(bucket: &kv::Store, key: &str, seq: u64, value: T) -> Result<()> {
    let record = Stamped { seq, value };
    loop {
        let (rev, old) = load::<Stamped<T>>(bucket, key).await?;
        if old.is_some_and(|r| r.seq >= seq) || save(bucket, key, rev, &record).await? {
            return Ok(());
        }
    }
}

impl TaskQueue<'_> {
    fn ready_index(&self, board: &str, channel: &str) -> Index<'_> {
        Index::new(&self.ready, format!("v2.ready.{}", channel_key(board, channel)))
    }
    fn expiry_index(&self, board: &str) -> Index<'_> {
        Index::new(&self.needs, format!("v2.expiry.{board}"))
    }
    async fn row(&self, board: &str, id: &str) -> Result<Option<TaskRow>> {
        let (_, stored) = load::<Stamped<Option<TaskRow>>>(&self.needs, &row_key(board, id)).await?;
        Ok(stored.and_then(|r| r.value))
    }
    async fn forget_deleted_issue(&self, board: &str, channel: &str, id: &str, sequence: u64) -> Result<()> {
        let Some(row) = self.row(board, id).await? else {
            return Ok(());
        };
        if let Some(since) = row.ready_since {
            self.ready_index(board, channel)
                .update(&since.to_be_bytes(), None, Version(sequence, 0))
                .await?;
        }
        if let Some(expiry) = row.expiry {
            self.expiry_index(board)
                .update(&expiry_path(expiry), None, Version(sequence, 0))
                .await?;
        }
        for need in row.task.needs() {
            put(&self.needs, &edge_key(board, need, id), sequence, false).await?;
        }
        put(&self.needs, &row_key(board, id), sequence, None::<TaskRow>).await
    }
    pub(super) async fn completed_row(&self, board: &str, id: &str) -> Result<bool> {
        Ok(self
            .row(board, id)
            .await?
            .is_some_and(|r| r.task.status().is_completed()))
    }
    async fn project_root(&self, board: &str, event: &ThreadEvent, seq: u64) -> Result<()> {
        let id = &event.thread_id;
        let Some(message) = event.message() else {
            return Ok(());
        };
        if message.id != *id {
            return Ok(());
        }
        let key = row_key(board, id);
        let (_, previous) = load::<Stamped<Option<TaskRow>>>(&self.needs, &key).await?;
        // Derived rows are written first. The task row is the per-event completion marker.
        if previous.as_ref().is_some_and(|r| r.seq >= seq) {
            return Ok(());
        }
        let previous = previous.and_then(|r| r.value);
        if previous.is_none() && event.task().is_none() {
            return Ok(());
        }
        let old = previous.as_ref();
        let task = if message.is_deleted() {
            None
        } else {
            event.task().or_else(|| old.map(|r| &r.task))
        };
        let since = task
            .filter(|t| t.status().is_ready())
            .map(|_| old.and_then(|r| r.ready_since).unwrap_or(seq));
        let old_since = old.and_then(|r| r.ready_since);
        let old_expiry = old.and_then(|r| r.expiry);
        let expiry = task.and_then(|t| match t.status().case() {
            Some(TaskStatusCase::Claimed(claimed)) => {
                let expires = claimed.lease.as_option().map_or(0, |lease| lease.expires_at_ms);
                Some(old_expiry.filter(|v| v.0 == expires).unwrap_or((expires, seq)))
            }
            _ => None,
        });
        let ready = self.ready_index(board, &event.channel);
        if since != old_since {
            if let Some(at) = old_since {
                ready.update(&at.to_be_bytes(), None, Version(seq, 0)).await?;
            }
            if let Some(at) = since {
                ready.update(&at.to_be_bytes(), Some(id), Version(seq, 1)).await?;
            }
        }
        let timers = self.expiry_index(board);
        if expiry != old_expiry {
            if let Some(key) = old_expiry {
                timers.update(&expiry_path(key), None, Version(seq, 0)).await?;
            }
            if let Some(key) = expiry {
                timers.update(&expiry_path(key), Some(id), Version(seq, 1)).await?;
            }
        }
        let before: BTreeSet<&str> = old
            .map(|row| row.task.needs().iter().map(String::as_str).collect())
            .unwrap_or_default();
        let after: BTreeSet<&str> = task
            .map(|task| task.needs().iter().map(String::as_str).collect())
            .unwrap_or_default();
        for need in before.difference(&after) {
            put(&self.needs, &edge_key(board, need, id), seq, false).await?;
        }
        for need in after.difference(&before) {
            put(&self.needs, &edge_key(board, need, id), seq, true).await?;
        }
        if old_since.is_some() || since.is_some() {
            put(
                &self.ready,
                &format!("v2.wake.{}", channel_key(board, &event.channel)),
                seq,
                true,
            )
            .await?;
        }
        let locked = match event
            .change()
            .and_then(|change| change.collaboration_action())
            .and_then(|action| action.action.as_ref())
        {
            Some(ConversationActionCase::Lock(_)) => true,
            Some(ConversationActionCase::Unlock(_)) => false,
            _ => old.is_some_and(|r| r.locked),
        };
        let row = task.map(|t| TaskRow {
            locked,
            task: t.clone(),
            revision: message.revision,
            labels: event.root_labels().map(labels_map).unwrap_or_default(),
            ready_since: since,
            expiry,
        });
        put(&self.needs, &key, seq, row).await
    }

    async fn consume(&self, board: &str, high: u64, react: bool) -> Result<()> {
        let group = if react { "reactor" } else { "projector" };
        let checkpoint = format!("v2.{group}.{board}");
        let subject = "trogonai.board.v1.events.*.thread.*";
        loop {
            let (rev, old) = load::<u64>(&self.needs, &checkpoint).await?;
            let at = old.unwrap_or(0);
            if at >= high {
                return Ok(());
            }
            let raw = self
                .store
                .stream()
                .raw_message_builder()
                .sequence(at + 1)
                .next_by_subject(subject)
                .send()
                .await;
            let next = match raw {
                Ok(raw) if raw.sequence <= high => {
                    let (home, id) = raw
                        .subject
                        .as_str()
                        .strip_prefix("trogonai.board.v1.events.")
                        .and_then(|s| s.split_once(".thread."))
                        .context("wrong task subject")?;
                    thread_id(id)?;
                    let kind = raw
                        .headers
                        .get(TROGON_EVENT_TYPE)
                        .context("missing task event type")?
                        .as_str();
                    let owner = raw.headers.get("Trogon-Header-board").map_or(home, |v| v.as_str());
                    if kind == "issue.deletion_fence" {
                        let deleted = if raw.payload.first() == Some(&b'{') {
                            serde_json::from_slice(&raw.payload)?
                        } else {
                            crate::issues::proto::deleted_thread_from_proto(&v1::IssueLocation::decode_from_slice(
                                &raw.payload,
                            )?)?
                        };
                        if !react && deleted.board == board {
                            self.forget_deleted_issue(board, deleted.channel.as_str(), id, raw.sequence)
                                .await?;
                        }
                    } else if owner == board && kind != "issue.transfer_fence" {
                        let event = <ThreadEvent as EventDecode>::decode(EventData::new(kind, &raw.payload))?
                            .into_decoded()
                            .context("invalid thread event")?;
                        ensure!(event.thread_id == id, "wrong task event id");
                        if react {
                            self.reconcile_event(board, &event).await?;
                        } else {
                            self.project_root(board, &event, raw.sequence).await?;
                        }
                    }
                    raw.sequence
                }
                Ok(_) => high,
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => high,
                Err(e) => return Err(e.into()),
            };
            if save(&self.needs, &checkpoint, rev, &next).await? && next >= high {
                return Ok(());
            }
        }
    }

    pub(super) async fn project_rows(&self, board: &str) -> Result<u64> {
        board_id(board)?;
        let mut stream = self.store.stream().clone();
        let high = stream.info().await?.state.last_sequence;
        self.consume(board, high, false).await?;
        Ok(high)
    }

    async fn reconcile_one(&self, board: &str, id: &str, dependency: &str, now: u64) -> Result<()> {
        let Some(row) = self.row(board, id).await? else {
            return Ok(());
        };
        if !row.task.needs().iter().any(|need| need == dependency) {
            return Ok(());
        }
        let completed = self.completed_row(board, dependency).await?;
        if row.task.completed_needs().iter().any(|need| need == dependency) != completed {
            self.react(
                board,
                id,
                TaskCommand::DependencyChanged {
                    dependency: dependency.to_owned(),
                    completed,
                },
                now,
            )
            .await?;
        }
        Ok(())
    }
    async fn reconcile_event(&self, board: &str, event: &ThreadEvent) -> Result<()> {
        let id = &event.thread_id;
        if event.message().is_none_or(|message| message.id != *id) {
            return Ok(());
        }
        let now = clock_ms()?;
        let change = event.change().and_then(|change| change.case());
        let task_event = event
            .change()
            .and_then(|change| change.task_event())
            .and_then(|event| event.case());
        if matches!(task_event, Some(TaskEventCase::Completed(completion)) if completion.outputs.is_set()) {
            self.store.materialize_task_outputs(board, event).await?;
        } else if matches!(change, Some(ThreadChangeCase::Deleted(_)))
            || matches!(
                task_event,
                Some(
                    TaskEventCase::Completed(_)
                        | TaskEventCase::Failed(_)
                        | TaskEventCase::Canceled(_)
                        | TaskEventCase::Assigned(_)
                )
            )
        {
            self.store.reconcile_task_work(board, id, &event.actor).await?;
        }
        if (matches!(change, Some(ThreadChangeCase::TaskCreated(_)))
            || matches!(task_event, Some(TaskEventCase::NeedsChanged(_))))
            && let Some(row) = self.row(board, id).await?
        {
            for need in row.task.needs() {
                self.reconcile_one(board, id, need, now).await?;
            }
        }
        if !(matches!(change, Some(ThreadChangeCase::Deleted(_)))
            || matches!(
                task_event,
                Some(TaskEventCase::Completed(_) | TaskEventCase::Reopened(_))
            ))
        {
            return Ok(());
        }
        let prefix = format!("v2.edge.{board}.{id}.");
        let bucket = self.needs.stream_name.as_str();
        let stream = self.store.js.get_stream(bucket).await?;
        let subject_prefix = format!("$KV.{}.{}", self.needs.name, prefix);
        let mut keys = stream.info_with_subjects(format!("{subject_prefix}*")).await?;
        while let Some(entry) = keys.next().await {
            let (subject, _) = entry?;
            let dependent = subject
                .strip_prefix(&subject_prefix)
                .context("invalid reverse dependency subject")?;
            let (_, edge) = load::<Stamped<bool>>(&self.needs, &format!("{prefix}{dependent}")).await?;
            if edge.is_some_and(|e| e.value) {
                self.reconcile_one(board, dependent, id, now).await?;
            }
        }
        Ok(())
    }
    pub(super) async fn tick_rows(&self, board: &str) -> Result<()> {
        let high = self.project_rows(board).await?;
        self.consume(board, high, true).await?;
        let now = clock_ms()?;
        let until = expiry_path((now, u64::MAX));
        loop {
            let due = self.expiry_index(board).first(25, Some(&until)).await?;
            if due.is_empty() {
                break;
            }
            for id in due {
                let Some(row) = self.row(board, &id).await? else {
                    continue;
                };
                if let Some(TaskStatusCase::Claimed(claimed)) = row.task.status().case()
                    && let Some(lease) = claimed.lease.as_option()
                    && lease.expires_at_ms <= now
                {
                    self.react(board, &id, TaskCommand::Expire { epoch: lease.epoch }, now)
                        .await?;
                }
            }
            self.project_rows(board).await?;
        }
        self.project_rows(board).await?;
        Ok(())
    }

    pub(super) async fn check_needs_rows(
        &self,
        board: &str,
        id: &str,
        needs: &BTreeSet<String>,
        reject_canceled_prerequisites: bool,
    ) -> Result<()> {
        let mut stack = needs.iter().cloned().collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        while let Some(need) = stack.pop() {
            thread_id(&need)?;
            if need == id {
                return Err(TaskError::InvalidDependencies.into());
            }
            if seen.insert(need.clone()) {
                let row = self.row(board, &need).await?.ok_or(TaskError::InvalidDependencies)?;
                if reject_canceled_prerequisites && needs.contains(&need) && row.task.status().is_canceled() {
                    return Err(TaskError::InvalidDependencies.into());
                }
                stack.extend(row.task.needs().iter().cloned());
            }
        }
        Ok(())
    }
    pub(super) async fn choose_rows(
        &self,
        board: &str,
        req: &ClaimNext,
        can_write_locked: bool,
        actor_is_workload: bool,
    ) -> Result<Option<Candidate>> {
        const LIMIT: usize = 25;
        let ids = self.ready_index(board, &req.channel).first(LIMIT, None).await?;
        let mut rows = BTreeMap::new();
        if ids.is_empty() {
            return Ok(None);
        }
        let denied = self
            .store
            .linked_task_claims(board, &ids, &req.actor, actor_is_workload)
            .await?;
        for id in &ids {
            if let Some(row) = self.row(board, id).await?
                && !denied.contains(id)
                && (can_write_locked || !row.locked)
                && (actor_is_workload || !row.task.workload_only())
                && self
                    .store
                    .thread_state(board, id)
                    .await?
                    .receipt(&req.actor, &format!("board.claim-next.{}", req.idempotency_key))
                    .is_none()
            {
                rows.insert(id.as_str(), row);
            }
        }
        let candidates = ids.iter().filter_map(|id| {
            rows.get(id.as_str()).map(|row| ReadyCandidate {
                thread_id: id,
                task: &row.task,
                labels: &row.labels,
            })
        });
        Ok(claim_candidates(candidates, &req.actor, &req.labels, LIMIT)
            .first()
            .map(|&id| Candidate {
                thread: id.into(),
                revision: rows[id].revision,
            }))
    }
}
