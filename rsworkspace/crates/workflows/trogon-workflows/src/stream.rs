use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self, AckKind,
    consumer::{AckPolicy, PullConsumer},
};
use futures_util::StreamExt;
use std::io::Write;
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
        let outcome = match delivery_headers(message.headers.as_ref()) {
            Some((id, headers)) => {
                let mut body = message.payload.clone();
                if headers.get(HEADER_CLAIM_CHECK).is_some() {
                    ensure!(is_claim(headers) && body.is_empty(), "invalid claim check");
                    let resolver = resolver.as_ref().context("claim check requires --claim-bucket")?;
                    body = resolver.resolve(Some(headers), body).await?;
                }
                match connector.decode(id, headers, &body) {
                    Ok(Some(event)) => {
                        ensure!(event.id == id, "connector changed the delivery ID");
                        handle(event)?;
                        AckKind::Ack
                    }
                    Ok(None) => AckKind::Ack,
                    Err(error) => terminal_decode_error(&mut std::io::stderr(), id, &error),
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

fn report_decode_error(output: &mut impl Write, id: &str, error: &dyn std::fmt::Display) -> std::io::Result<()> {
    writeln!(output, "terminating invalid workflow delivery {id}: {error}")
}

fn terminal_decode_error(output: &mut impl Write, id: &str, error: &dyn std::fmt::Display) -> AckKind {
    let _ = report_decode_error(output, id, error);
    AckKind::Term
}

#[cfg(test)]
mod tests {
    use super::{AckKind, terminal_decode_error};

    #[test]
    fn reports_permanently_rejected_delivery_without_payload() {
        let mut output = Vec::new();
        assert!(matches!(
            terminal_decode_error(&mut output, "delivery-1", &"missing repository name"),
            AckKind::Term
        ));
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "terminating invalid workflow delivery delivery-1: missing repository name\n"
        );
    }
}
