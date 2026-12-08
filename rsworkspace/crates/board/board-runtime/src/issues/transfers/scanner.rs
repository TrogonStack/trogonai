use anyhow::{Context, Result};
use async_nats::jetstream::stream::RawMessageErrorKind;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_proto::issues::{IssueBookEventCase, LedgerEvent};

use crate::{
    Store,
    issues::{TransferEvent, proto},
};

impl Store {
    pub(super) async fn discover_transfer_processes(&self, board: &str) -> Result<()> {
        let key = format!("transfer_scanner.{board}");
        let entry = self.snapshots.entry(&key).await?;
        let previous = entry.as_ref().map_or(0, |entry| entry.revision);
        let start = match entry {
            None => 0,
            Some(entry) => u64::from_be_bytes(
                entry
                    .value
                    .as_ref()
                    .try_into()
                    .context("invalid transfer scanner cursor")?,
            ),
        };
        let mut cursor = start;
        let subject = format!("trogonai.board.v1.events.{board}.issue.issues");
        let end = match self.stream().get_last_raw_message_by_subject(&subject).await {
            Ok(record) => record.sequence,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        while cursor < end {
            let record = self
                .stream()
                .get_first_raw_message_by_subject(&subject, cursor.checked_add(1).context("transfer cursor overflow")?)
                .await?;
            let kind = record
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("missing ledger event type")?;
            if let Some(event) = LedgerEvent::decode(EventData::new(kind.as_str(), &record.payload))?.into_decoded() {
                match event.event.as_ref() {
                    Some(IssueBookEventCase::TransferredOut(out)) if out.legacy_atomic => {
                        let transfer = proto::transfer_from_proto(&out.transfer)?;
                        self.adopt_historical_transfer(&transfer).await?;
                    }
                    Some(IssueBookEventCase::TransferLocked(_)) => {
                        if let Some(TransferEvent::Locked(lock)) = proto::decode_transfer(&event)? {
                            self.start_transfer_process(&lock).await?;
                        }
                    }
                    _ => {}
                }
            }
            cursor = record.sequence;
        }
        if cursor != start {
            match self
                .snapshots
                .update(&key, cursor.to_be_bytes().to_vec().into(), previous)
                .await
            {
                Ok(_) => {}
                Err(error) => {
                    let saved = self
                        .snapshots
                        .get(&key)
                        .await?
                        .context("missing transfer scanner cursor")?;
                    let saved =
                        u64::from_be_bytes(saved.as_ref().try_into().context("invalid transfer scanner cursor")?);
                    if saved < cursor {
                        return Err(error.into());
                    }
                }
            }
        }
        Ok(())
    }
}
