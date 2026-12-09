use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use board_domain::board::{ChannelPath, Permission};
use board_domain::thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use super::{TaskQueue, load, save};
use crate::{access::Caller, board_id, thread_id};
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

#[derive(Serialize, Deserialize)]
struct PlanReceipt {
    fingerprint: [u8; 32],
    ids: Vec<String>,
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
        let storage_key = format!(
            "plan.{board}.{}.{}",
            URL_SAFE_NO_PAD.encode(&actor),
            URL_SAFE_NO_PAD.encode(key)
        );
        let ids = loop {
            let (rev, receipt) = load::<PlanReceipt>(&self.needs, &storage_key).await?;
            if let Some(receipt) = receipt {
                ensure!(
                    receipt.fingerprint == fingerprint,
                    "plan idempotency key reused for a different plan"
                );
                break receipt.ids;
            }
            let ids: Vec<_> = (0..tasks.len())
                .map(|_| format!("thr-{}", Ulid::new().to_string().to_lowercase()))
                .collect();
            let receipt = PlanReceipt { fingerprint, ids };
            if save(&self.needs, &storage_key, rev, &receipt).await? {
                break receipt.ids;
            }
        };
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
                actor: actor.clone(),
                idempotency_key: Some(format!("board.plan.{}", ids[i])),
                action,
            };
            ThreadState::default()
                .decide(&cmd)
                .with_context(|| format!("invalid task at plan index {i}"))?;
            actions.push(cmd);
        }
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
}
