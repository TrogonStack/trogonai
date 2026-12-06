use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    ErrorCode, context::PublishErrorKind, message::PublishMessage, stream::RawMessageErrorKind,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use trogon_decider::EventData;
use trogon_decider_nats::{TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE, record_stream_message};
use trogon_std::uuid::{NowV7, UuidV7Generator};

use crate::Store;

#[derive(Default, Serialize, Deserialize)]
struct Projection<S> {
    cursor: u64,
    state: S,
}

impl Store {
    pub(crate) async fn tenant_projection<S: Default + Serialize + DeserializeOwned>(
        &self,
        head: u64,
        filter: &str,
        snapshot: &str,
        apply: impl Fn(S, &str, EventData<'_>) -> Result<S>,
    ) -> Result<S> {
        let cached = self.snapshots.entry(snapshot).await?;
        let expected = cached.as_ref().map_or(0, |e| e.revision);
        let mut state: Projection<S> = cached
            .and_then(|entry| serde_json::from_slice(&entry.value).ok())
            .filter(|state: &Projection<S>| state.cursor <= head)
            .unwrap_or_default();
        let mut replayed = 0;
        while state.cursor < head {
            let record = match self
                .stream
                .get_first_raw_message_by_subject(filter, state.cursor + 1)
                .await
            {
                Ok(msg) if msg.sequence <= head => msg,
                Ok(_) => break,
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(e) => return Err(e.into()),
            };
            state.cursor = record.sequence;
            let board = record
                .subject
                .split('.')
                .nth(3)
                .context("relationship subject missing board")?
                .to_owned();
            let record = record_stream_message(record, board.as_str())?;
            state.state = apply(
                state.state,
                &board,
                EventData::new(&record.event.r#type, &record.event.content),
            )?;
            replayed += 1;
        }
        if replayed >= 32 {
            let bytes = serde_json::to_vec(&state)?;
            let _ = self.snapshots.update(snapshot, bytes.into(), expected).await;
        }
        Ok(state.state)
    }

    pub(crate) async fn append_board_event_at(
        &self,
        head: u64,
        subject: String,
        kind: &str,
        actor: &str,
        payload: Vec<u8>,
    ) -> Result<bool> {
        let message = PublishMessage::build()
            .payload(payload.into())
            .header(TROGON_EVENT_TYPE, kind)
            .header(
                format!("{TROGON_EVENT_HEADER_PREFIX}actor"),
                actor
                    .parse::<async_nats::HeaderValue>()
                    .context("invalid issue actor header")?,
            );
        Ok(self.publish_event_at(head, subject, message).await?.is_some())
    }

    pub(crate) async fn publish_event_at(
        &self,
        head: u64,
        subject: String,
        message: PublishMessage,
    ) -> Result<Option<u64>> {
        let message = message
            .message_id(UuidV7Generator.now_v7().to_string())
            .expected_last_sequence(head);
        match self.js.send_publish(subject, message).await?.await {
            Ok(ack) => {
                ensure!(!ack.duplicate, "duplicate issue event identity");
                Ok(Some(ack.sequence))
            }
            Err(error)
                if error.kind() == PublishErrorKind::WrongLastSequence
                    || std::error::Error::source(&error)
                        .and_then(|e| e.downcast_ref::<async_nats::jetstream::Error>())
                        .is_some_and(|e| e.error_code() == ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}
