use super::*;
use board_domain::{
    board::Principal,
    task::{Task, TaskCommand, TaskStatusCase, WorkDisposition},
};

pub use super::{LinkRequest, LinkedWork, WorkKind, WorkState};

pub(super) fn task_thread(task_id: &str) -> Result<String> {
    board_domain::board::task_thread_id(task_id).ok_or_else(|| crate::InvalidRequest("invalid task ID").into())
}

pub(super) fn task_for_thread(thread: &str) -> Result<String> {
    board_domain::board::thread_task_id(thread).ok_or_else(|| crate::InvalidRequest("invalid thread ID").into())
}

fn write_event(
    book: &Book,
    issue: &Issue,
    status: Option<IssueStatus>,
    actor: &str,
    mut link: LinkedWork,
) -> Result<IssueEvent> {
    let now: u64 = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
    let (updated, kind) = match status {
        Some(status) if status != issue.data.status => {
            let resolved = super::workflow::resolve_transition(book, issue, &[IssueChange::Status(status)], now)?;
            let mut next = issue.apply(&resolved.changes, now)?;
            next.workflow_step_id = resolved.step_id;
            let kind = if next.is_open() {
                Kind::StatusChanged
            } else {
                Kind::Closed
            };
            (next, kind)
        }
        _ => {
            let mut next = issue.clone();
            next.revision = next
                .revision
                .checked_add(1)
                .ok_or(IssueError::Invalid("issue revision overflow"))?;
            next.updated_at_ms = now.max(next.updated_at_ms);
            (next, Kind::Updated)
        }
    };
    link.issue_revision = updated.revision;
    Ok(IssueEvent {
        status_change: board_domain::issue_status::StatusChange::capture_with_steps(
            Some(issue),
            &updated,
            book.issue_step_descriptor(issue),
            book.issue_step_descriptor(&updated),
        ),
        uploads: Vec::new(),
        issue: updated,
        kind,
        actor: actor.to_owned(),
        work: Some(Box::new(link)),
        receipt: None,
        approval: None,
        duplicate_change: None,
        triage: None,
    })
}

impl Store {
    #[cfg(feature = "test-support")]
    pub fn interrupt_after_link_commit(&mut self) {
        self.skip_link_reconcile = true;
    }

    pub async fn list_issue_work(&self, board: &str, caller: &Caller, id: &str) -> Result<Vec<LinkedWork>> {
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let issue = book.get(id)?;
        ensure!(
            can_read(&grants, &caller.access, &issue.data.channel),
            IssueError::Missing
        );
        let mut visible = Vec::new();
        for link in book.work.values().filter_map(|links| links.get(&issue.id)) {
            let thread = self.thread_state(board, &task_thread(&link.task_id)?).await?;
            if let Some(channel) = thread.channel.as_deref()
                && thread.root().is_some_and(|r| !r.is_deleted())
                && can_read(&grants, &caller.access, &channel.parse()?)
            {
                visible.push(link.clone());
            }
        }
        Ok(visible)
    }

    pub async fn link_issue_work<F, Fut>(
        &self,
        board: &str,
        caller: &Caller,
        request: LinkRequest<'_>,
        verify: F,
    ) -> Result<LinkedWork>
    where
        F: Fn(ChannelPath, ChannelPath, String) -> Fut + Sync,
        Fut: std::future::Future<Output = Result<Caller>> + Send,
    {
        for _ in 0..10 {
            let grants = self.board_state(board).await?;
            let (book, at) = self.issue_book_at(board).await?;
            let issue = book.get(request.issue_id)?;
            ensure!(
                can_read(&grants, &caller.access, &issue.data.channel),
                IssueError::Missing
            );
            ensure!(can_edit(&grants, caller, issue), AccessError::Denied);
            let thread = self.read_thread(board, caller, &task_thread(request.task_id)?).await?;
            let task = thread.task().ok_or(IssueError::Invalid("work link requires a task"))?;
            ensure!(thread.root().is_some_and(|r| !r.is_deleted()), IssueError::Missing);
            if let Some(link) = book.work.get(request.task_id).and_then(|links| links.get(&issue.id)) {
                ensure!(
                    link.closes_issue == request.closes_issue && link.kind == request.kind,
                    IssueError::RevisionConflict
                );
                if link.state == WorkState::Active {
                    self.reconcile_work_link(board, &issue.id, request.task_id, &caller.actor(), None)
                        .await?;
                }
                return Ok(link.clone());
            }
            ensure!(issue.revision == request.if_revision, IssueError::RevisionConflict);
            ensure!(
                issue.is_open(),
                IssueError::Invalid("cannot link work to a closed issue")
            );
            ensure!(
                !matches!(
                    task.status().case(),
                    Some(TaskStatusCase::Completed(_) | TaskStatusCase::Failed(_) | TaskStatusCase::Canceled(_))
                ),
                IssueError::Invalid("cannot link terminal work")
            );
            let assignee = task
                .assignee()
                .ok_or(IssueError::Invalid("linked work requires an assigned task"))?;
            let task_channel = thread.channel.as_deref().context("task channel missing")?.parse()?;
            let target = verify(issue.data.channel.clone(), task_channel, assignee.into()).await?;
            ensure!(
                target.actor() == assignee
                    && (!task.workload_only() || matches!(target.access.principal, Principal::Workload(_))),
                IssueError::Invalid("task assignee identity changed")
            );
            let principal = target.access.principal;
            if task.status().is_claimed() {
                ensure!(
                    task.lease_is_workload == Some(matches!(principal, Principal::Workload(_))),
                    IssueError::Invalid("current claim does not match the linked principal")
                );
            }
            if let Some(links) = book.work.get(request.task_id) {
                ensure!(
                    links
                        .values()
                        .filter(|link| link.state == WorkState::Active)
                        .all(|link| link.kind == request.kind && link.assignee == principal),
                    IssueError::Invalid("task already linked with another role or assignee")
                );
            }
            if self.thread_state(board, &issue.thread_id).await?.conversation().locked {
                ensure!(
                    grants
                        .resolve(&caller.access, &issue.data.channel)
                        .permissions
                        .contains(&Permission::Manage),
                    AccessError::Denied
                );
            }
            let link = LinkedWork {
                issue_id: issue.id.clone(),
                task_id: request.task_id.into(),
                kind: request.kind,
                closes_issue: request.closes_issue,
                assignee: principal,
                assignee_actor: assignee.into(),
                state: WorkState::Active,
                requested_by: caller.actor(),
                issue_revision: issue.revision,
                completed_epoch: None,
            };
            let status = (request.kind == WorkKind::Review).then_some(IssueStatus::InReview);
            let event = write_event(&book, issue, status, &caller.actor(), link)?;
            let ledger = event.ledger_event().map_err(IssueError::from)?;
            let prepared = Prepared { event: ledger };
            if self.commit_at(board, &prepared, &event.actor, at).await? {
                #[cfg(feature = "test-support")]
                if self.skip_link_reconcile {
                    anyhow::bail!("interrupted after link commit");
                }
                // The guard covers the ledger, not the task's thread. A task that finished after the
                // read above saw no link to reconcile, so settle the new link against the task now.
                // Reconciling is guarded by the ledger, so a concurrent reconcile lands only once.
                self.reconcile_work_link(board, &issue.id, request.task_id, &caller.actor(), None)
                    .await?;
                return Ok(*event.work.context("missing work link")?);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }

    pub(crate) async fn authorize_work_finish(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        command: &TaskCommand,
    ) -> Result<()> {
        let book = self.issue_book(board).await?;
        let grants = self.board_state(board).await?;
        let links = book.work.get(&task_for_thread(id)?);
        let review = matches!(command, TaskCommand::FinishReview { .. });
        if review {
            ensure!(
                links.is_some_and(|links| links
                    .values()
                    .any(|l| l.kind == WorkKind::Review && l.assignee == caller.access.principal)),
                AccessError::Denied
            );
        }
        for link in links
            .into_iter()
            .flat_map(|links| links.values())
            .filter(|l| l.state == WorkState::Active)
        {
            ensure!(caller.access.principal == link.assignee, AccessError::Denied);
            let issue = book.get(&link.issue_id)?;
            let rights = grants.resolve(&caller.access, &issue.data.channel).permissions;
            ensure!(
                rights.contains(&Permission::Read) && rights.contains(&Permission::Post),
                AccessError::Denied
            );
            if self.thread_state(board, &issue.thread_id).await?.conversation().locked {
                ensure!(rights.contains(&Permission::Manage), AccessError::Denied);
            }
            ensure!(
                review == (link.kind == WorkKind::Review),
                IssueError::Invalid("finish review work with an explicit decision")
            );
        }
        Ok(())
    }

    pub(crate) async fn linked_task_claims(
        &self,
        board: &str,
        ids: &[String],
        actor: &str,
        workload: bool,
    ) -> Result<BTreeSet<String>> {
        let book = self.issue_book(board).await?;
        Ok(ids
            .iter()
            .filter(|id| {
                board_domain::board::thread_task_id(id)
                    .and_then(|task| book.work.get(&task))
                    .is_some_and(|items| {
                        items.values().any(|link| {
                            link.state == WorkState::Active
                                && (link.assignee_actor != actor
                                    || matches!(link.assignee, Principal::Workload(_)) != workload)
                        })
                    })
            })
            .cloned()
            .collect())
    }

    pub(crate) async fn reconcile_task_work(&self, board: &str, thread: &str, actor: &str) -> Result<()> {
        let task_id = &task_for_thread(thread)?;
        let initial = self.issue_book(board).await?;
        let Some(links) = initial.work.get(task_id) else {
            return Ok(());
        };
        for link in links.values().filter(|l| l.state == WorkState::Active) {
            self.reconcile_work_link(board, &link.issue_id, task_id, actor, None)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn reconcile_work_link(
        &self,
        board: &str,
        id: &str,
        task_id: &str,
        actor: &str,
        accepted: Option<&Task>,
    ) -> Result<()> {
        for _ in 0..10 {
            let (book, at) = self.issue_book_at(board).await?;
            if book.deleted.contains_key(id) {
                tracing::warn!(
                    board,
                    issue = id,
                    task = task_id,
                    reason = "issue deleted",
                    "skipping work link"
                );
                return Ok(());
            }
            let Some(link) = book
                .work
                .get(task_id)
                .and_then(|links| links.get(id))
                .filter(|l| l.state == WorkState::Active)
            else {
                return Ok(());
            };
            let issue = book.get(id)?;
            let current;
            let (task, deleted) = match accepted {
                Some(task) => (task, false),
                None => {
                    current = self.thread_state(board, &task_thread(task_id)?).await?;
                    (
                        current
                            .task()
                            .ok_or(IssueError::Missing)
                            .context("linked thread has no task")?,
                        current.root().is_none_or(|root| root.is_deleted()),
                    )
                }
            };
            let Some((state, resolver, epoch)) = outcome(task, link, deleted, actor) else {
                if task.status().is_completed() {
                    tracing::warn!(
                        board,
                        issue = id,
                        task = task_id,
                        reason = "completion proof does not match link",
                        "skipping work link"
                    );
                }
                return Ok(());
            };
            let mut link = link.clone();
            link.state = state;
            link.completed_epoch = epoch;
            let last_review = link.kind == WorkKind::Review
                && !book.work.iter().any(|(other, links)| {
                    other != task_id
                        && links
                            .get(id)
                            .is_some_and(|l| l.kind == WorkKind::Review && l.state == WorkState::Active)
                });
            let status = if link.closes_issue && matches!(state, WorkState::Completed | WorkState::Accepted) {
                Some(IssueStatus::Done)
            } else if last_review && issue.data.status == IssueStatus::InReview {
                Some(IssueStatus::InProgress)
            } else {
                None
            };
            let event = write_event(&book, issue, status, &resolver, link)?;
            let ledger = event.ledger_event().map_err(IssueError::from)?;
            let prepared = Prepared { event: ledger };
            if self.commit_at(board, &prepared, &event.actor, at).await? {
                if deleted {
                    tracing::warn!(
                        board,
                        issue = id,
                        task = task_id,
                        reason = "task deleted",
                        "superseded work link"
                    );
                }
                return Ok(());
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}

fn outcome(task: &Task, link: &LinkedWork, deleted: bool, actor: &str) -> Option<(WorkState, String, Option<u64>)> {
    if deleted || task.assignee() != Some(link.assignee_actor.as_str()) {
        return Some((WorkState::Superseded, actor.into(), None));
    }
    let state = match task.status().case()? {
        TaskStatusCase::Failed(_) => WorkState::Failed,
        TaskStatusCase::Canceled(_) => WorkState::Canceled,
        TaskStatusCase::Completed(_) => {
            let proof = task.completion.as_option()?;
            if proof.actor != link.assignee_actor
                || proof.workload != matches!(link.assignee, Principal::Workload(_))
                || proof.epoch != task.attempts()
            {
                return None;
            }
            let state = match (link.kind, proof.disposition.as_known()) {
                (WorkKind::Execution, Some(WorkDisposition::ExecutionCompleted)) => WorkState::Completed,
                (WorkKind::Review, Some(WorkDisposition::ReviewAccepted)) => WorkState::Accepted,
                (WorkKind::Review, Some(WorkDisposition::ReviewClosed)) => WorkState::Closed,
                _ => return None,
            };
            return Some((state, proof.actor.clone(), Some(proof.epoch)));
        }
        _ => return None,
    };
    let who = task.completion.as_option().map_or(actor, |proof| proof.actor.as_str());
    Some((state, who.into(), None))
}
