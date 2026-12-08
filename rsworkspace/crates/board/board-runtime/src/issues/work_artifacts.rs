use super::{
    last,
    work::{WorkKind, WorkState},
    *,
};
use crate::batch::Append;
use board_domain::{
    artifact::{
        ArtifactCommand, ArtifactEvent, ArtifactKind, ArtifactOutcomeCase, ArtifactRequest, Artifacts, NewArtifact,
    },
    board::Principal,
    task::{TaskCommand, TaskStatusCase},
};

#[derive(Serialize, Deserialize)]
struct CompletedOutputs {
    issue: String,
    principal: Principal,
    digest: [u8; 32],
    numbers: Vec<u64>,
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
            ensure!(
                matches!(
                    output.kind,
                    ArtifactKind::Generic | ArtifactKind::Plan | ArtifactKind::EmbeddedHtml
                ) && names.insert(&output.name),
                IssueError::Invalid("unsupported output kind or duplicate name")
            );
        }
        let actor = caller.actor();
        let digest = outputs_digest(&outputs)?;
        let subject = format!("trogonai.board.v1.events.{board}.task_outputs.{task_id}-{epoch}");
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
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
            let link = book
                .work
                .get(task_id)
                .and_then(|links| links.get(&issue.id))
                .ok_or(IssueError::Missing)?;
            ensure!(
                link.kind == WorkKind::Execution && link.assignee == caller.access.principal,
                AccessError::Denied
            );
            if let Some(prior) = last::<CompletedOutputs>(&self.stream, subject.clone()).await? {
                ensure!(
                    prior.issue == issue.id && prior.principal == caller.access.principal && prior.digest == digest,
                    IssueError::RevisionConflict
                );
                self.reconcile_task_work(board, task_id, &actor).await?;
                return Ok(prior.numbers);
            }
            ensure!(link.state == WorkState::Active, IssueError::RevisionConflict);
            let complete = TaskCommand::Complete { epoch };
            self.authorize_work_finish(board, caller, task_id, &complete).await?;
            let now = || -> Result<u64> { Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?) };
            let now_ms = now()?;
            let command = ThreadCommand {
                thread_id: task_id.into(),
                actor: actor.clone(),
                actor_profile: None,
                actor_is_workload: matches!(caller.access.principal, Principal::Workload(_)),
                can_write_locked: task_rights.contains(&Permission::Manage),
                idempotency_key: None,
                action: ThreadAction::Task {
                    command: complete,
                    now_ms,
                },
            };
            let completion = task.decide(&command)?;
            let stream_id = format!("artifacts-{}", issue.id);
            let mut state = self
                .state::<Artifacts, ArtifactEvent>(board, Family::Artifacts, &stream_id)
                .await?;
            let issue_home = self.issue_storage_home(board, &issue.id).await?;
            let task_home = self.issue_storage_home(board, task_id).await?;
            let artifact_subject = format!("trogonai.board.v1.events.{issue_home}.artifacts.{stream_id}");
            let thread_subject = format!("trogonai.board.v1.events.{task_home}.thread.{task_id}");
            let mut batch = Vec::new();
            let mut numbers = Vec::new();
            for output in &outputs {
                let cmd = ArtifactCommand {
                    stream_id: stream_id.clone(),
                    issue_id: issue.id.clone(),
                    new_id: format!("art-{}", ulid::Ulid::new().to_string().to_lowercase()),
                    request: ArtifactRequest::Create(output.clone()),
                    actor: actor.clone(),
                    now_ms,
                    receipt: None,
                };
                let (next, events) = trogon_decider::evaluate_decision(state, &cmd)?;
                state = next;
                for event in events.iter() {
                    let Some(ArtifactOutcomeCase::Saved(artifact)) =
                        event.outcome.as_option().and_then(|outcome| outcome.outcome.as_ref())
                    else {
                        anyhow::bail!("unexpected artifact outcome");
                    };
                    numbers.push(artifact.number);
                    batch.push(Append::encoded(
                        artifact_subject.clone(),
                        event.event_type()?,
                        EventEncode::encode(event)?,
                    ));
                }
            }
            for event in &completion {
                batch.push(Append::encoded(
                    thread_subject.clone(),
                    event.event_type()?,
                    event.encode()?,
                ));
            }
            batch.push(Append::new(
                subject.clone(),
                "task.outputs_attached",
                &CompletedOutputs {
                    issue: issue.id.clone(),
                    principal: caller.access.principal.clone(),
                    digest,
                    numbers: numbers.clone(),
                },
            )?);
            let now = now()?;
            ensure!(
                matches!(task.task().map(|t| t.status().case()), Some(Some(TaskStatusCase::Claimed(claimed))) if claimed.lease.as_option().is_some_and(|lease| lease.expires_at_ms > now)),
                board_domain::task::TaskError::StaleLease
            );
            if self.append_batch_at(head, &actor, &batch).await? {
                self.reconcile_task_work(board, task_id, &actor).await?;
                return Ok(numbers);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}

/// Digest of a task's completion outputs so a retried completion can be recognized.
fn outputs_digest(outputs: &[NewArtifact]) -> Result<[u8; 32]> {
    Ok(board_domain::artifact::legacy_json::outputs_digest(outputs)?)
}

#[cfg(test)]
mod tests;
