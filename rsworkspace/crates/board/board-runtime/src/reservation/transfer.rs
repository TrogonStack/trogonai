use anyhow::Result;
use board_domain::reservation::{ClaimAction, ReservationError, TransferClaim};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};

use super::{Reserved, reservation_id};
use crate::{Family, Store};

impl Store {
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
