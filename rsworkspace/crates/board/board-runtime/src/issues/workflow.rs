use super::{Book, LedgerEvent, STREAM, can_read};
use crate::access::{AccessError, Caller};
use crate::{Family, Store};
use board_domain::board::{Board, Permission};
use board_domain::issue::{Issue, IssueChange, IssueError, IssueStatus};
use board_domain::issue_status::StatusStepDescriptor;
use board_domain::workflow::{GITHUB_AUTOMATION_REFERENCE_KIND, is_github_automation_reference_id};
use board_domain::workflow::{Workflow, WorkflowError, WorkflowIntent, WorkflowUsage};
use board_domain::workflow_step::{WorkflowBaseStatus, WorkflowStepId};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogon_decider_runtime::{CommandError, ConflictRetryLimit, DecisionError, Headers};
use trogonai_board_issues_proto::{IssueBookEventCase, v1};

#[derive(Clone, Debug)]
pub(crate) struct WorkflowMutation {
    pub board_state: Board,
    pub caller: Caller,
    pub expected: u64,
    pub intent: WorkflowIntent,
    pub at_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkflowMutationError {
    #[error(transparent)]
    Access(#[from] AccessError),
    #[error(transparent)]
    Workflow(#[from] WorkflowError),
    #[error(transparent)]
    Issue(#[from] IssueError),
}

impl WorkflowMutation {
    fn operation(&self) -> (&'static str, Option<String>) {
        match &self.intent {
            WorkflowIntent::CreateStep { step_id, .. } => ("step_created", Some(step_id.to_string())),
            WorkflowIntent::UpdateStep { step_id, .. } => ("step_updated", Some(step_id.to_string())),
            WorkflowIntent::RetireStep { step_id, .. } => ("step_retired", Some(step_id.to_string())),
            WorkflowIntent::SetReference { reference_id, .. } => ("reference_set", Some(reference_id.clone())),
            WorkflowIntent::SyncReferences { .. } => ("references_synced", None),
            WorkflowIntent::ClearReference { reference_id } => ("reference_cleared", Some(reference_id.clone())),
        }
    }
}

impl Decider for WorkflowMutation {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = WorkflowMutationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        STREAM
    }

    fn decide(book: Active<Book>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let rights = command.board_state.resolve_board(&command.caller.access).permissions;
        if !command.caller.access.role_cap.contains(&Permission::Manage)
            || !rights.contains(&Permission::Manage)
            || command
                .caller
                .access
                .delegated_cap
                .as_ref()
                .is_some_and(|cap| !cap.contains(&Permission::Manage))
        {
            return Err(AccessError::Denied.into());
        }
        let usage = match &command.intent {
            WorkflowIntent::RetireStep { step_id, .. } => WorkflowUsage {
                issues: book.retirement_issue_count(step_id, &command.board_state, &command.caller)?,
            },
            _ => WorkflowUsage::default(),
        };
        let transition = book.workflow.decide(command.expected, command.intent.clone(), usage)?;
        let (operation, subject_id) = command.operation();
        let event = v1::WorkflowChanged {
            workflow: v1::Workflow::from(&transition.workflow).into(),
            operation: operation.into(),
            subject_id,
            at_ms: command.at_ms,
        };
        Ok(Decision::event(LedgerEvent {
            event: Some(IssueBookEventCase::WorkflowChanged(Box::new(event))),
        }))
    }
}

impl Book {
    pub(crate) fn issue_step_descriptor(&self, issue: &Issue) -> Option<StatusStepDescriptor> {
        let id = self.workflow.effective_step_id(issue)?;
        self.workflow.step_descriptor(&id)
    }

    fn retirement_issue_count(
        &self,
        step_id: &WorkflowStepId,
        board: &Board,
        caller: &Caller,
    ) -> Result<u64, WorkflowMutationError> {
        let mut count = 0;
        for issue in self.issues.values() {
            if self.workflow.effective_step_id(issue).as_ref() != Some(step_id) {
                continue;
            }
            // A count mismatch reports the actual number of issues. Check visibility
            // before comparing counts, and honor the same transfer lock as an edit.
            if !can_read(board, &caller.access, &issue.data.channel) {
                return Err(AccessError::Denied.into());
            }
            self.get(&issue.id)?;
            count += 1;
        }
        Ok(count)
    }

    pub(crate) fn apply_workflow_changed(&mut self, event: &v1::WorkflowChanged) -> Result<(), IssueError> {
        let workflow = event
            .workflow
            .as_option()
            .ok_or(IssueError::Invalid("workflow event"))?;
        let workflow = Workflow::try_from(workflow).map_err(|_| IssueError::Invalid("workflow event"))?;
        if workflow.revision != self.workflow.revision.saturating_add(1) {
            return Err(IssueError::Invalid("workflow revision"));
        }
        self.workflow = workflow;
        self.remap_retired_steps();
        Ok(())
    }

    fn remap_retired_steps(&mut self) {
        for issue in self.issues.values_mut() {
            let Some(step_id) = issue.workflow_step_id.clone() else {
                continue;
            };
            if self.workflow.step(&step_id).is_some_and(|step| step.retired) {
                issue.workflow_step_id = self.workflow.canonical_step_id(&step_id);
            }
        }
    }
}

pub(crate) struct ResolvedTransition {
    pub changes: Vec<IssueChange>,
    pub step_id: Option<WorkflowStepId>,
}

pub(crate) fn resolve_transition(
    book: &Book,
    prior: &Issue,
    changes: &[IssueChange],
    now: u64,
) -> Result<ResolvedTransition, IssueError> {
    let explicit = changes.iter().rev().find_map(|change| match change {
        IssueChange::WorkflowStep(id) => Some(id.clone()),
        _ => None,
    });
    let mut resolved = changes
        .iter()
        .filter(|change| !matches!(change, IssueChange::WorkflowStep(_)))
        .cloned()
        .collect::<Vec<_>>();
    if let Some(step_id) = explicit {
        let step = book.workflow.resolve_explicit(&step_id, None).map_err(workflow_error)?;
        for change in &resolved {
            if let IssueChange::Status(status) = change
                && WorkflowBaseStatus::from_issue_status(status) != step.base_status
            {
                return Err(IssueError::Invalid("workflow step base status"));
            }
        }
        if step.base_status == WorkflowBaseStatus::Duplicate {
            let has_target = resolved.iter().any(|change| {
                matches!(change, IssueChange::Status(IssueStatus::Duplicate { canonical }) if !canonical.is_empty())
            });
            if !has_target {
                return Err(IssueError::Invalid("a duplicate needs a canonical issue"));
            }
        }
        if !resolved.iter().any(|change| matches!(change, IssueChange::Status(_))) {
            let canonical = match &prior.data.status {
                IssueStatus::Duplicate { canonical } if step.base_status == WorkflowBaseStatus::Duplicate => {
                    Some(canonical.clone())
                }
                _ => None,
            };
            resolved.push(IssueChange::Status(
                step.base_status.to_issue_status(canonical).map_err(workflow_error)?,
            ));
        }
        return Ok(ResolvedTransition {
            changes: resolved,
            step_id: Some(step_id),
        });
    }
    let probe = prior.apply(&resolved, now)?;
    let base = WorkflowBaseStatus::from_issue_status(&probe.data.status);
    let step_id = book
        .workflow
        .resolve_status(base, prior.workflow_step_id.as_ref())
        .map_err(workflow_error)?;
    Ok(ResolvedTransition {
        changes: resolved,
        step_id: Some(step_id),
    })
}

fn workflow_error(error: WorkflowError) -> IssueError {
    match error {
        WorkflowError::StepNotFound => IssueError::Invalid("workflow step not found"),
        WorkflowError::StepRetired => IssueError::Invalid("workflow step is retired"),
        WorkflowError::IncompatibleStep => IssueError::Invalid("workflow step base status"),
        WorkflowError::AmbiguousMapping(_) => IssueError::Invalid("workflow mapping is ambiguous"),
        _ => IssueError::Invalid("workflow step"),
    }
}

impl Store {
    pub(crate) async fn board_workflow_snapshot(&self, board: &str) -> anyhow::Result<Workflow> {
        Ok(self.issue_book(board).await?.workflow)
    }

    pub async fn board_workflow(&self, board: &str, caller: &Caller) -> anyhow::Result<Workflow> {
        let state = self.board_state(board).await?;
        if !has_board_access(&state, caller) {
            return Ok(Workflow::default());
        }
        Ok(self.issue_book(board).await?.workflow)
    }

    pub async fn board_workflow_with_usage(
        &self,
        board: &str,
        caller: &Caller,
    ) -> anyhow::Result<(Workflow, std::collections::BTreeMap<String, u64>)> {
        let state = self.board_state(board).await?;
        if !has_board_access(&state, caller) {
            return Err(AccessError::Denied.into());
        }
        let book = self.issue_book(board).await?;
        let usage = book
            .workflow
            .steps
            .iter()
            .map(|step| {
                let count = book
                    .issues
                    .values()
                    .filter(|issue| {
                        can_read(&state, &caller.access, &issue.data.channel)
                            && book.workflow.effective_step_id(issue).as_ref() == Some(&step.id)
                    })
                    .count() as u64;
                (step.id.to_string(), count)
            })
            .collect();
        Ok((book.workflow.clone(), usage))
    }

    pub async fn can_edit_board_workflow(&self, board: &str, caller: &Caller) -> anyhow::Result<bool> {
        let state = self.board_state(board).await?;
        Ok(caller.access.role_cap.contains(&Permission::Manage)
            && state
                .resolve_board(&caller.access)
                .permissions
                .contains(&Permission::Manage)
            && caller
                .access
                .delegated_cap
                .as_ref()
                .is_none_or(|cap| cap.contains(&Permission::Manage)))
    }

    pub async fn change_workflow(
        &self,
        board: &str,
        caller: &Caller,
        expected: u64,
        intent: WorkflowIntent,
    ) -> anyhow::Result<Workflow> {
        let protected = match &intent {
            WorkflowIntent::SetReference { reference_id, kind, .. } => {
                is_github_automation_reference_id(reference_id) || kind == GITHUB_AUTOMATION_REFERENCE_KIND
            }
            WorkflowIntent::ClearReference { reference_id } => is_github_automation_reference_id(reference_id),
            _ => false,
        };
        if protected {
            return Err(WorkflowError::InvalidReference.into());
        }
        let board_state = self.board_state(board).await?;
        let command = WorkflowMutation {
            board_state,
            caller: caller.clone(),
            expected,
            intent,
            at_ms: crate::clock::clock_ms()?,
        };
        let adapter = self.aggregate(board, Family::Issues)?;
        let snapshots = self.snapshot(board);
        let runtime = snapshots
            .runtime(&adapter)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?);
        match Box::pin(
            runtime
                .execute(&command)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .into_future(),
        )
        .await
        {
            Ok(result) => Ok(result.state.workflow),
            Err(CommandError::Decision(DecisionError::Rejected(WorkflowMutationError::Workflow(error)))) => {
                Err(error.into())
            }
            Err(CommandError::Decision(DecisionError::Rejected(WorkflowMutationError::Access(error)))) => {
                Err(error.into())
            }
            Err(CommandError::Decision(DecisionError::Rejected(WorkflowMutationError::Issue(error)))) => {
                Err(error.into())
            }
            Err(error) => Err(error.into()),
        }
    }

    pub async fn set_workflow_reference(
        &self,
        board: &str,
        caller: &Caller,
        expected: u64,
        reference_id: String,
        kind: String,
        step_id: WorkflowStepId,
    ) -> anyhow::Result<Workflow> {
        self.change_workflow(
            board,
            caller,
            expected,
            WorkflowIntent::SetReference {
                reference_id,
                kind,
                step_id,
            },
        )
        .await
    }

    pub async fn clear_workflow_reference(
        &self,
        board: &str,
        caller: &Caller,
        expected: u64,
        reference_id: String,
    ) -> anyhow::Result<Workflow> {
        self.change_workflow(board, caller, expected, WorkflowIntent::ClearReference { reference_id })
            .await
    }

    pub async fn resolve_workflow_step(
        &self,
        board: &str,
        caller: &Caller,
        base_status: WorkflowBaseStatus,
        explicit_step_id: Option<&str>,
        current_step_id: Option<&WorkflowStepId>,
    ) -> anyhow::Result<board_domain::workflow::WorkflowStep> {
        let workflow = self.board_workflow(board, caller).await?;
        if let Some(id) = explicit_step_id {
            let id = WorkflowStepId::parse(id)?;
            return Ok(workflow.resolve_explicit(&id, Some(base_status))?.clone());
        }
        let id = workflow.resolve_status(base_status, current_step_id)?;
        Ok(workflow.active_step(&id).cloned().ok_or(WorkflowError::StepNotFound)?)
    }
}

fn has_board_access(board: &Board, caller: &Caller) -> bool {
    !board.resolve_board(&caller.access).permissions.is_empty()
        || board
            .channels()
            .iter()
            .any(|channel| !board.resolve(&caller.access, channel).permissions.is_empty())
}
