use anyhow::Result;
use board_domain::reservation::{ClaimAction, ReservationError, TransferClaim};
use trogon_decider_runtime::{CommandError, ConflictRetryLimit, DeciderRuntime, DecisionError, Native};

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
    ) -> Result<Reserved> {
        let key = reservation_id(identity);
        let aggregate = self.aggregate(board, Family::Reservation)?;
        let command = TransferClaim {
            key: &key,
            owner,
            transfer,
            action,
        };
        match DeciderRuntime::new(&aggregate, Native)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute(&command)
            .await
        {
            Ok(_) | Err(CommandError::Decision(DecisionError::Rejected(ReservationError::AlreadyHeld))) => {
                Ok(Reserved::Held)
            }
            Err(CommandError::Decision(DecisionError::Rejected(ReservationError::AlreadyReserved { owner }))) => {
                Ok(Reserved::Taken { owner })
            }
            Err(error) => Err(error.into()),
        }
    }
}
