use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self, AckKind,
    consumer::{AckPolicy, PullConsumer},
};
use futures_util::StreamExt;
use std::io::Write;
use trogon_nats::jetstream::{
    ClaimBucket, ClaimBucketHeader, ClaimResolveError, ClaimResolver, HEADER_CLAIM_BUCKET, HEADER_CLAIM_CHECK,
    HEADER_CLAIM_KEY, NatsObjectStore, is_claim,
};

use crate::activation::{Connector, ContextRejected, Event};

#[cfg(test)]
mod tests;

/// A valid delivery that cannot be accepted until earlier work finishes.
#[derive(Debug)]
pub struct DeliveryBusy;

impl std::fmt::Display for DeliveryBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("workflow is busy")
    }
}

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
        let outcome = match delivery_headers(message.headers.as_ref()) {
            Some((id, headers)) => {
                let body = message.payload.clone();
                if headers.get(HEADER_CLAIM_CHECK).is_some() {
                    let invalid_bucket = resolver.is_none()
                        && headers
                            .get(HEADER_CLAIM_BUCKET)
                            .is_some_and(|name| ClaimBucketHeader::new(name.as_str()).parse().is_err());
                    if !connector.supports_claim_checks()
                        || !is_claim(headers)
                        || !body.is_empty()
                        || headers.get(HEADER_CLAIM_KEY).is_none()
                        || invalid_bucket
                    {
                        terminal_claim_error(&mut std::io::stderr(), id)
                    } else {
                        let resolver = resolver.as_ref().context("claim check requires --claim-bucket")?;
                        match resolver.resolve(Some(headers), body).await {
                            Ok(body) => {
                                decode_delivery(connector, id, headers, &body, &mut handle, &mut std::io::stderr())?
                            }
                            Err(ClaimResolveError::UnnamableBucket { .. }) => {
                                terminal_claim_error(&mut std::io::stderr(), id)
                            }
                            Err(error) => return Err(error.into()),
                        }
                    }
                } else {
                    decode_delivery(connector, id, headers, &body, &mut handle, &mut std::io::stderr())?
                }
            }
            None => AckKind::Term,
        };
        message
            .double_ack_with(outcome)
            .await
            .map_err(|e| anyhow::anyhow!("acknowledgement failed: {e}"))?;
        if once {
            return Ok(());
        }
    }
    anyhow::bail!("consumer ended")
}

fn delivery_headers(headers: Option<&async_nats::HeaderMap>) -> Option<(&str, &async_nats::HeaderMap)> {
    let headers = headers?;
    let mut ids = headers.get_all(async_nats::header::NATS_MESSAGE_ID);
    let id = ids.next()?.as_str();
    (ids.next().is_none() && !id.trim().is_empty() && id != "unknown").then_some((id, headers))
}

fn decode_delivery(
    connector: &dyn Connector,
    id: &str,
    headers: &async_nats::HeaderMap,
    body: &[u8],
    handle: &mut impl FnMut(Event) -> Result<()>,
    output: &mut impl Write,
) -> Result<AckKind> {
    match connector.decode(id, headers, body) {
        Ok(Some(event)) => {
            ensure!(event.id == id, "connector changed the delivery ID");
            match handle(event) {
                Ok(()) => Ok(AckKind::Ack),
                Err(error) if error.is::<DeliveryBusy>() => Ok(AckKind::Nak(Some(std::time::Duration::from_secs(5)))),
                Err(error) if error.is::<ContextRejected>() => {
                    report_rejection(output, id, "required context unavailable");
                    Ok(AckKind::Term)
                }
                Err(error) => Err(error),
            }
        }
        Ok(None) => Ok(AckKind::Ack),
        Err(_) => Ok(terminal_decode_error(output, id)),
    }
}

fn terminal_claim_error(output: &mut impl Write, id: &str) -> AckKind {
    report_rejection(output, id, "malformed claim check");
    AckKind::Term
}

fn terminal_decode_error(output: &mut impl Write, id: &str) -> AckKind {
    report_rejection(output, id, "connector rejected delivery");
    AckKind::Term
}

fn report_rejection(output: &mut impl Write, id: &str, reason: &str) {
    let _ = writeln!(output, "terminating invalid workflow delivery {id}: {reason}");
}
