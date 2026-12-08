use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    board::{BoardAction, ChannelPath, Permission, Principal},
    task::{TaskError, TaskStatus, VercelTaskStart},
    thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadError, ThreadState, VercelTaskRoot},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider::{EventEncode, EventType};
use ulid::Ulid;

use super::{PlanNeed, plan::order};
use crate::{
    Store,
    access::{AccessError, Caller},
    attachments::AttachmentClaims,
    batch::Append,
    board_id,
};

pub struct VercelBatchTask {
    pub key: Option<String>,
    pub content: Content,
    pub labels: Labels,
    pub needs: Vec<PlanNeed>,
    pub assignee: Option<String>,
    pub no_sync: bool,
    pub attachments: AttachmentClaims,
}

pub struct VercelBatch {
    pub channel: ChannelPath,
    pub id: Option<String>,
    pub request: String,
    pub tasks: Vec<VercelBatchTask>,
}

#[derive(Deserialize, Serialize)]
pub struct VercelBatchReceipt {
    pub channel: ChannelPath,
    pub request: String,
    pub threads: Vec<String>,
}

fn receipt_subject(board: &str, actor: &str, id: Option<&str>) -> Result<String> {
    board_id(board)?;
    let nonce = id.is_none().then(|| Ulid::new().to_string());
    let key = Sha256::digest(serde_json::to_vec(&(actor, id, nonce))?);
    Ok(format!(
        "trogonai.board.v1.events.{board}.task_batch.{}",
        hex::encode(key)
    ))
}

impl Store {
    async fn read_batch_receipt(&self, subject: &str) -> Result<Option<VercelBatchReceipt>> {
        match self.stream().get_last_raw_message_by_subject(subject).await {
            Ok(raw) => Ok(Some(serde_json::from_slice(&raw.payload)?)),
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn vercel_batch_receipt(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<Option<VercelBatchReceipt>> {
        self.read_batch_receipt(&receipt_subject(board, &caller.actor(), Some(id))?)
            .await
    }

    pub async fn create_vercel_batch(
        &self,
        board: &str,
        caller: &Caller,
        input: VercelBatch,
    ) -> Result<VercelBatchReceipt> {
        let actor = caller.actor();
        let subject = receipt_subject(board, &actor, input.id.as_deref())?;
        ensure!(
            (1..=100).contains(&input.tasks.len()),
            crate::InvalidRequest("invalid task batch size")
        );
        let mut keys = BTreeMap::new();
        for (i, task) in input.tasks.iter().enumerate() {
            if let Some(key) = &task.key {
                ensure!(
                    !key.is_empty() && !key.contains('\0') && keys.insert(key.as_str(), i).is_none(),
                    TaskError::InvalidDependencies
                );
            }
        }
        order(input.tasks.iter().map(|task| task.needs.as_slice()), &keys)
            .map_err(|_| TaskError::InvalidDependencies)?;

        let receipt = VercelBatchReceipt {
            channel: input.channel.clone(),
            request: input.request,
            threads: input
                .tasks
                .iter()
                .map(|_| format!("thr-{}", Ulid::new().to_string().to_lowercase()))
                .collect(),
        };
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            if let Some(existing) = self.read_batch_receipt(&subject).await? {
                ensure!(existing.request == receipt.request, ThreadError::KeyConflict);
                return Ok(existing);
            }
            let state = self.board_state(board).await?;
            let rights = state.resolve(&caller.access, &input.channel).permissions;
            ensure!(
                rights.contains(&Permission::Read)
                    && rights.contains(&Permission::Post)
                    && (rights.contains(&Permission::Label) || input.tasks.iter().all(|task| task.labels.is_empty())),
                AccessError::Denied
            );

            let mut completed = BTreeSet::new();
            let existing: BTreeSet<_> = input
                .tasks
                .iter()
                .flat_map(|task| &task.needs)
                .filter_map(|need| match need {
                    PlanNeed::ThreadId(id) => Some(id.as_str()),
                    PlanNeed::Key(_) => None,
                })
                .collect();
            for id in existing {
                let history = self.read_thread(board, caller, id).await?;
                let task = history.task.as_ref().ok_or(TaskError::InvalidDependencies)?;
                ensure!(
                    task.status() != &TaskStatus::Canceled && history.root().is_some_and(|root| !root.is_deleted()),
                    TaskError::InvalidDependencies
                );
                if task.status() == &TaskStatus::Completed {
                    completed.insert(id);
                }
            }

            let mut batch = Vec::new();
            if !state.channels().contains(&input.channel) {
                let event = state.decide(&BoardAction::CreateChannel {
                    path: input.channel.clone(),
                })?;
                batch.push(Append::encoded(
                    format!("trogonai.board.v1.events.{board}.board.{board}"),
                    event.event_type()?,
                    event.encode()?,
                ));
            }
            for (task, thread) in input.tasks.iter().zip(&receipt.threads) {
                let needs: BTreeSet<_> = task
                    .needs
                    .iter()
                    .map(|need| match need {
                        PlanNeed::ThreadId(id) => id.clone(),
                        PlanNeed::Key(key) => receipt.threads[keys[key.as_str()]].clone(),
                    })
                    .collect();
                let satisfied = needs
                    .iter()
                    .filter(|need| completed.contains(need.as_str()))
                    .cloned()
                    .collect::<BTreeSet<_>>();
                let mut content = task.content.clone();
                ensure!(
                    content.blocks.is_empty(),
                    crate::InvalidRequest("Vercel schema blocks belong in Markdown")
                );
                self.board_schemas.check_markdown(board, &content.markdown).await?;
                content.attachments = self
                    .attachments_for_message(board, caller, &input.channel, &task.attachments)
                    .await?;
                let command = ThreadCommand {
                    actor: actor.clone(),
                    actor_profile: caller.actor_profile(),
                    actor_is_workload: matches!(caller.access.principal, Principal::Workload(_)),
                    can_write_locked: false,
                    thread_id: thread.clone(),
                    idempotency_key: None,
                    action: ThreadAction::StartVercelTask {
                        root: Some(VercelTaskRoot {
                            channel: input.channel.as_str().into(),
                            content,
                            labels: task.labels.clone(),
                            no_sync: task.no_sync,
                        }),
                        start: VercelTaskStart {
                            needs,
                            completed: satisfied,
                            assignee: task.assignee.clone(),
                            claim: None,
                        },
                    },
                };
                for event in ThreadState::default().decide(&command)? {
                    batch.push(Append::new(
                        format!("trogonai.board.v1.events.{board}.thread.{thread}"),
                        event.change.kind(),
                        &event,
                    )?);
                }
            }
            batch.push(Append::new(subject.clone(), "task.batch_created", &receipt)?);
            match self.append_batch_at(head, &actor, &batch).await {
                Ok(true) => return Ok(receipt),
                Ok(false) => continue,
                Err(error) => {
                    if let Some(existing) = self.read_batch_receipt(&subject).await? {
                        ensure!(existing.request == receipt.request, ThreadError::KeyConflict);
                        return Ok(existing);
                    }
                    return Err(error);
                }
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }
}
