use crate::{Family, Store};
use anyhow::{Context, Result};
use board_domain::{
    artifact::task_outputs::{SaveTaskOutputs, SaveTaskOutputsError},
    thread::ThreadEvent,
};
use trogon_decider_runtime::{ConflictRetryLimit, Headers};
use trogonai_board_threads_proto::threads::{TaskEventCase, v1::TaskOutputIntent};

pub(super) fn output_intent(event: &ThreadEvent) -> Option<&TaskOutputIntent> {
    match event.change()?.task_event()?.case()? {
        TaskEventCase::Completed(completed) => completed.outputs.as_option(),
        _ => None,
    }
}

impl Store {
    pub(crate) async fn materialize_task_outputs(&self, board: &str, event: &ThreadEvent) -> Result<Option<Vec<u64>>> {
        let numbers = self.materialize_output_records(board, event).await?;
        self.reconcile_output_work(board, event).await?;
        Ok(numbers)
    }

    pub(crate) async fn materialize_output_records(
        &self,
        board: &str,
        event: &ThreadEvent,
    ) -> Result<Option<Vec<u64>>> {
        let Some(intent) = output_intent(event) else {
            return Ok(None);
        };
        let task = event.task().context("missing completed task")?;
        let proof = task.completion.as_option().context("missing task completion proof")?;
        if self.deletions.deleted(board, &intent.issue_id).await? {
            return Ok(None);
        }
        Ok(Some(self.save_task_outputs(board, event, intent, proof.epoch).await?))
    }

    pub(crate) async fn reconcile_output_work(&self, board: &str, event: &ThreadEvent) -> Result<()> {
        let Some(intent) = output_intent(event) else {
            return Ok(());
        };
        let task = event.task().context("missing completed task")?;
        for issue in &intent.linked_issue_ids {
            self.reconcile_work_link(
                board,
                issue,
                &super::work::task_for_thread(&event.thread_id)?,
                &event.actor,
                Some(task),
            )
            .await?;
        }
        Ok(())
    }

    async fn save_task_outputs(
        &self,
        board: &str,
        event: &ThreadEvent,
        intent: &TaskOutputIntent,
        epoch: u64,
    ) -> Result<Vec<u64>> {
        let command = SaveTaskOutputs {
            stream_id: format!("artifacts-{}", intent.issue_id),
            issue_id: intent.issue_id.clone(),
            task_id: super::work::task_for_thread(&event.thread_id)?,
            epoch,
            actor: event.actor.clone(),
            now_ms: intent.created_at_ms,
            outputs: intent
                .outputs
                .iter()
                .map(|output| {
                    (
                        format!("art_{}", ulid::Ulid::generate().to_string().to_lowercase()),
                        output.clone(),
                    )
                })
                .collect(),
        };
        let adapter = self.aggregate(board, Family::Artifacts)?;
        let result = self
            .snapshot(board)
            .command(&adapter, &command)
            .with_headers(Headers::from_entries([("actor", command.actor.as_str())])?)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await;
        match result {
            Ok(result) => {
                let (_, events, _) = result.into_parts();
                let receipt = events
                    .into_iter()
                    .next_back()
                    .and_then(|event| event.task_outputs.into_option())
                    .context("missing saved task output receipt")?;
                Ok(receipt.numbers)
            }
            Err(error) => {
                let error = anyhow::Error::new(error);
                match error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<SaveTaskOutputsError>())
                {
                    Some(SaveTaskOutputsError::Applied(numbers)) => Ok(numbers.clone()),
                    _ => Err(error),
                }
            }
        }
    }
}
