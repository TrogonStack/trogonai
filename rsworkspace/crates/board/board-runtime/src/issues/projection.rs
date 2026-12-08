use anyhow::{Context, Result};
use async_nats::jetstream::stream::RawMessageErrorKind;
use trogon_decider::EventData;
use trogon_decider_nats::record_stream_message;
use trogon_decider_runtime::{
    Snapshot, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType, StreamPosition,
    snapshot::{EncodedSnapshot, decode_snapshot, encode_snapshot},
};

use crate::Store;

#[derive(serde::Deserialize)]
pub(crate) struct LegacyProjection<S> {
    pub(crate) cursor: u64,
    pub(crate) state: S,
}

pub(super) trait IssueProjection: Default {
    const FILTER: &'static str;
    const KEY: &'static str;
    type Payload: SnapshotPayloadEncode + SnapshotPayloadDecode + SnapshotType;

    fn restore_legacy(state: serde_json::Value) -> Result<Self>;
    fn restore(payload: Self::Payload) -> Result<Self>;
    fn snapshot(&self) -> Self::Payload;
    fn apply(&mut self, board: &str, record: EventData<'_>) -> Result<()>;
}

impl Store {
    pub(super) async fn issue_projection<P: IssueProjection>(&self, head: u64) -> Result<P> {
        let cached = self.snapshots.entry(P::KEY).await?;
        let expected = cached.as_ref().map_or(0, |entry| entry.revision);
        let (mut cursor, mut state) = cached
            .and_then(|entry| {
                let Ok(encoded) = EncodedSnapshot::from_bytes(&entry.value) else {
                    let legacy: LegacyProjection<serde_json::Value> = serde_json::from_slice(&entry.value).ok()?;
                    if legacy.cursor > head {
                        return None;
                    }
                    return Some((legacy.cursor, P::restore_legacy(legacy.state).ok()?));
                };
                if encoded.position.as_u64() > head {
                    return None;
                }
                let snapshot = decode_snapshot::<P::Payload>(encoded).ok()?;
                Some((snapshot.position.as_u64(), P::restore(snapshot.payload).ok()?))
            })
            .unwrap_or_default();
        let mut replayed = 0_u64;
        while cursor < head {
            let message = match self
                .stream
                .get_first_raw_message_by_subject(P::FILTER, cursor + 1)
                .await
            {
                Ok(message) if message.sequence <= head => message,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            cursor = message.sequence;
            let board = message
                .subject
                .split('.')
                .nth(4)
                .context("issue projection subject missing board")?
                .to_owned();
            let record = record_stream_message(message, board)?;
            state.apply(
                &record.stream_id,
                EventData::new(&record.event.r#type, &record.event.content),
            )?;
            replayed += 1;
        }
        if replayed >= 32 {
            let snapshot = Snapshot::new(StreamPosition::try_new(cursor)?, state.snapshot());
            let bytes = encode_snapshot(&snapshot)?.into_bytes()?;
            let _ = self.snapshots.update(P::KEY, bytes.into(), expected).await;
        }
        Ok(state)
    }
}
