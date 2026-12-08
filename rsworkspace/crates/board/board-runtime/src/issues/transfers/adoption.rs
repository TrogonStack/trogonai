use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::transfer_process::RecordTransferProgress;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_proto::issues::{IssueBookEventCase, LedgerEvent, v1};

use super::{Transfer, errors::InvalidDiscoveryRecordError};
use crate::Store;

impl Store {
    pub(super) async fn adopt_historical_transfer(&self, transfer: &Transfer, departure_sequence: u64) -> Result<bool> {
        let board = &transfer.receipt.source.board;
        let state = self.transfer_process_state(board, &transfer.id()).await?;
        if state.lock().is_some() {
            return Ok(false);
        }
        if state.is_complete() {
            return Ok(true);
        }
        let source = format!("trogonai.board.v1.events.{board}.issue.issues");
        let destination = format!(
            "trogonai.board.v1.events.{}.issue.issues",
            transfer.receipt.destination.board
        );
        let record = crate::issues::proto::transfer_to_proto(transfer);
        let departure = v1::HistoricalTransferRecord {
            subject: source,
            sequence: departure_sequence,
        };
        // The deployed atomic batch appended arrival immediately after departure.
        let sequence = departure_sequence
            .checked_add(1)
            .context("departure sequence overflow")?;
        let raw = match self.stream().get_raw_message(sequence).await {
            Ok(raw) => raw,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {
                return Err(InvalidDiscoveryRecordError("missing arrival in historical atomic transfer".into()).into());
            }
            Err(error) => return Err(error.into()),
        };
        let kind = "issue.transferred_in";
        ensure!(
            raw.subject.as_str() == destination
                && raw
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .is_some_and(|tag| tag.as_str() == kind),
            InvalidDiscoveryRecordError("unexpected historical arrival subject or type".into())
        );
        let decoded = LedgerEvent::decode(EventData::new(kind, &raw.payload))
            .map_err(|error| InvalidDiscoveryRecordError(error.to_string()))?
            .into_decoded();
        ensure!(
            matches!(decoded.as_ref().and_then(|event| event.event.as_ref()), Some(IssueBookEventCase::TransferredIn(arrival)) if arrival.legacy_atomic && arrival.transfer.as_option() == Some(&record)),
            InvalidDiscoveryRecordError("historical transfer evidence differs from receipt".into())
        );
        let arrival = v1::HistoricalTransferRecord {
            subject: destination,
            sequence,
        };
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
