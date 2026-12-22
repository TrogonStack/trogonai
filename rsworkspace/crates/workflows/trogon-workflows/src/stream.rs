use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    consumer::{AckPolicy, PullConsumer},
};
use futures_util::StreamExt;
use trogon_nats::jetstream::{ClaimBucket, ClaimResolver, HEADER_CLAIM_CHECK, NatsObjectStore, is_claim};

use crate::activation::{Connector, Event};

pub struct Subscription<'a> {
    pub stream: &'a str,
    pub consumer: &'a str,
    pub subject: &'a str,
    pub claim_bucket: Option<ClaimBucket>,
}

pub async fn consume(
    js: &jetstream::Context,
    subscription: Subscription<'_>,
    connector: &dyn Connector,
    mut handle: impl FnMut(Event) -> Result<()>,
    once: bool,
) -> Result<()> {
    let Subscription {
        stream,
        consumer,
        subject,
        claim_bucket,
    } = subscription;
    ensure!(
        !subject.trim().is_empty() && !subject.contains(['*', '>']),
        "expected one exact event subject"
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
    let resolver = match claim_bucket {
        Some(bucket) => Some(ClaimResolver::new(
            NatsObjectStore::bind_claim_bucket(js, bucket).await?,
        )),
        None => None,
    };
    let mut messages = subscription.stream().max_messages_per_batch(1).messages().await?;
    while let Some(item) = messages.next().await {
        let message = item?;
        ensure!(message.subject.as_str() == subject, "delivery on unexpected subject");
        let headers = message.headers.as_ref().context("missing delivery headers")?;
        let mut ids = headers.get_all(async_nats::header::NATS_MESSAGE_ID);
        let id = ids.next().context("missing message ID")?.as_str();
        ensure!(
            ids.next().is_none() && !id.trim().is_empty() && id != "unknown",
            "invalid message ID"
        );
        let mut body = message.payload.clone();
        if headers.get(HEADER_CLAIM_CHECK).is_some() {
            ensure!(is_claim(headers) && message.payload.is_empty(), "invalid claim check");
            let resolver = resolver.as_ref().context("claim check requires --claim-bucket")?;
            body = resolver.resolve(Some(headers), body).await?;
        }
        if let Some(event) = connector.decode(id, headers, &body)? {
            ensure!(event.id == id, "connector changed the delivery ID");
            handle(event)?;
        }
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
