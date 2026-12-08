use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, Permission, Principal},
    reservation::ClaimAction,
    task::{TaskError, VercelTaskStart},
    thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadError, ThreadState, VercelTaskRoot},
};

use buffa::Message;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use trogonai_proto::board::threads::v1::{
    BatchItemPlan, TaskBatchItem, TaskBatchManifest, TaskBatchReservationAttempt,
};
use ulid::Ulid;

use super::{PlanNeed, plan::order};
use crate::{
    Store,
    access::{AccessError, Caller},
    attachments::AttachmentClaims,
    board_id,
};

mod admission;
mod constants;
mod journal;
mod manifest;
#[cfg(all(test, feature = "test-support"))]
mod test_hook;
use admission::{BatchAdmissionError, Cancellation};
use constants::ADMISSION_TIMEOUT_MS;

#[derive(Serialize)]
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quarantined_item_indexes: Vec<u32>,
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

mod quarantine;

impl Store {
    pub async fn vercel_batch_receipt(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<Option<VercelBatchReceipt>> {
        self.finish_batch(board, &receipt_subject(board, &caller.actor(), Some(id))?)
            .await
    }

    pub async fn create_vercel_batch(
        &self,
        board: &str,
        caller: &Caller,
        input: VercelBatch,
    ) -> Result<VercelBatchReceipt> {
        let subject = self.accept_vercel_batch(board, caller, input).await?;
        self.finish_batch(board, &subject)
            .await?
            .ok_or_else(|| anyhow::anyhow!("accepted task batch is missing"))
    }

    async fn accept_vercel_batch(&self, board: &str, caller: &Caller, input: VercelBatch) -> Result<String> {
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

        let attempt_id = Ulid::new().to_string().to_lowercase();
        let mut manifest = TaskBatchManifest {
            chunk_count: None,
            plan_digest: None,
            items: Vec::new(),
            quarantined_item_indexes: Vec::new(),
            reservation_attempt_id: Some(attempt_id.clone()),
            channel: input.channel.as_str().to_owned(),
            request: input.request.clone(),
            thread_ids: input
                .tasks
                .iter()
                .map(|_| {
                    #[cfg(all(test, feature = "test-support"))]
                    if let Ok(root) = crate::issues::admission::TEST_ROOT.try_with(Clone::clone) {
                        return root;
                    }
                    format!("thr-{}", Ulid::new().to_string().to_lowercase())
                })
                .collect(),
        };
        let request_digest = Sha256::digest(serde_json::to_vec(&(
            &actor,
            &input.channel,
            &input.request,
            &input.tasks,
        ))?)
        .to_vec();
        let mut attempt = TaskBatchReservationAttempt {
            plan_inputs: Default::default(),
            attempt_id,
            deadline_ms: crate::clock::clock_ms()?.saturating_add(ADMISSION_TIMEOUT_MS),
            manifest: manifest.clone().into(),
        };
        let proposed_id = attempt.attempt_id.clone();
        let mut recorded = false;
        let mut reserved = false;
        for _ in 0..10 {
            if let Some(existing) = self.batch_decision(&subject).await? {
                ensure!(
                    !recorded || existing.manifest.reservation_attempt_id == manifest.reservation_attempt_id,
                    BatchAdmissionError::Cancelled
                );
                ensure!(existing.manifest.request == manifest.request, ThreadError::KeyConflict);
                return Ok(subject);
            }
            if let Some((prior, cancelled)) = self.batch_attempt(&subject).await? {
                if cancelled && prior.attempt_id == attempt.attempt_id {
                    return Err(BatchAdmissionError::Cancelled.into());
                }
                if !cancelled {
                    if !recorded {
                        let now = crate::clock::clock_ms()?;
                        if now >= prior.deadline_ms {
                            self.cancel_batch_attempt(board, &subject, &prior, Cancellation::ExpiredAt(now))
                                .await?;
                            continue;
                        }
                    }
                    // Older starts have no full-plan digest. A partial chunk sequence cannot prove identity.
                    if !recorded && prior.manifest.plan_digest.is_none() {
                        let last = self.stream().get_last_raw_message_by_subject(&subject).await?;
                        ensure!(
                            !last
                                .headers
                                .get(trogon_decider_nats::TROGON_EVENT_TYPE)
                                .is_some_and(|kind| kind.as_str() == constants::CHUNK),
                            ThreadError::KeyConflict
                        );
                    }
                    ensure!(prior.manifest.request == manifest.request, ThreadError::KeyConflict);
                    ensure!(
                        prior.manifest.channel == input.channel.as_str()
                            && prior.manifest.thread_ids.len() == input.tasks.len(),
                        ThreadError::KeyConflict
                    );
                    if recorded && prior.attempt_id != attempt.attempt_id {
                        return Err(BatchAdmissionError::Cancelled.into());
                    }
                    if let Some(inputs) = prior.plan_inputs.as_option() {
                        ensure!(inputs.request_digest == request_digest, ThreadError::KeyConflict);
                    }
                    manifest = (*prior.manifest).clone();
                    attempt = prior;
                    recorded = true;
                }
            }
            let items = match self
                .validated_batch_items(board, caller, &input, &keys, &manifest)
                .await
            {
                Ok(batch) => batch,
                Err(error) => {
                    if recorded && attempt.attempt_id == proposed_id {
                        self.cancel_batch_attempt(board, &subject, &attempt, Cancellation::Rejected)
                            .await?;
                        if self.batch_decision(&subject).await?.is_some_and(|decision| {
                            decision.manifest.reservation_attempt_id == manifest.reservation_attempt_id
                        }) {
                            return Ok(subject);
                        }
                    }
                    return Err(error);
                }
            };
            let mut plan = BatchItemPlan { items };
            if let Some(inputs) = attempt.plan_inputs.as_option() {
                let completed: BTreeSet<_> = inputs.completed.iter().collect();
                for item in &mut plan.items {
                    item.completed = item
                        .needs
                        .iter()
                        .filter(|need| completed.contains(need))
                        .cloned()
                        .collect();
                    item.actor_profile = inputs.actor_profile.clone();
                }
            } else if !recorded {
                let completed: BTreeSet<_> = plan
                    .items
                    .iter()
                    .flat_map(|item| item.completed.iter().cloned())
                    .collect();
                attempt.plan_inputs = trogonai_proto::board::threads::v1::TaskBatchPlanInputs {
                    request_digest: request_digest.clone(),
                    completed: completed.into_iter().collect(),
                    actor_profile: caller.actor_profile().into(),
                }
                .into();
            }
            let digest = Sha256::digest(plan.encode_to_vec()).to_vec();
            if recorded {
                ensure!(
                    attempt.manifest.plan_digest.as_ref().is_none_or(|held| held == &digest),
                    ThreadError::KeyConflict
                );
            } else {
                manifest.plan_digest = Some(digest);
                attempt.manifest = manifest.clone().into();
                match self.start_batch_attempt(board, &subject, &attempt).await {
                    Ok(()) => recorded = true,
                    Err(error)
                        if matches!(
                            error.downcast_ref::<BatchAdmissionError>(),
                            Some(BatchAdmissionError::Conflict | BatchAdmissionError::Accepted)
                        ) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            if !reserved {
                #[cfg(all(test, feature = "test-support"))]
                test_hook::synchronize(test_hook::Point::Acquire).await;
                if let Err(error) = self.batch_claims(board, &subject, &attempt, ClaimAction::Acquire).await {
                    if matches!(
                        error.downcast_ref::<BatchAdmissionError>(),
                        Some(BatchAdmissionError::Taken)
                    ) {
                        self.cancel_batch_attempt(board, &subject, &attempt, Cancellation::Rejected)
                            .await?;
                    }
                    return Err(error);
                }
                reserved = true;
                continue;
            }
            #[cfg(all(test, feature = "test-support"))]
            test_hook::synchronize(test_hook::Point::Accept).await;
            manifest.plan_digest = None;
            manifest.items = plan.items;
            match self.accept_batch_manifest(board, &subject, &manifest).await {
                Ok(()) => return Ok(subject),
                Err(error) => {
                    if let Some(existing) = self.batch_decision(&subject).await? {
                        ensure!(
                            !recorded || existing.manifest.reservation_attempt_id == manifest.reservation_attempt_id,
                            BatchAdmissionError::Cancelled
                        );
                        ensure!(existing.manifest.request == manifest.request, ThreadError::KeyConflict);
                        return Ok(subject);
                    }
                    return Err(error);
                }
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }
    async fn validated_batch_items(
        &self,
        board: &str,
        caller: &Caller,
        input: &VercelBatch,
        keys: &BTreeMap<&str, usize>,
        manifest: &TaskBatchManifest,
    ) -> Result<Vec<TaskBatchItem>> {
        let actor = caller.actor();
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
            let task = history.task().ok_or(TaskError::InvalidDependencies)?;
            ensure!(
                !task.status().is_canceled() && history.root().is_some_and(|root| !root.is_deleted()),
                TaskError::InvalidDependencies
            );
            if task.status().is_completed() {
                completed.insert(id);
            }
        }

        let mut batch = Vec::new();
        // Listing follows creation order, so the threads are staged in the order the caller gave.
        for (task, thread) in input.tasks.iter().zip(&manifest.thread_ids) {
            let needs: BTreeSet<_> = task
                .needs
                .iter()
                .map(|need| match need {
                    PlanNeed::ThreadId(id) => id.clone(),
                    PlanNeed::Key(key) => manifest.thread_ids[keys[key.as_str()]].clone(),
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
            let item = TaskBatchItem {
                thread_id: thread.clone(),
                request_key: task.key.clone().unwrap_or_else(|| thread.clone()),
                actor: actor.clone(),
                actor_profile: caller.actor_profile().into(),
                actor_is_workload: matches!(caller.access.principal, Principal::Workload(_)),
                content: content.into(),
                labels: task.labels.clone().into(),
                no_sync: task.no_sync,
                needs: needs.into_iter().collect(),
                completed: satisfied.into_iter().collect(),
                assignee: task.assignee.clone(),
            };
            ThreadState::default().decide(&item_command(&item, &manifest.channel, None))?;
            batch.push(item);
        }
        Ok(batch)
    }
}

fn item_command(item: &TaskBatchItem, channel: &str, key: Option<String>) -> ThreadCommand {
    ThreadCommand {
        actor: item.actor.clone(),
        actor_profile: item.actor_profile.clone().into_option(),
        actor_is_workload: item.actor_is_workload,
        can_write_locked: false,
        thread_id: item.thread_id.clone(),
        idempotency_key: key,
        action: ThreadAction::StartVercelTask {
            root: Some(VercelTaskRoot {
                channel: channel.into(),
                content: (*item.content).clone(),
                labels: (*item.labels).clone(),
                no_sync: item.no_sync,
            }),
            start: VercelTaskStart {
                needs: item.needs.iter().cloned().collect(),
                completed: item.completed.iter().cloned().collect(),
                assignee: item.assignee.clone(),
                claim: None,
            },
        },
    }
}
