use super::{
    work::{WorkKind, WorkState},
    *,
};
use board_domain::{
    artifact::{self, ArtifactKind, NewArtifact},
    board::Principal,
    task::{TaskCommand, TaskStatusCase},
    task_completion::CompleteTaskWithOutputs,
};
use trogonai_proto::board::threads::v1::TaskOutputIntent;

use async_nats::jetstream::stream::RawMessageErrorKind;
#[derive(Deserialize)]
struct CompletedOutputs {
    issue: String,
    principal: Principal,
    digest: [u8; 32],
    numbers: Vec<u64>,
}

mod materialize;
use materialize::output_intent;

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?)
}

impl Store {
    pub async fn complete_task_with_artifacts(
        &self,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        task_id: &str,
        epoch: u64,
        outputs: Vec<NewArtifact>,
    ) -> Result<Vec<u64>> {
        crate::thread_id(task_id)?;
        ensure!(
            epoch != 0
                && !outputs.is_empty()
                && outputs.len() <= 8
                && outputs.iter().map(|o| o.body.len()).sum::<usize>() <= 256 * 1024,
            IssueError::Invalid("expected one to eight outputs totaling at most 256 KiB")
        );
        let mut names = BTreeSet::new();
        for output in &outputs {
            artifact::validate_content(output)?;
            ensure!(
                matches!(
                    output.kind,
                    ArtifactKind::Generic | ArtifactKind::Plan | ArtifactKind::EmbeddedHtml
                ) && names.insert(&output.name),
                IssueError::Invalid("unsupported output kind or duplicate name")
            );
        }
        let actor = caller.actor();
        for _ in 0..10 {
            let book = self.issue_book(board).await?;
            let issue = book.get(issue_id)?;
            let task = self.read_thread(board, caller, task_id).await?;
            ensure!(
                task.root().is_some_and(|message| !message.is_deleted()),
                IssueError::Missing
            );
            let grants = self.board_state(board).await?;
            let rights = grants.resolve(&caller.access, &issue.data.channel).permissions;
            ensure!(rights.contains(&Permission::Read), IssueError::Missing);
            let task_channel = task.channel.as_deref().ok_or(IssueError::Missing)?.parse()?;
            let task_rights = grants.resolve(&caller.access, &task_channel).permissions;
            ensure!(
                rights.contains(&Permission::Post) && task_rights.contains(&Permission::Post),
                AccessError::Denied
            );
            ensure!(
                !task.conversation.locked || task_rights.contains(&Permission::Manage),
                AccessError::Denied
            );
            let links = book.work.get(task_id).ok_or(IssueError::Missing)?;
            let link = links.get(&issue.id).ok_or(IssueError::Missing)?;
            ensure!(
                link.kind == WorkKind::Execution && link.assignee == caller.access.principal,
                AccessError::Denied
            );
            let claimed_epoch = task
                .task()
                .is_some_and(|t| t.status().is_claimed() && t.attempts() == epoch);
            if !claimed_epoch {
                let subject = format!("trogonai.board.v1.events.{board}.task_outputs.{task_id}-{epoch}");
                match self.stream.get_last_raw_message_by_subject(&subject).await {
                    Ok(record) => {
                        let prior: CompletedOutputs = serde_json::from_slice(&record.payload)?;
                        ensure!(
                            prior.issue == issue.id
                                && prior.principal == caller.access.principal
                                && prior.digest == artifact::legacy_json::outputs_digest(&outputs)?,
                            IssueError::RevisionConflict
                        );
                        self.reconcile_task_work(board, task_id, &actor).await?;
                        return Ok(prior.numbers);
                    }
                    Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if !claimed_epoch && let Some(prior) = self.accepted_output_event(board, task_id, epoch).await? {
                let intent = output_intent(&prior).context("missing task output intent")?;
                ensure!(
                    prior.actor == actor
                        && prior.actor_is_workload == Some(matches!(caller.access.principal, Principal::Workload(_)))
                        && intent.issue_id == issue.id
                        && intent.outputs == outputs,
                    IssueError::RevisionConflict
                );
                let numbers = self
                    .materialize_task_outputs(board, &prior)
                    .await?
                    .ok_or(IssueError::Missing)?;
                return Ok(numbers);
            }
            ensure!(link.state == WorkState::Active, IssueError::RevisionConflict);
            let complete = TaskCommand::Complete { epoch };
            self.authorize_work_finish(board, caller, task_id, &complete).await?;
            let decision_time = now_ms()?;
            let now = now_ms()?;
            ensure!(
                matches!(task.task().map(|t| t.status().case()), Some(Some(TaskStatusCase::Claimed(claimed))) if claimed.lease.as_option().is_some_and(|lease| lease.expires_at_ms > now)),
                board_domain::task::TaskError::StaleLease
            );
            let command = CompleteTaskWithOutputs {
                command: ThreadCommand {
                    thread_id: task_id.into(),
                    actor: actor.clone(),
                    actor_profile: None,
                    actor_is_workload: matches!(caller.access.principal, Principal::Workload(_)),
                    can_write_locked: task_rights.contains(&Permission::Manage),
                    idempotency_key: None,
                    action: ThreadAction::Task {
                        command: complete,
                        now_ms: decision_time,
                    },
                },
                outputs: TaskOutputIntent {
                    issue_id: issue.id.clone(),
                    created_at_ms: decision_time,
                    linked_issue_ids: links
                        .values()
                        .filter(|link| link.state == WorkState::Active)
                        .map(|link| link.issue_id.clone())
                        .collect(),
                    outputs: outputs.clone(),
                },
            };
            let Some(event) = self.commit_task_completion(board, &command).await? else {
                continue;
            };
            let numbers = self
                .materialize_task_outputs(board, &event)
                .await?
                .ok_or(IssueError::Missing)?;
            return Ok(numbers);
        }
        Err(IssueError::RevisionConflict.into())
    }

    /// Commits the completion on the task's thread subject.
    ///
    /// Returns `None` when another writer moved the thread first, so the caller
    /// gathers its inputs again and either replays the accepted completion or
    /// reports the conflict. A rejected decision counts as such a move when a
    /// completion with outputs for the command's epoch already landed: a
    /// concurrent retry of the same completion committed between the caller's
    /// read and this decision, and the caller replays its receipt.
    pub(super) async fn commit_task_completion(
        &self,
        board: &str,
        command: &CompleteTaskWithOutputs,
    ) -> Result<Option<ThreadEvent>> {
        let adapter = self.aggregate(board, Family::Thread)?;
        let snapshots = self.snapshot(board);
        let execution = snapshots
            .command(&adapter, command)
            .with_headers(Headers::from_entries([
                ("board", board),
                ("actor", command.command.actor.as_str()),
            ])?);
        match Box::pin(execution.execute()).await {
            Ok(result) => Ok(Some(result.events.first().clone())),
            Err(CommandError::Append(error))
                if StreamAppend::<str>::classify_append_failure(&adapter, &error) == AppendFailure::WriteConflict =>
            {
                Ok(None)
            }
            Err(CommandError::PreconditionConflict(_)) => Ok(None),
            Err(CommandError::Decide(error)) => {
                if let ThreadAction::Task {
                    command: TaskCommand::Complete { epoch },
                    ..
                } = &command.command.action
                    && self
                        .accepted_output_event(board, &command.command.thread_id, *epoch)
                        .await?
                        .is_some()
                {
                    return Ok(None);
                }
                Err(error.into())
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn accepted_output_event(&self, board: &str, task_id: &str, epoch: u64) -> Result<Option<ThreadEvent>> {
        let adapter = self.aggregate(board, Family::Thread)?;
        let mut from = ReadFrom::Beginning;
        loop {
            let page = adapter
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: task_id,
                        from,
                    },
                    crate::snapshot::PAGE.get(),
                )
                .await?;
            let last = page.events.last().map(|record| record.stream_position);
            for record in page.events {
                if let Some(event) = record.decode::<ThreadEvent>()?.into_decoded()
                    && output_intent(&event).is_some()
                    && event
                        .task()
                        .and_then(|task| task.completion.as_option())
                        .is_some_and(|proof| proof.epoch == epoch)
                {
                    return Ok(Some(event));
                }
            }
            let Some(last) = last.filter(|last| Some(*last) != page.current_position) else {
                return Ok(None);
            };
            from = ReadFrom::after(last)?;
        }
    }
}

#[cfg(all(test, feature = "test-support"))]
mod completion_race_tests;
#[cfg(test)]
mod tests;
