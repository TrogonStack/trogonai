use anyhow::Result;
use board_domain::reservation::{ClaimAction, ReservationError, TransferClaim};
use futures_util::StreamExt;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};

use super::{Reserved, message_identity, reservation_id, thread_identity};
use crate::{Family, Store, issues::admission::history::RootOwner};

impl Store {
    pub(crate) async fn reserve_native_root(&self, board: &str, thread: &str, fingerprint: [u8; 32]) -> Result<()> {
        self.backfill_batch_root(board, thread).await?;
        let identity = thread_identity(thread)?;
        let home = self.issue_storage_home(board, thread).await?;
        let owner = format!("{home}/{thread}");
        anyhow::ensure!(
            self.reserve_fingerprinted(board, &identity, &owner, Some(fingerprint), || async { Ok(None) })
                .await?
                == Reserved::Held,
            board_domain::thread::ThreadError::ThreadExists
        );
        self.reserve_message_id(board, thread, thread, Some(fingerprint)).await
    }

    pub(crate) async fn backfill_batch_root(&self, board: &str, thread: &str) -> Result<()> {
        if !crate::valid_id(thread, "thr-") {
            return Ok(());
        }
        let legacy_issue = self.historical_issue_creation(board, thread).await?;
        let mut accepted_batch = false;
        let filter = format!("trogonai.board.v1.events.{board}.task_batch.*");
        let mut subjects = self.stream.info_with_subjects(filter).await?;
        while let Some(record) = subjects.next().await {
            let (subject, _) = record?;
            let latest = self.stream.get_last_raw_message_by_subject(&subject).await?;
            if legacy_issue.is_none()
                && latest
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .is_none_or(|kind| kind.as_str() != "task.batch_accepted")
            {
                continue;
            }
            let Some((accepted, index)) = self.historical_batch_acceptance(&subject, thread).await? else {
                continue;
            };
            if legacy_issue.is_some()
                && let Some((winner, _)) = self
                    .historical_root_decision(board, &subject, index, thread, accepted)
                    .await?
            {
                match winner {
                    Some(RootOwner::Batch) => {}
                    Some(RootOwner::Issue) => continue,
                    None => return Ok(()),
                }
            }
            accepted_batch = true;
            let batch = format!("{subject}/accepted/{accepted}");
            for (identity, owner) in [
                (thread_identity(thread)?, format!("{board}/{thread}")),
                (message_identity(thread)?, thread.to_owned()),
            ] {
                let claimed = self
                    .transfer_claim(board, &identity, &owner, &batch, ClaimAction::Adopt, None)
                    .await?;
                anyhow::ensure!(
                    claimed == Reserved::Held,
                    "legacy accepted batch collides with a reservation"
                );
            }
        }
        if !accepted_batch && let Some((_, issue)) = legacy_issue {
            let fingerprint = crate::issues::issue_root_command(&issue, issue.number).fingerprint()?;
            for (identity, owner) in [
                (thread_identity(thread)?, format!("{board}/{thread}")),
                (message_identity(thread)?, thread.to_owned()),
            ] {
                anyhow::ensure!(
                    self.reserve_fingerprinted(board, &identity, &owner, Some(fingerprint), || async { Ok(None) })
                        .await?
                        == Reserved::Held,
                    board_domain::thread::ThreadError::ThreadExists
                );
            }
        }
        Ok(())
    }

    pub(crate) async fn transfer_claim(
        &self,
        board: &str,
        identity: &str,
        owner: &str,
        transfer: &str,
        action: ClaimAction,
        legacy: Option<String>,
    ) -> Result<Reserved> {
        let key = reservation_id(identity);
        let aggregate = self.aggregate(board, Family::Reservation)?;
        if let Some(prior) = legacy {
            self.reserve(board, identity, &prior, || async { Ok(None) }).await?;
        }
        let command = TransferClaim {
            key: &key,
            owner,
            transfer,
            action,
        };
        match CommandExecution::new(&aggregate, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(_) | Err(CommandError::Decide(ReservationError::AlreadyHeld)) => Ok(Reserved::Held),
            Err(CommandError::Decide(ReservationError::AlreadyReserved { owner })) => Ok(Reserved::Taken { owner }),
            Err(error) => Err(error.into()),
        }
    }
}
