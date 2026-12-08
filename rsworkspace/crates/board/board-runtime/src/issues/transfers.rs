use super::*;
use crate::batch::SubjectEvent;
use crate::clock::clock_ms;
use crate::issue_relationships::BoardCallers;
use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use board_domain::issue_book::{
    TransferArrival, TransferCommand, TransferDecision, TransferIdentity, TransferLock, TransferRejection,
    TransferSagaError, TransferSagaEvent,
};
use buffa::Message;
use trogon_decider::{EventEncode, EventType};
use trogonai_proto::issues::v1;

pub(crate) use super::{Transfer, TransferEvent, Transfers};
pub use board_domain::issue_book::{IssueLocation, TransferId, TransferReceipt, TransferRetry};

pub(crate) mod constants;
pub mod content;
pub(crate) mod errors;
pub(crate) mod feed;
mod incoming;
mod process;
mod reconcile;
mod relationships;
mod saga;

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

impl TransferEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Suggestion(_) => "issue.suggestion_transferred",
            Self::Locked(_) => "issue.transfer_locked",
            Self::Departed(_) => "issue.transferred_out",
            Self::Arrived { .. } => "issue.transferred_in",
            Self::Rejected(_) => "issue.transfer_rejected",
            Self::Unlocked(_) => "issue.transfer_unlocked",
        }
    }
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

/// Before destination-local copies, the home record was a JSON board identifier.
pub(crate) async fn legacy_storage_home(
    stream: &jetstream::stream::Stream,
    board: &str,
    issue: &str,
) -> Result<Option<String>> {
    let subject = format!("trogonai.board.v1.events.{board}.issue_home.{issue}");
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(record) if record.payload.first() == Some(&b'"') => {
            if content::content_state(stream, board, issue)
                .await?
                .is_some_and(|state| state.phase == content::ContentPhase::Active)
            {
                return Ok(None);
            }
            let home: String = serde_json::from_slice(&record.payload)?;
            crate::board_id(&home)?;
            Ok(Some(home))
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn binding(stream: &jetstream::stream::Stream, board: &str, issue: &str) -> Result<Option<Transfer>> {
    let Some(home) =
        last_proto::<v1::IssueLocation>(stream, format!("trogonai.board.v1.events.{board}.issue_home.{issue}")).await?
    else {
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
        Box::pin(self.apply_transfer(board, callers, input, destination, expected, key)).await
    }

    pub async fn reconcile_issue_transfers(&self) -> Result<()> {
        reconcile::reconcile_issue_transfers(self).await
    }

    async fn routed_binding(&self, board: &str, id: &str) -> Result<Option<Transfer>> {
        let local = self.for_board(board).await?;
        let Some(home) = last_proto::<v1::IssueLocation>(
            &local.stream,
            format!("trogonai.board.v1.events.{board}.issue_home.{id}"),
        )
        .await?
        else {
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
