use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{kv, stream::RawMessageErrorKind};
use board_domain::{
    task::{ReadyCandidate, Task, TaskError, TaskStatusCase, claim_candidates},
    thread::{Labels, ThreadEvent},
};
use buffa::Message;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_board_coordination_proto::tasks::v1::{ReactionPlanned, ReactionTarget};
use trogonai_board_issues_proto::v1;
use trogonai_board_threads_proto::threads::{ConversationActionCase, TaskEventCase, ThreadChangeCase};

use super::{
    Candidate, ClaimNext, TaskQueue, channel_key,
    index::{Index, Version},
    load, save,
};
use crate::{board_id, thread_id};

fn target_order(target: &ReactionTarget) -> (bool, bool, &str, &str, &str) {
    (
        target.kind == "dependency",
        target.kind != "outputs",
        &target.thread,
        &target.kind,
        &target.dependency,
    )
}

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
    /// Only a claimed task can have a live permission. These are candidates,
    /// not authorization to show a request or to retire a previous one.
    pub(crate) async fn permission_candidates(&self, board: &str) -> Result<Vec<String>> {
        #[cfg(feature = "test-support")]
        if self.store.fail_permission_reads {
            anyhow::bail!("simulated permission projection failure");
        }
        self.project_rows(board).await?;
        let mut candidates = Vec::new();
        for id in self.expiry_index(board).first(usize::MAX, None).await? {
            if self
                .row(board, &id)
                .await?
                .is_some_and(|row| row.task.permission.as_option().is_some())
            {
                candidates.push(id);
            }
        }
        Ok(candidates)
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

    async fn consume(&self, board: &str, high: u64) -> Result<()> {
        let checkpoint = format!("v2.projector.{board}");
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
                        if deleted.board == board {
                            self.forget_deleted_issue(board, deleted.channel.as_str(), id, raw.sequence)
                                .await?;
                        }
                    } else if owner == board && kind != "issue.transfer_fence" {
                        let event = <ThreadEvent as EventDecode>::decode(EventData::new(kind, &raw.payload))?
                            .into_decoded()
                            .context("invalid thread event")?;
                        ensure!(event.thread_id == id, "wrong task event id");
                        self.project_root(board, &event, raw.sequence).await?;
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
        self.consume(board, high).await?;
        Ok(high)
    }

    async fn observation(&self, board: &str, id: &str, need: &str) -> Result<Option<ReactionTarget>> {
        let (_, row) = load::<Stamped<Option<TaskRow>>>(&self.needs, &row_key(board, need)).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let completed = row.value.is_some_and(|r| r.task.status().is_completed());
        let thread = self.store.thread_state(board, id).await?;
        let Some(dependent) = thread.task() else {
            return Ok(None);
        };
        if dependent.status().is_completed()
            || !dependent.needs().iter().any(|n| n == need)
            || dependent
                .observed_positions
                .get(need)
                .is_some_and(|pos| *pos >= row.seq)
        {
            return Ok(None);
        }
        Ok(Some(ReactionTarget {
            thread: id.into(),
            kind: "dependency".into(),
            dependency: need.into(),
            observed_position: row.seq,
            completed,
            ..Default::default()
        }))
    }

    pub(super) async fn reaction_targets(
        &self,
        board: &str,
        event: &ThreadEvent,
        resume_after: Option<&ReactionTarget>,
    ) -> Result<Vec<ReactionTarget>> {
        let id = &event.thread_id;
        let mut targets = Vec::new();
        if event.message().is_none_or(|m| m.id != *id) {
            return Ok(targets);
        }
        let change = event.change().and_then(|c| c.case());
        let action = event.change().and_then(|c| c.task_event()).and_then(|e| e.case());
        if matches!(action,Some(TaskEventCase::Completed(done)) if done.outputs.is_set()) {
            targets.push(ReactionTarget {
                thread: id.clone(),
                kind: "outputs".into(),
                ..Default::default()
            });
        }
        if matches!(change, Some(ThreadChangeCase::Deleted(_)))
            || matches!(
                action,
                Some(
                    TaskEventCase::Completed(_)
                        | TaskEventCase::Failed(_)
                        | TaskEventCase::Canceled(_)
                        | TaskEventCase::Assigned(_)
                )
            )
        {
            targets.push(ReactionTarget {
                thread: id.clone(),
                kind: if matches!(action,Some(TaskEventCase::Completed(done)) if done.outputs.is_set()) {
                    "output_work"
                } else {
                    "issue_work"
                }
                .into(),
                ..Default::default()
            });
        }
        if let Some(last) = resume_after {
            targets.retain(|target| target_order(target) > target_order(last));
        }
        let mut edges = BTreeMap::new();
        if (matches!(
            change,
            Some(ThreadChangeCase::TaskCreated(_) | ThreadChangeCase::TaskAttached(_))
        ) || matches!(
            action,
            Some(TaskEventCase::NeedsChanged(_) | TaskEventCase::Reopened(_))
        )) && let Some(row) = self.row(board, id).await?
        {
            for need in row.task.needs() {
                edges.insert((id.clone(), need.clone()), None);
            }
        }
        if matches!(change, Some(ThreadChangeCase::Deleted(_)))
            || matches!(action, Some(TaskEventCase::Completed(_) | TaskEventCase::Reopened(_)))
        {
            let prefix = format!("v2.edge.{board}.{id}.");
            let stream = self.store.js.get_stream(self.needs.stream_name.as_str()).await?;
            let subject_prefix = format!("$KV.{}.{}", self.needs.name, prefix);
            let mut keys = stream.info_with_subjects(format!("{subject_prefix}*")).await?;
            while let Some(entry) = keys.next().await {
                let (subject, _) = entry?;
                let dependent = subject
                    .strip_prefix(&subject_prefix)
                    .context("invalid reverse dependency subject")?;
                edges.insert((dependent.to_owned(), id.clone()), Some(format!("{prefix}{dependent}")));
            }
        }
        for ((thread, need), reverse_key) in edges {
            if resume_after
                .is_some_and(|last| last.kind == "dependency" && (&thread, &need) <= (&last.thread, &last.dependency))
            {
                continue;
            }
            if let Some(key) = reverse_key
                && !load::<Stamped<bool>>(&self.needs, &key)
                    .await?
                    .1
                    .is_some_and(|e| e.value)
            {
                continue;
            }
            if let Some(target) = self.observation(board, &thread, &need).await? {
                targets.push(target);
                if targets.len() > super::constants::REACTION_PAGE_TARGETS {
                    break;
                }
            }
        }
        Ok(targets)
    }

    pub(super) async fn due_plan(&self, board: &str, now: u64) -> Result<Option<ReactionPlanned>> {
        let until = expiry_path((now, u64::MAX));
        for id in self.expiry_index(board).first(25, Some(&until)).await? {
            let (_, entry) = load::<Stamped<Option<TaskRow>>>(&self.needs, &row_key(board, &id)).await?;
            if let Some(entry) = entry
                && let Some(row) = entry.value
                && let Some(TaskStatusCase::Claimed(claimed)) = row.task.status().case()
                && let Some(lease) = claimed.lease.as_option()
                && lease.expires_at_ms <= now
            {
                return Ok(Some(ReactionPlanned {
                    has_more_targets: None,
                    source_subject: self.subject(board, &id).await?.as_str().into(),
                    source_sequence: entry.seq,
                    timer: Some(true),
                    now_ms: Some(now),
                    targets: vec![ReactionTarget {
                        thread: id,
                        kind: "expire".into(),
                        epoch: lease.epoch,
                        ..Default::default()
                    }],
                }));
            }
        }
        Ok(None)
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
            {
                let thread = self.store.thread_state(board, id).await?;
                if thread.task().is_some()
                    && thread.root().is_some_and(|root| root.revision == row.revision)
                    && thread
                        .receipt(&req.actor, &format!("board.claim-next.{}", req.idempotency_key))
                        .is_none()
                {
                    rows.insert(id.as_str(), row);
                }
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
