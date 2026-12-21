use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    consumer::{AckPolicy, PullConsumer},
};
use futures_util::StreamExt;

use crate::activation::Event;

pub async fn consume(
    js: &jetstream::Context,
    stream: &str,
    consumer: &str,
    subject: &str,
    mut handle: impl FnMut(Event) -> Result<()>,
    once: bool,
) -> Result<()> {
    ensure!(
        subject.ends_with(".pull_request") && !subject.contains(['*', '>']),
        "expected one pull_request subject"
    );
    let subscription: PullConsumer = js
        .get_stream(stream)
        .await?
        .get_consumer(consumer)
        .await
        .map_err(anyhow::Error::from_boxed)?;
    let config = &subscription.cached_info().config;
    ensure!(
        config.ack_policy == AckPolicy::Explicit
            && config.durable_name.as_deref() == Some(consumer)
            && config.filter_subject == subject
            && config.filter_subjects.is_empty(),
        "expected a dedicated durable pull consumer with explicit acknowledgments and one exact filter"
    );
    let mut messages = subscription.stream().max_messages_per_batch(1).messages().await?;
    while let Some(item) = messages.next().await {
        let message = item?;
        ensure!(message.subject.as_str() == subject, "delivery on unexpected subject");
        let headers = message.headers.as_ref().context("missing GitHub delivery headers")?;
        let mut ids = headers.get_all(async_nats::header::NATS_MESSAGE_ID);
        let id = ids.next().context("missing message ID")?.as_str();
        ensure!(
            ids.next().is_none() && !id.trim().is_empty() && id != "unknown",
            "invalid message ID"
        );
        let mut names = headers.get_all("X-GitHub-Event");
        ensure!(
            names.next().is_some_and(|v| v.as_str() == "pull_request") && names.next().is_none(),
            "invalid event header"
        );
        handle(Event {
            source: "github.pull_request".into(),
            id: id.into(),
            payload: serde_json::from_slice(&message.payload)?,
        })?;
        message
            .double_ack()
            .await
            .map_err(|e| anyhow::anyhow!("acknowledgement failed: {e}"))?;
        if once {
            return Ok(());
        }
    }
    anyhow::bail!("consumer ended")
}
