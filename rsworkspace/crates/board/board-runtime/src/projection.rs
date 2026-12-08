use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{ErrorCode, context::PublishErrorKind, message::PublishMessage};
use trogon_decider_nats::{TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE};
use trogon_std::uuid::{NowV7, UuidV7Generator};

use crate::Store;

impl Store {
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
