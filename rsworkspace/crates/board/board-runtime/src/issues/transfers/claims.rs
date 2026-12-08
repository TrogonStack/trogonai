use anyhow::{Context, Result, ensure};
use board_domain::{
    issue_book::{TransferId, TransferLock, TransferRejection},
    reservation::ClaimAction,
    transfer_process::{RecordTransferProgress, TransferProcess, reservation_digest},
};
use trogon_decider::Evolve;
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogonai_proto::issues::v1::{TransferProcessEvent, TransferReservationManifest, TransferReservationsCancelled};

use super::errors::Rejection;
use crate::{
    Family, Store,
    issues::proto::transfer_rejection_to_proto,
    reservation::{Reserved, message_identity, thread_identity},
};

impl Store {
    async fn reservation_plan(&self, board: &str, id: &TransferId) -> Result<Option<TransferReservationManifest>> {
        Ok(self
            .transfer_process_state(board, id)
            .await?
            .reservation_manifest()
            .cloned())
    }
    pub(super) async fn transfer_process_state(&self, board: &str, id: &TransferId) -> Result<TransferProcess> {
        let history = self
            .aggregate(board, Family::IssueTransfer)?
            .read_stream(ReadStreamRequest {
                stream_id: id.as_str(),
                from: ReadFrom::Beginning,
            })
            .await?;
        let mut state = TransferProcess::default();
        for record in history.events {
            let event = record
                .decode::<TransferProcessEvent>()?
                .into_decoded()
                .context("unexpected transfer process event")?;
            state = state.evolve(&event)?;
        }
        Ok(state)
    }

    pub(super) async fn acquire_transfer_claims(
        &self,
        destination: &Store,
        lock: &TransferLock,
    ) -> Result<Option<Rejection>> {
        let board = &lock.identity.source.board;
        let discussion = self.thread_state(board, &lock.issue.id).await?;
        let mut message_ids: Vec<_> = discussion.messages.iter().map(|entry| entry.id.clone()).collect();
        message_ids.push(lock.issue.id.clone());
        message_ids.sort();
        message_ids.dedup();
        let mut manifest = TransferReservationManifest {
            destination_board: lock.identity.destination_board.clone(),
            home_board: lock.home.clone(),
            root_id: lock.issue.id.clone(),
            message_ids,
            input_digest: Vec::new(),
        };
        manifest.input_digest = reservation_digest(&manifest);
        self.record_transfer_progress(
            board,
            &RecordTransferProgress {
                id: lock.id.clone(),
                event: TransferProcessEvent {
                    event: Some(manifest.clone().into()),
                },
            },
        )
        .await?;
        destination
            .apply_claims(&lock.id, &manifest, ClaimAction::Acquire)
            .await
    }

    pub(super) async fn finalize_transfer_claims(&self, destination: &Store, lock: &TransferLock) -> Result<()> {
        if let Some(plan) = self.reservation_plan(&lock.identity.source.board, &lock.id).await? {
            ensure!(
                destination
                    .apply_claims(&lock.id, &plan, ClaimAction::Finalize)
                    .await?
                    .is_none(),
                "transfer reservation finalization conflict"
            );
        }
        Ok(())
    }

    pub(super) async fn cancel_transfer_claims(
        &self,
        destination: &Store,
        rejection: &TransferRejection,
    ) -> Result<()> {
        let board = &rejection.identity.source.board;
        let cancelled = TransferReservationsCancelled {
            decision: transfer_rejection_to_proto(rejection).into(),
        };
        self.record_transfer_progress(
            board,
            &RecordTransferProgress {
                id: rejection.id.clone(),
                event: TransferProcessEvent {
                    event: Some(cancelled.into()),
                },
            },
        )
        .await?;
        if let Some(plan) = self.reservation_plan(board, &rejection.id).await? {
            ensure!(
                destination
                    .apply_claims(&rejection.id, &plan, ClaimAction::Release)
                    .await?
                    .is_none(),
                "transfer reservation cancellation conflict"
            );
        }
        Ok(())
    }

    async fn apply_claims(
        &self,
        transfer: &TransferId,
        manifest: &TransferReservationManifest,
        action: ClaimAction,
    ) -> Result<Option<Rejection>> {
        let board = &manifest.destination_board;
        let root = &manifest.root_id;
        let owner = format!("{}/{root}", manifest.home_board);
        let mut acquiring = action;
        if action == ClaimAction::Acquire {
            self.backfill_batch_root(board, root).await?;
            if self
                .issue_book(board)
                .await?
                .transfers
                .moved
                .get(root)
                .is_some_and(|prior| prior.home == manifest.home_board)
            {
                acquiring = ClaimAction::Adopt;
            }
        }
        if self
            .transfer_claim(
                board,
                &thread_identity(root)?,
                &owner,
                transfer.as_str(),
                acquiring,
                None,
            )
            .await?
            != Reserved::Held
        {
            return Ok(Some(Rejection::ThreadCollision));
        }
        for id in &manifest.message_ids {
            let legacy = if action == ClaimAction::Acquire {
                self.backfill_batch_root(board, id).await?;
                self.legacy_message_owner(board, id).await?
            } else {
                None
            };
            if self
                .transfer_claim(
                    board,
                    &message_identity(id)?,
                    root,
                    transfer.as_str(),
                    acquiring,
                    legacy,
                )
                .await?
                != Reserved::Held
            {
                return Ok(Some(Rejection::MessageConflict));
            }
        }
        Ok(None)
    }
}
