use crate::Store;
use anyhow::{Context, Result};
use async_nats::jetstream::message::PublishMessage;
use trogon_decider_nats::{TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE};
use trogon_std::uuid::{NowV7, UuidV7Generator};

impl Store {
    pub(crate) async fn seed_fixture_event(
        &self,
        prior_sequence: u64,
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
                    .context("invalid fixture actor")?,
            )
            .message_id(UuidV7Generator.now_v7().to_string());
        let ack = self.js.send_publish(subject, message).await?.await?;
        Ok(!ack.duplicate && prior_sequence.checked_add(1) == Some(ack.sequence))
    }
}
