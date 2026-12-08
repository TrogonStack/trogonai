use super::errors::InvalidDiscoveryRecordError;
use anyhow::{Context, Result};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::transfer_process::ProcessError;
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
        let mut previous = entry.as_ref().map_or(0, |entry| entry.revision);
        let mut cursor = match entry {
            None => 0,
            Some(entry) => u64::from_be_bytes(
                entry
                    .value
                    .as_ref()
                    .try_into()
                    .context("invalid transfer scanner cursor")?,
            ),
        };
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
            if record.sequence > end {
                break;
            }
            let result: Result<()> = async {
                let kind = record
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .ok_or_else(|| InvalidDiscoveryRecordError("missing ledger event type".into()))?;
                if let Some(event) = LedgerEvent::decode(EventData::new(kind.as_str(), &record.payload))
                    .map_err(|err| InvalidDiscoveryRecordError(err.to_string()))?
                    .into_decoded()
                {
                    match event.event.as_ref() {
                        Some(IssueBookEventCase::TransferredOut(out)) if out.legacy_atomic => {
                            let transfer = proto::transfer_from_proto(&out.transfer)
                                .map_err(|err| InvalidDiscoveryRecordError(err.to_string()))?;
                            self.adopt_historical_transfer(&transfer, record.sequence).await?;
                        }
                        Some(IssueBookEventCase::TransferLocked(_)) => {
                            if let Some(TransferEvent::Locked(lock)) = proto::decode_transfer(&event)
                                .map_err(|err| InvalidDiscoveryRecordError(err.to_string()))?
                            {
                                self.start_transfer_process(&lock).await?;
                            }
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                if !error
                    .chain()
                    .any(|cause| cause.is::<InvalidDiscoveryRecordError>() || cause.is::<ProcessError>())
                {
                    return Err(error);
                }
                let marker = format!("transfer_scanner_poison.{board}.{}", record.sequence);
                if let Err(failure) = self
                    .snapshots
                    .create(&marker, error.to_string().into_bytes().into())
                    .await
                    && self.snapshots.get(&marker).await?.is_none()
                {
                    return Err(failure.into());
                }
                tracing::error!(board,sequence=record.sequence,key=%marker,%error,"quarantined transfer discovery record");
            }
            cursor = record.sequence;
            match self
                .snapshots
                .update(&key, cursor.to_be_bytes().to_vec().into(), previous)
                .await
            {
                Ok(version) => previous = version,
                Err(error) => {
                    let saved = self
                        .snapshots
                        .entry(&key)
                        .await?
                        .context("missing transfer scanner cursor")?;
                    previous = saved.revision;
                    let saved = u64::from_be_bytes(
                        saved
                            .value
                            .as_ref()
                            .try_into()
                            .context("invalid transfer scanner cursor")?,
                    );
                    if saved < cursor {
                        return Err(error.into());
                    }
                    cursor = saved;
                }
            }
        }
        Ok(())
    }
}
