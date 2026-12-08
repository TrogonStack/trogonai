use crate::issues::proto::transfer_lock_to_proto;
use anyhow::Result;
use board_domain::issue_book::TransferLock;
use board_domain::transfer_process::{ProcessError, RecordTransferProgress};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::issues::v1::TransferProcessEvent;

use crate::{Family, Store};

impl Store {
    pub(super) async fn start_transfer_process(&self, lock: &TransferLock) -> Result<()> {
        self.record_transfer_progress(
            &lock.identity.source.board,
            &RecordTransferProgress {
                id: lock.id.clone(),
                event: TransferProcessEvent {
                    event: Some(transfer_lock_to_proto(lock).into()),
                },
            },
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn record_transfer_progress(&self, board: &str, command: &RecordTransferProgress) -> Result<bool> {
        let aggregate = self.aggregate(board, Family::IssueTransfer)?;
        match CommandExecution::new(&aggregate, command)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(_) => Ok(true),
            Err(CommandError::Decide(ProcessError::AlreadyRecorded)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}
