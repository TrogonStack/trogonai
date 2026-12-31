use crate::access::Caller;
use crate::issues::proto::transfer_lock_to_proto;
use anyhow::{Context, Result};
use board_domain::board::source_admission::{AdmissionError, AdmitSourceTransfer, Outcome};
use board_domain::issue_book::{TransferId, TransferLock};
use board_domain::transfer_process::{ProcessError, RecordTransferProgress, TransferProcess};
use buffa::Message;
use sha2::{Digest, Sha256};
use trogon_decider::Evolve;
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DecisionError, ReadFrom, ReadStreamRequest, StreamRead,
};
use trogonai_board_issues_proto::v1::TransferProcessEvent;
use trogonai_board_issues_proto::v1::{TransferEffectConfirmed, TransferSourceAdmission, TransferStep};
use trogonai_board_proto::v1::SourceTransferAdmissionRecorded;

use crate::{Family, Store};

impl Store {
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
                .context("unexpected transfer process event")?;
            state = state.evolve(&event)?;
        }
        Ok(state)
    }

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

    pub(super) async fn admit_source_transfer(&self, lock: &TransferLock, caller: &Caller) -> Result<Outcome> {
        let board = &lock.identity.source.board;
        anyhow::ensure!(
            caller.actor() == lock.identity.actor,
            crate::access::AccessError::Denied
        );
        let digest: [u8; 32] = Sha256::digest(transfer_lock_to_proto(lock).encode_to_vec()).into();
        let aggregate = self.aggregate(board, Family::Board)?;
        let command = AdmitSourceTransfer {
            board,
            id: lock.id.as_str(),
            digest,
            caller: &caller.access,
            channel: &lock.issue.data.channel,
            is_author: caller.actor() == lock.issue.author,
        };
        let outcome = match CommandExecution::new(&aggregate, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(committed) => {
                committed
                    .state()
                    .source_admission(lock.id.as_str())
                    .context("source admission missing")?
                    .outcome
            }
            Err(CommandError::Decision(DecisionError::Rejected(AdmissionError::Recorded(outcome)))) => outcome,
            Err(error) => return Err(error.into()),
        };
        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::SourceAdmission)?;
        let receipt = SourceTransferAdmissionRecorded {
            transfer_id: lock.id.to_string(),
            input_digest: digest.into(),
            outcome,
        };
        let effect = TransferEffectConfirmed {
            step: TransferStep::SourceAuthorized,
            board: board.clone(),
            subject: format!("trogonai.board.v1.events.{board}.board.{board}"),
            input_digest: Sha256::digest(receipt.encode_to_vec()).to_vec(),
        };
        self.record_transfer_progress(
            board,
            &RecordTransferProgress {
                id: lock.id.clone(),
                event: TransferProcessEvent {
                    event: Some(TransferSourceAdmission { effect: effect.into() }.into()),
                },
            },
        )
        .await?;
        Ok(outcome)
    }

    pub(super) async fn record_thread_fenced(&self, lock: &TransferLock, manager: bool) -> Result<()> {
        let board = &lock.identity.source.board;
        let mut digest = Sha256::new();
        digest.update(transfer_lock_to_proto(lock).encode_to_vec());
        digest.update([u8::from(manager)]);
        let effect = TransferEffectConfirmed {
            step: TransferStep::ThreadFenced,
            board: board.to_owned(),
            subject: format!("trogonai.board.v1.events.{board}.thread.{}", lock.issue.thread_id),
            input_digest: digest.finalize().to_vec(),
        };
        self.record_transfer_progress(
            board,
            &RecordTransferProgress {
                id: lock.id.clone(),
                event: TransferProcessEvent {
                    event: Some(
                        trogonai_board_issues_proto::v1::__buffa::oneof::transfer_process_event::Event::ThreadFenced(
                            Box::new(effect),
                        ),
                    ),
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
            Err(CommandError::Decision(DecisionError::Rejected(ProcessError::AlreadyRecorded))) => Ok(false),
            Err(CommandError::Decision(DecisionError::Terminal(_))) => {
                self.transfer_process_state(board, &command.id)
                    .await?
                    .verify_recorded(&command.event)?;
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }
}
