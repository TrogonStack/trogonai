use anyhow::Result;
use board_domain::{
    issue::IssueError,
    issue_book::{
        IssueLocation, Transfer, TransferArrival, TransferCommand, TransferLock, TransferReceipt, TransferRejection,
    },
    workflow_step::{WorkflowBaseStatus, WorkflowStepId},
};
use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};

use super::ledger::runtime_event;
use crate::issues::{Book, LedgerEvent, STREAM, TransferEvent, metadata};

pub(super) struct AcceptArrival<'a> {
    pub lock: &'a TransferLock,
    pub source: &'a Book,
    pub at: u64,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ArrivalError {
    #[error("destination already decided this transfer")]
    AlreadyDecided,
    #[error(transparent)]
    Invalid(#[from] IssueError),
}

impl AcceptArrival<'_> {
    pub(super) fn events(&self, destination: &Book) -> Result<Events<LedgerEvent>, ArrivalError> {
        let lock = self.lock;
        if destination.transfers.saga.decision(&lock.id).is_some() {
            return Err(ArrivalError::AlreadyDecided);
        }
        let conflict = destination
            .transfers
            .saga
            .retry(&lock.identity.actor, &lock.identity.key)
            .is_some_and(|retry| retry.id() != &lock.id);
        let reason = if conflict {
            "key_conflict"
        } else if destination.issues.contains_key(&lock.issue.id) {
            "issue_collision"
        } else {
            match self.decide_arrival(destination) {
                Ok(events) => return Ok(events),
                Err(IssueError::Invalid("transfer workflow mapping")) => "workflow_mapping_required",
                Err(_) => "invalid",
            }
        };
        let rejection = TransferRejection::new(lock.identity.clone(), reason).map_err(IssueError::from)?;
        let reject = if conflict {
            TransferCommand::RejectKeyConflict(rejection)
        } else {
            TransferCommand::Reject(rejection)
        };
        let event = destination
            .transfers
            .saga
            .decide(reject)
            .map_err(IssueError::from)?
            .ok_or(ArrivalError::AlreadyDecided)?;
        Ok(Events::one(runtime_event(event).ledger_event()))
    }

    fn decide_arrival(&self, destination: &Book) -> Result<Events<LedgerEvent>, IssueError> {
        let lock = self.lock;
        let identity = &lock.identity;
        let mut issue = lock.issue.clone();
        issue.pinned = false;
        let base = WorkflowBaseStatus::from_issue_status(&issue.data.status);
        let explicit = lock
            .destination_step_id
            .as_deref()
            .map(WorkflowStepId::parse)
            .transpose()
            .map_err(|_| IssueError::Invalid("transfer destination step"))?;
        issue.workflow_step_id = Some(
            destination
                .workflow
                .resolve_transfer_step(issue.workflow_step_id.as_ref(), base, explicit.as_ref())
                .map_err(|_| IssueError::Invalid("transfer workflow mapping"))?,
        );
        issue.number = destination.next_number()?;
        issue.revision = issue
            .revision
            .checked_add(1)
            .ok_or(IssueError::Invalid("issue revision overflow"))?;
        issue.updated_at_ms = self.at;
        metadata(&mut issue, &self.source.catalog, &destination.catalog)
            .map_err(|_| IssueError::Invalid("transfer metadata"))?;
        let suggestions = self
            .source
            .suggestions
            .transfer(
                &identity.source.board,
                &identity.destination_board,
                &issue,
                &destination.catalog,
                &identity.actor,
            )
            .map_err(|_| IssueError::Invalid("transfer suggestions"))?;
        let receipt = TransferReceipt {
            transfer_id: lock.id.clone(),
            source: identity.source.clone(),
            destination: IssueLocation {
                board: identity.destination_board.clone(),
                id: issue.id.clone(),
                number: issue.number,
            },
            revision: issue.revision,
        };
        let arrival = TransferArrival::new(Transfer::from_lock(lock, receipt)?, issue)?;
        let last = destination
            .transfers
            .saga
            .decide(TransferCommand::Arrive {
                source_lock: Box::new(lock.clone()),
                arrival,
            })?
            .ok_or(IssueError::RevisionConflict)?;
        let mut batch = suggestions
            .into_iter()
            .map(|suggestion| TransferEvent::Suggestion(Box::new(suggestion)).ledger_event())
            .collect::<Vec<_>>();
        batch.push(runtime_event(last).ledger_event());
        Events::from_vec(batch).ok_or(IssueError::Invalid("empty arrival"))
    }
}

impl Decider for AcceptArrival<'_> {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = ArrivalError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        STREAM
    }
    fn decide(destination: Active<'_, Book>, command: &Self) -> Result<Decision<Self>, ArrivalError> {
        let destination = destination.into_state();
        command.events(destination).map(Decision::events)
    }
}
