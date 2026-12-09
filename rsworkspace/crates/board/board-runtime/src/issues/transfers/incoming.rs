use std::collections::BTreeMap;

use crate::issues::StoredIssueRecord;
use anyhow::{Result, ensure};
use trogon_decider::EventData;
use trogonai_proto::issues::{state_v1, v1};

use super::Transfer;
use crate::Store;
use crate::issues::projection::IssueProjection;
use crate::issues::proto::{transfer_from_proto, transfer_to_proto};

#[derive(Default)]
struct IncomingTransfers {
    owners: BTreeMap<String, Transfer>,
}

fn owner_key(transfer: &Transfer) -> String {
    format!("{}/{}", transfer.home, transfer.receipt.destination.id)
}

impl IssueProjection for IncomingTransfers {
    const FILTER: &str = "trogonai.board.v1.events.*.issue_owner.*";
    const KEY: &str = "tenant.issue_transfers.v1";
    type Payload = state_v1::IncomingTransfersSnapshot;

    fn restore_legacy(state: serde_json::Value) -> Result<Self> {
        let entries: BTreeMap<String, serde_json::Value> = serde_json::from_value(state)?;
        let mut owners = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            let transfer = trogonai_proto::issues::decode_legacy_owner(&serde_json::to_vec(&value)?)?;
            ensure!(
                key == owner_key(&transfer_from_proto(&transfer)?),
                "legacy transfer owner key differs"
            );
            owners.push(transfer);
        }
        Self::restore(state_v1::IncomingTransfersSnapshot { owners })
    }

    fn restore(payload: Self::Payload) -> Result<Self> {
        let mut owners = BTreeMap::new();
        for owner in payload.owners {
            let transfer = transfer_from_proto(&owner)?;
            transfer.validate()?;
            crate::board_id(&transfer.home)?;
            crate::board_id(&transfer.receipt.source.board)?;
            crate::board_id(&transfer.receipt.destination.board)?;
            crate::thread_id(&transfer.receipt.destination.id)?;
            ensure!(
                owners.insert(owner_key(&transfer), transfer).is_none(),
                "duplicate transfer owner"
            );
        }
        Ok(Self { owners })
    }

    fn snapshot(&self) -> Self::Payload {
        state_v1::IncomingTransfersSnapshot {
            owners: self.owners.values().map(transfer_to_proto).collect(),
        }
    }

    fn apply(&mut self, _: &str, record: EventData<'_>) -> Result<()> {
        let transfer = transfer_from_proto(&v1::Transfer::read_record(record.payload)?)?;
        self.owners.insert(owner_key(&transfer), transfer);
        Ok(())
    }
}

impl Store {
    pub(crate) async fn incoming_transfers(&self, board: &str) -> Result<Vec<Transfer>> {
        let head = self.stream.get_info().await?.state.last_sequence;
        Ok(self
            .issue_projection::<IncomingTransfers>(head)
            .await?
            .owners
            .into_values()
            .filter(|transfer| transfer.receipt.destination.board == board && transfer.home != board)
            .collect())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
