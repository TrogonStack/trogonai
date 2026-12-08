use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::transfer_process::RecordTransferProgress;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_proto::issues::{IssueBookEventCase, LedgerEvent, v1};

use super::{Transfer, errors::InvalidDiscoveryRecordError};
use crate::Store;

impl Store {
    async fn historical_transfer_record(
        &self,
        subject: &str,
        transfer: &v1::Transfer,
        kind: &str,
    ) -> Result<Option<v1::HistoricalTransferRecord>> {
        let mut from = 1;
        loop {
            let record = match self.stream().get_first_raw_message_by_subject(subject, from).await {
                Ok(record) => record,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            from = record.sequence + 1;
            if record
                .headers
                .get(TROGON_EVENT_TYPE)
                .is_none_or(|tag| tag.as_str() != kind)
            {
                continue;
            }
            let decoded = LedgerEvent::decode(EventData::new(kind, &record.payload))
                .map_err(|err| InvalidDiscoveryRecordError(err.to_string()))?
                .into_decoded()
                .ok_or_else(|| InvalidDiscoveryRecordError("invalid historical transfer record".into()))?;
            let observed = match decoded.event.as_ref() {
                Some(IssueBookEventCase::TransferredOut(departure)) if departure.legacy_atomic => {
                    departure.transfer.as_option()
                }
                Some(IssueBookEventCase::TransferredIn(arrival)) if arrival.legacy_atomic => {
                    arrival.transfer.as_option()
                }
                _ => None,
            };
            if let Some(observed) = observed
                && observed.receipt.transfer_id == transfer.receipt.transfer_id
            {
                ensure!(
                    observed == transfer,
                    "historical transfer evidence differs from receipt"
                );
                return Ok(Some(v1::HistoricalTransferRecord {
                    subject: subject.into(),
                    sequence: record.sequence,
                }));
            }
        }
    }

    pub(super) async fn adopt_historical_transfer(&self, transfer: &Transfer) -> Result<bool> {
        let board = &transfer.receipt.source.board;
        let source = format!("trogonai.board.v1.events.{board}.issue.issues");
        let destination = format!(
            "trogonai.board.v1.events.{}.issue.issues",
            transfer.receipt.destination.board
        );
        let record = crate::issues::proto::transfer_to_proto(transfer);
        let Some(departure) = self
            .historical_transfer_record(&source, &record, "issue.transferred_out")
            .await?
        else {
            return Ok(false);
        };
        // Both ledger records belonged to one atomic append on this broker.
        let arrival = self
            .historical_transfer_record(&destination, &record, "issue.transferred_in")
            .await?
            .ok_or_else(|| InvalidDiscoveryRecordError("missing arrival in historical atomic transfer".into()))?;
        ensure!(
            arrival.sequence > departure.sequence,
            InvalidDiscoveryRecordError("historical arrival precedes departure".into())
        );
        self.record_transfer_progress(
            board,
            &RecordTransferProgress {
                id: transfer.id(),
                event: v1::TransferProcessEvent {
                    event: Some(
                        v1::HistoricalTransferAdopted {
                            transfer: record.into(),
                            departure: departure.into(),
                            arrival: arrival.into(),
                        }
                        .into(),
                    ),
                },
            },
        )
        .await?;
        Ok(true)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
