use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, anyhow, ensure};
use board_domain::board::{ChannelPath, Permission};
use board_domain::task_plan::{PlanError, RecordTaskPlan, TaskPlanState, plan_id};
use board_domain::thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{CommandExecution, Headers};
use trogonai_proto::board::tasks::v1::{TaskPlanEvent, TaskPlanRecorded};
use ulid::Ulid;

use super::{TaskQueue, constants::PLAN_ATTEMPTS, load};
use crate::{Family, access::Caller, board_id, thread_id, thread_revision::is_revision_conflict};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PlanNeed {
    Key(String),
    ThreadId(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanTask {
    pub key: Option<String>,
    pub text: String,
    pub labels: Labels,
    pub needs: Vec<PlanNeed>,
    pub assignee: Option<String>,
}

/// A plan receipt in the legacy `board-task-needs` KV bucket, written before plan receipts moved
/// to the `task_plan` decider. Only read, to import receipts recorded by an earlier release.
#[derive(Serialize, Deserialize)]
struct LegacyPlanReceipt {
    fingerprint: [u8; 32],
    ids: Vec<String>,
}

/// Key of the legacy `board-task-needs` receipt for one plan.
fn legacy_plan_receipt_key(board: &str, actor: &str, key: &str) -> String {
    format!(
        "plan.{board}.{}.{}",
        URL_SAFE_NO_PAD.encode(actor),
        URL_SAFE_NO_PAD.encode(key)
    )
}

fn plan_error(error: &anyhow::Error) -> Option<&PlanError> {
    error.chain().find_map(|cause| cause.downcast_ref::<PlanError>())
}

/// The task creations of one plan, with `ids` assigned in plan order.
fn plan_commands(
    channel: &str,
    actor: &str,
    tasks: &[PlanTask],
    keys: &BTreeMap<&str, usize>,
    ids: &[String],
) -> Result<Vec<ThreadCommand>> {
    ensure!(ids.len() == tasks.len(), PlanError::Invalid);
    let mut actions = Vec::with_capacity(tasks.len());
    for (i, task) in tasks.iter().enumerate() {
        let needs = task
            .needs
            .iter()
            .map(|need| match need {
                PlanNeed::ThreadId(id) => id.clone(),
                PlanNeed::Key(key) => ids[keys[key.as_str()]].clone(),
            })
            .collect();
        let action = ThreadAction::CreateTask {
            channel: channel.into(),
            content: Content {
                markdown: task.text.clone(),
                ..Default::default()
            },
            labels: task.labels.clone(),
            needs,
            assignee: task.assignee.clone(),
        };
        let cmd = ThreadCommand {
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: false,
            thread_id: ids[i].clone(),
            actor: actor.to_owned(),
            idempotency_key: Some(format!("board.plan.{}", ids[i])),
            action,
        };
        ThreadState::default()
            .decide(&cmd)
            .with_context(|| format!("invalid task at plan index {i}"))?;
        actions.push(cmd);
    }
    Ok(actions)
}

fn plan_threads(count: usize) -> Vec<String> {
    (0..count)
        .map(|_| format!("thr-{}", Ulid::new().to_string().to_lowercase()))
        .collect()
}

pub(super) fn order<'a>(
    tasks: impl ExactSizeIterator<Item = &'a [PlanNeed]>,
    keys: &BTreeMap<&str, usize>,
) -> Result<Vec<usize>> {
    let count = tasks.len();
    let mut dependents = vec![Vec::new(); count];
    let mut counts = vec![0; count];
    for (idx, needs) in tasks.enumerate() {
        let mut local = BTreeSet::new();
        for need in needs {
            if let PlanNeed::Key(key) = need {
                local.insert(*keys.get(key.as_str()).context("unknown task key in plan")?);
            }
        }
        for dep in local {
            dependents[dep].push(idx);
            counts[idx] += 1;
        }
    }
    let mut ready: BTreeSet<usize> = (0..count).filter(|&i| counts[i] == 0).collect();
    let mut result = Vec::new();
    while let Some(i) = ready.pop_first() {
        result.push(i);
        for &dependent in &dependents[i] {
            counts[dependent] -= 1;
            if counts[dependent] == 0 {
                ready.insert(dependent);
            }
        }
    }
    ensure!(result.len() == count, "task plan contains a dependency cycle");
    Ok(result)
}

impl TaskQueue<'_> {
    pub async fn create_plan(
        &self,
        board: &str,
        caller: &Caller,
        channel: &str,
        key: &str,
        tasks: Vec<PlanTask>,
    ) -> Result<Vec<String>> {
        board_id(board)?;
        let path: ChannelPath = channel.parse()?;
        ensure!(
            self.store
                .board_state(board)
                .await?
                .resolve(&caller.access, &path)
                .permissions
                .contains(&Permission::Post),
            "plan requires post access in the channel"
        );
        ensure!(
            !tasks.is_empty() && !key.trim().is_empty(),
            "plan tasks and idempotency key are required"
        );
        let actor = caller.actor();
        let mut keys = BTreeMap::new();
        let mut external = BTreeSet::new();
        for (i, task) in tasks.iter().enumerate() {
            if let Some(key) = &task.key {
                ensure!(
                    !key.trim().is_empty() && keys.insert(key.as_str(), i).is_none(),
                    "empty or duplicate plan key"
                );
            }
            for need in &task.needs {
                if let PlanNeed::ThreadId(id) = need {
                    thread_id(id)?;
                    external.insert(id.as_str());
                }
            }
        }
        let order = order(tasks.iter().map(|task| task.needs.as_slice()), &keys)?;
        for id in external {
            let state = self.store.read_thread(board, caller, id).await?;
            ensure!(
                state.task().is_some() && state.root().is_some_and(|msg| !msg.is_deleted()),
                "prerequisite must be a readable task"
            );
        }
        let fingerprint: [u8; 32] = Sha256::digest(serde_json::to_vec(&(channel, &tasks))?).into();
        let ids = match self.recorded_plan(board, &actor, key, fingerprint).await? {
            Some(ids) => ids,
            None => {
                let candidates = plan_threads(tasks.len());
                // Validate before the receipt is recorded, so a refused plan leaves no trace.
                plan_commands(channel, &actor, &tasks, &keys, &candidates)?;
                self.record_plan(board, &actor, key, fingerprint, candidates).await?
            }
        };
        let actions = plan_commands(channel, &actor, &tasks, &keys, &ids)?;
        for (written, i) in order.into_iter().enumerate() {
            let cmd = &actions[i];
            self.store
                .write_system_message(
                    board,
                    caller,
                    &cmd.thread_id,
                    cmd.idempotency_key.clone(),
                    cmd.action.clone(),
                )
                .await
                .with_context(|| {
                    format!("plan stopped after {written} tasks at index {i}; retry with the same plan key")
                })?;
        }
        Ok(ids)
    }

    /// The thread ids already recorded for `actor`'s plan `key`, or `None` when the key is new.
    ///
    /// The `task_plan` decider is the authority. A recorded receipt with another fingerprint is
    /// refused with [`PlanError::KeyConflict`]. On a miss, a receipt an earlier release stored in
    /// the legacy KV bucket is imported into the decider first, so its pinned ids survive.
    async fn recorded_plan(
        &self,
        board: &str,
        actor: &str,
        key: &str,
        fingerprint: [u8; 32],
    ) -> Result<Option<Vec<String>>> {
        let id = plan_id(actor, key);
        let mut legacy_checked = false;
        loop {
            let state = Box::pin(
                self.store
                    .state::<TaskPlanState, TaskPlanEvent>(board, Family::TaskPlan, &id),
            )
            .await?;
            if let Some(recorded) = state.recorded() {
                ensure!(recorded.fingerprint == fingerprint, PlanError::KeyConflict);
                return Ok(Some(recorded.threads.clone()));
            }
            if legacy_checked {
                return Ok(None);
            }
            legacy_checked = true;
            let Some(legacy) = self.legacy_plan_receipt(board, actor, key).await? else {
                return Ok(None);
            };
            // A concurrent import of the same receipt, or a receipt the decider recorded in the
            // meantime, settles to whatever the stream now holds, which the next read returns.
            let adapter = self.store.aggregate(board, Family::TaskPlan)?;
            match self.record_plan_once(board, &adapter, legacy).await {
                Ok(_) => (),
                Err(error) if plan_error(&error) == Some(&PlanError::KeyConflict) => (),
                Err(error) => return Err(error),
            }
        }
    }

    /// Records `threads` as the receipt of `actor`'s plan `key` and returns the ids the key holds.
    ///
    /// The first receipt appended for a key wins. Concurrent first plans race on the one stream
    /// and the loser gets the winner's ids back, or [`PlanError::KeyConflict`] when the winner
    /// recorded another fingerprint.
    async fn record_plan(
        &self,
        board: &str,
        actor: &str,
        key: &str,
        fingerprint: [u8; 32],
        threads: Vec<String>,
    ) -> Result<Vec<String>> {
        let adapter = self.store.aggregate(board, Family::TaskPlan)?;
        let receipt = TaskPlanRecorded {
            actor: actor.to_owned(),
            key: key.to_owned(),
            fingerprint: fingerprint.to_vec(),
            threads,
        };
        for _ in 0..PLAN_ATTEMPTS {
            if let Some(threads) = self.record_plan_once(board, &adapter, receipt.clone()).await? {
                return Ok(threads);
            }
        }
        Err(anyhow!("plan receipt kept changing under concurrent plans"))
    }

    /// One decision. `None` means a concurrent plan moved the stream and the caller decides again.
    async fn record_plan_once(
        &self,
        board: &str,
        adapter: &crate::aggregate::Aggregate,
        receipt: TaskPlanRecorded,
    ) -> Result<Option<Vec<String>>> {
        let command = RecordTaskPlan::new(receipt);
        match CommandExecution::new(adapter, &command)
            .with_headers(Headers::from_entries([("board", board)])?)
            .execute()
            .await
        {
            Ok(_) => Ok(Some(command.receipt.threads)),
            Err(error) => {
                let error = anyhow::Error::from(error);
                match plan_error(&error) {
                    Some(PlanError::AlreadyRecorded { threads }) => Ok(Some(threads.clone())),
                    // Surface the refusal on its own, with the same message a recorded receipt gives.
                    Some(PlanError::KeyConflict) => Err(PlanError::KeyConflict.into()),
                    _ if is_revision_conflict(&error) => Ok(None),
                    _ => Err(error),
                }
            }
        }
    }

    /// Legacy read path: the receipt an earlier release stored in the `board-task-needs` bucket.
    ///
    /// Plan receipts are no longer written there. This read exists for one release so receipts
    /// recorded before the cutover are imported into the `task_plan` decider on first use, and is
    /// deleted, together with [`LegacyPlanReceipt`], once that release has shipped.
    async fn legacy_plan_receipt(&self, board: &str, actor: &str, key: &str) -> Result<Option<TaskPlanRecorded>> {
        let (_, receipt) = load::<LegacyPlanReceipt>(&self.needs, &legacy_plan_receipt_key(board, actor, key)).await?;
        Ok(receipt.map(|receipt| TaskPlanRecorded {
            actor: actor.to_owned(),
            key: key.to_owned(),
            fingerprint: receipt.fingerprint.to_vec(),
            threads: receipt.ids,
        }))
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
