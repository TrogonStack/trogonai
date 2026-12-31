use anyhow::{Result, ensure};
use board_domain::{
    board::{
        AccessContext,
        transfer_permits::{PermitAction, PermitCommand, PermitError},
    },
    issue_book::{IssueLocation, TransferCommand, TransferDecision, TransferIdentity, TransferLock, TransferRejection},
};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, DecisionError};
use trogonai_proto::board::v1::{ChannelPath, TransferPermit};

use super::ledger::commit_transfer_at;
use crate::{Family, Store};

pub(super) fn evidence(lock: &TransferLock) -> TransferPermit {
    TransferPermit {
        transfer_id: lock.id.to_string(),
        source_board: lock.identity.source.board.clone(),
        source_number: lock.identity.source.number,
        destination_board: lock.identity.destination_board.clone(),
        issue_id: lock.identity.source.id.clone(),
        actor: lock.identity.actor.clone(),
        request_key: lock.identity.key.clone(),
        expected: lock.identity.expected,
        channel: ChannelPath {
            value: lock.issue.data.channel.as_str().into(),
        }
        .into(),
        deadline_ms: lock.deadline_ms,
        grant_ids: Vec::new(),
        caller: Default::default(),
    }
}

impl Store {
    async fn permit_command(&self, board: &str, action: PermitAction<'_>) -> Result<()> {
        let aggregate = self.aggregate(board, Family::Board)?;
        let command = PermitCommand { board, action };
        match CommandExecution::new(&aggregate, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(_)
            | Err(CommandError::Decision(DecisionError::Rejected(
                PermitError::AlreadyReleased | PermitError::AlreadyHeld,
            ))) => Ok(()),
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn acquire_transfer_permit(&self, lock: &TransferLock, caller: &AccessContext) -> Result<()> {
        self.permit_command(
            &lock.identity.destination_board,
            PermitAction::Acquire {
                input: &evidence(lock),
                caller,
            },
        )
        .await
    }

    pub(super) async fn release_decided_permit(&self, board: &str, permit: &TransferPermit) -> Result<()> {
        let id = board_domain::issue_book::TransferId::parse(&permit.transfer_id)?;
        ensure!(
            self.issue_book(board).await?.transfers.saga.decision(&id).is_some(),
            "transfer has no destination decision"
        );
        self.permit_command(board, PermitAction::Release { input: permit })
            .await
    }

    pub async fn reconcile_local_transfer_permits(&self) -> Result<()> {
        let now = crate::clock::clock_ms()?;
        let boards = self.tenant_board_ids().await?;
        let results =
            futures_util::future::join_all(boards.iter().map(|board| self.reconcile_transfer_permits(board, now)))
                .await;
        for result in results {
            result?;
        }
        Ok(())
    }

    pub(super) async fn reconcile_transfer_permits(&self, board: &str, now: u64) -> Result<()> {
        let state = self.board_state(board).await?;
        for permit in state.outstanding_transfer_permits() {
            if let Err(error) = self.reconcile_permit(board, now, permit).await {
                tracing::error!(board,transfer_id=%permit.transfer_id,%error,"transfer permit recovery failed");
            }
        }
        for change_id in state.pending_changes() {
            if let Err(error) = self
                .permit_command(board, PermitAction::CompleteChange { change_id })
                .await
                && !matches!(error.downcast_ref::<PermitError>(), Some(PermitError::Pending))
            {
                return Err(error);
            }
        }
        Ok(())
    }

    async fn reconcile_permit(&self, board: &str, now: u64, permit: &TransferPermit) -> Result<()> {
        let identity = TransferIdentity::new(
            IssueLocation {
                board: permit.source_board.clone(),
                id: permit.issue_id.clone(),
                number: permit.source_number,
            },
            board,
            &permit.actor,
            &permit.request_key,
            permit.expected,
        )?;
        let id = identity.id();
        ensure!(
            id.as_str() == permit.transfer_id && permit.destination_board == board,
            "invalid destination transfer permit"
        );
        let (book, position) = self.issue_book_at(board).await?;
        match book.transfers.saga.decision(&id) {
            Some(TransferDecision::Accepted(_) | TransferDecision::Rejected(_)) => {}
            None if now < permit.deadline_ms => return Ok(()),
            None => {
                let collision = book
                    .transfers
                    .saga
                    .retry(&permit.actor, &permit.request_key)
                    .is_some_and(|retry| retry.id() != &id);
                let command = if collision {
                    TransferCommand::RejectKeyConflict(TransferRejection::new(identity, "key_conflict")?)
                } else {
                    TransferCommand::Reject(TransferRejection::abandoned(identity, permit.deadline_ms, now)?)
                };
                if commit_transfer_at(self, board, &permit.actor, command, position).await? == Some(false) {
                    return Ok(());
                }
            }
        }
        self.release_decided_permit(board, permit).await
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
