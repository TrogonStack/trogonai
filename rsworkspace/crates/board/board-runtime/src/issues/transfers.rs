use super::*;
use crate::clock::clock_ms;
use crate::issue_relationships::BoardCallers;
use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use board_domain::issue_book::{
    TransferArrival, TransferCommand, TransferDecision, TransferIdentity, TransferLock, TransferRejection,
    TransferSagaError, TransferSagaEvent,
};
use trogonai_board_issues_proto::v1;

pub(crate) use super::{Transfer, TransferEvent, Transfers};
pub use board_domain::issue_book::{IssueLocation, TransferId, TransferReceipt, TransferRetry};

mod arrival;
mod bindings;
mod claims;
pub(crate) mod constants;
pub mod content;
mod driver;
pub(crate) mod errors;
pub(crate) mod feed;
mod incoming;
mod ledger;
mod lifecycle_event;
mod permit;
mod process;
mod reconcile;
mod relationships;
mod saga;
mod scanner;
mod stage;
#[cfg(feature = "test-support")]
pub mod test_hook;
mod thread_fence;

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("this issue is enrolled in the board's worker queue")]
    Enrolled,
    #[error("only open issues can transfer")]
    Closed,
    #[error("this issue has board-local linked execution or review work")]
    LinkedWork,
    #[error("a message identifier already exists on the destination board")]
    MessageConflict,
    #[error("the destination rejected the transfer: {0}")]
    Rejected(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferDestination<'a> {
    pub board: &'a str,
    pub step_id: Option<&'a str>,
}

impl<'a> TransferDestination<'a> {
    pub fn new(board: &'a str) -> Self {
        Self { board, step_id: None }
    }

    pub fn with_step(board: &'a str, step_id: Option<&'a str>) -> Self {
        Self { board, step_id }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TransferRequest<'a> {
    pub(super) board: &'a str,
    pub(super) input: &'a str,
    pub(super) destination: &'a str,
    pub(super) expected: Option<u64>,
    pub(super) key: &'a str,
    pub(super) destination_step_id: Option<&'a str>,
}

impl Book {
    pub(super) fn next_number(&self) -> Result<u64, IssueError> {
        self.numbers
            .keys()
            .next_back()
            .into_iter()
            .chain(self.transfers.aliases.keys().next_back())
            .copied()
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(IssueError::Invalid("issue number overflow"))
    }
    fn alias(&self, input: &str) -> Option<&str> {
        if let Ok(n) = input.trim_start_matches('#').parse::<u64>() {
            self.transfers.aliases.get(&n).map(String::as_str)
        } else {
            self.transfers.moved.get(input).map(|t| t.receipt.source.id.as_str())
        }
    }

    fn accepted_transfer(&self, id: &str) -> Option<Transfer> {
        self.transfers
            .saga
            .decisions()
            .filter_map(|(_, decision)| match decision {
                TransferDecision::Accepted(arrival) if arrival.transfer.receipt.destination.id == id => {
                    Some(&arrival.transfer)
                }
                _ => None,
            })
            .max_by_key(|transfer| transfer.receipt.revision)
            .cloned()
    }
}

async fn issue_home(stream: &jetstream::stream::Stream, board: &str, issue: &str) -> Result<Option<v1::IssueLocation>> {
    let home =
        last_proto::<v1::IssueLocation>(stream, format!("trogonai.board.v1.events.{board}.issue_home.{issue}")).await?;
    if let Some(home) = &home {
        bindings::validate_home(home)?;
        ensure!(home.id == issue, bindings::BindingError::Invalid);
    }
    Ok(home)
}

pub(crate) async fn binding(stream: &jetstream::stream::Stream, board: &str, issue: &str) -> Result<Option<Transfer>> {
    let Some(home) = issue_home(stream, board, issue).await? else {
        return Ok(None);
    };
    let moved = last_proto::<v1::Transfer>(
        stream,
        format!("trogonai.board.v1.events.{}.issue_owner.{issue}", home.board),
    )
    .await?
    .context("missing issue transfer owner")?;
    let moved = super::proto::transfer_from_proto(&moved)?;
    Ok(Some(moved))
}

impl Store {
    pub async fn resolve_issue_location(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
    ) -> Result<IssueLocation> {
        crate::board_id(board)?;
        let source = self.for_board(board).await?;
        let who = callers.caller(board).await?.ok_or(IssueError::Missing)?;
        let book = source.issue_book(board).await?;
        match book.get(input) {
            Ok(issue) => {
                ensure!(
                    can_read(&source.board_state(board).await?, &who.access, &issue.data.channel),
                    IssueError::Missing
                );
                return Ok(IssueLocation {
                    board: board.into(),
                    id: issue.id.clone(),
                    number: issue.number,
                });
            }
            Err(IssueError::TransferLocked { .. }) => {
                if let Some(lock) = saga::lock_for_input(&book, input) {
                    let source_board = source.board_state(board).await?;
                    ensure!(
                        can_read(&source_board, &who.access, &lock.issue.data.channel),
                        IssueError::Missing
                    );
                    if let Some(TransferDecision::Accepted(arrival)) = self.destination_decision(lock).await? {
                        let destination = &arrival.transfer.receipt.destination;
                        let destination_store = self.for_board(&destination.board).await?;
                        let destination_caller =
                            callers.caller(&destination.board).await?.ok_or(IssueError::Missing)?;
                        ensure!(
                            can_read(
                                &destination_store.board_state(&destination.board).await?,
                                &destination_caller.access,
                                &arrival.transfer.channel
                            ),
                            IssueError::Missing
                        );
                        destination_store
                            .readable_issue_id(&destination.board, &destination_caller, &destination.id)
                            .await?;
                        return Ok(destination.clone());
                    }
                    return Ok(lock.identity.source.clone());
                }
            }
            Err(IssueError::Missing) => {}
            Err(error) => return Err(error.into()),
        }
        let id = book.alias(input).ok_or(IssueError::Missing)?;
        let moved = self.routed_binding(board, id).await?.ok_or(IssueError::Missing)?;
        ensure!(
            can_read(&source.board_state(board).await?, &who.access, &moved.channel),
            IssueError::Missing
        );
        let destination = moved.receipt.destination;
        let destination_store = self.for_board(&destination.board).await?;
        let who = callers.caller(&destination.board).await?.ok_or(IssueError::Missing)?;
        destination_store
            .readable_issue_id(&destination.board, &who, &destination.id)
            .await?;
        Ok(destination)
    }

    pub async fn transfer_issue(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
        destination: &str,
        expected: Option<u64>,
        key: &str,
    ) -> Result<TransferReceipt> {
        self.transfer_issue_to_step(
            board,
            callers,
            input,
            TransferDestination::new(destination),
            expected,
            key,
        )
        .await
    }

    pub async fn transfer_issue_to_step(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
        destination: TransferDestination<'_>,
        expected: Option<u64>,
        key: &str,
    ) -> Result<TransferReceipt> {
        let request = TransferRequest {
            board,
            input,
            destination: destination.board,
            expected,
            key,
            destination_step_id: destination.step_id,
        };
        Box::pin(self.apply_transfer(callers, request)).await
    }

    pub async fn reconcile_issue_transfers(&self) -> Result<()> {
        Box::pin(reconcile::reconcile_issue_transfers(self)).await
    }

    async fn routed_binding(&self, board: &str, id: &str) -> Result<Option<Transfer>> {
        let local = self.for_board(board).await?;
        let Some(home) = issue_home(&local.stream, board, id).await? else {
            let book = local.issue_book(board).await?;
            return Ok(book.accepted_transfer(id));
        };
        if home.board == board {
            return binding(&local.stream, board, id).await;
        }
        let owner_subject = format!("trogonai.board.v1.events.{}.issue_owner.{id}", home.board);
        if let Ok(home_store) = self.for_board(&home.board).await
            && let Some(moved) = last_proto::<v1::Transfer>(&home_store.stream, owner_subject.clone()).await?
        {
            return Ok(Some(super::proto::transfer_from_proto(&moved)?));
        }
        match last_proto::<v1::Transfer>(&local.stream, owner_subject).await? {
            Some(moved) => Ok(Some(super::proto::transfer_from_proto(&moved)?)),
            None => {
                let book = local.issue_book(board).await?;
                Ok(book.accepted_transfer(id))
            }
        }
    }

    async fn destination_decision(&self, lock: &TransferLock) -> Result<Option<TransferDecision>> {
        let destination = self.for_board(&lock.identity.destination_board).await?;
        Ok(destination
            .issue_book(&lock.identity.destination_board)
            .await?
            .transfers
            .saga
            .decision(&lock.id)
            .cloned())
    }
}
