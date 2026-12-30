use anyhow::Result;
use board_domain::{issue::IssueError, issue_book::TransferCommand};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};

use super::{TransferEvent, TransferSagaEvent};
use crate::{
    Store,
    issues::{Book, LedgerEvent, STREAM},
};

struct ApplyTransfer<'a> {
    board: &'a str,
    command: TransferCommand,
}

#[derive(Debug, thiserror::Error)]
enum LedgerError {
    #[error("transfer command already applied")]
    AlreadyApplied,
    #[error(transparent)]
    Issue(#[from] IssueError),
}

impl Decider for ApplyTransfer<'_> {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = LedgerError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        STREAM
    }

    fn decide(book: Active<'_, Book>, command: &Self) -> Result<Decision<Self>, LedgerError> {
        let book = book.into_state();
        if let TransferCommand::Lock(lock) = &command.command
            && book.transfers.saga.lock(&lock.id).is_none()
        {
            let current = book.get(&lock.issue.id)?;
            if current != &lock.issue
                || !current.is_open()
                || book.work.values().any(|links| links.contains_key(&lock.issue.id))
            {
                return Err(IssueError::RevisionConflict.into());
            }
        }
        if let TransferCommand::Reject(rejection) = &command.command
            && rejection.reason == "abandoned"
            && rejection.identity.destination_board == command.board
            && rejection.deadline_evidence.is_none()
        {
            return Err(IssueError::Invalid("missing destination rejection deadline evidence").into());
        }
        let event = book
            .transfers
            .saga
            .decide(command.command.clone())
            .map_err(IssueError::from)?
            .ok_or(LedgerError::AlreadyApplied)?;
        Ok(Decision::event(runtime_event(event).ledger_event()))
    }
}

pub(super) async fn commit_transfer_at(
    store: &Store,
    board: &str,
    actor: &str,
    command: TransferCommand,
    position: u64,
) -> Result<Option<bool>> {
    match store
        .commit_at(board, &ApplyTransfer { board, command }, actor, position)
        .await
    {
        Ok(committed) => Ok(Some(committed)),
        Err(error) => match error.chain().find_map(|cause| cause.downcast_ref::<LedgerError>()) {
            Some(LedgerError::AlreadyApplied) => Ok(None),
            Some(LedgerError::Issue(issue)) => match issue {
                IssueError::KeyConflict => Err(IssueError::KeyConflict.into()),
                IssueError::RevisionConflict => Ok(Some(false)),
                _ => Err(error),
            },
            None => Err(error),
        },
    }
}
pub(super) fn runtime_event(event: TransferSagaEvent) -> TransferEvent {
    match event {
        TransferSagaEvent::Locked(lock) => TransferEvent::Locked(lock),
        TransferSagaEvent::Arrived(arrival) => TransferEvent::Arrived {
            transfer: arrival.transfer,
            issue: arrival.issue,
        },
        TransferSagaEvent::Rejected(rejection) => TransferEvent::Rejected(rejection),
        TransferSagaEvent::Departed(transfer) => TransferEvent::Departed(transfer),
        TransferSagaEvent::Unlocked(rejection) => TransferEvent::Unlocked(rejection),
    }
}
