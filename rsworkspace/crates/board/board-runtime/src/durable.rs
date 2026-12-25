//! Named, long-lived consumers that drive Board's reactors.
//!
//! A reactor keeps one durable consumer for as long as it exists. The server remembers what the
//! reactor finished, so a restart resumes there, and a message stays with the reactor until it is
//! acknowledged.

use std::time::Duration;

use anyhow::{Context, Result};
use async_nats::jetstream::{
    AckKind, Message,
    consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull},
    stream::Stream,
};
use futures_util::TryStreamExt;

use crate::constants::{DURABLE_ACK_WAIT, DURABLE_CONCURRENCY, DURABLE_REOPEN_DELAY, DURABLE_RETRY_CEILING};

#[derive(Clone, Copy)]
pub(crate) struct Durable {
    pub(crate) name: &'static str,
    pub(crate) filter: &'static str,
    pub(crate) deliver: DeliverPolicy,
}

impl Durable {
    pub(crate) async fn open(&self, stream: &Stream) -> Result<PullConsumer> {
        stream
            .get_or_create_consumer(
                self.name,
                pull::Config {
                    durable_name: Some(self.name.to_owned()),
                    filter_subject: self.filter.to_owned(),
                    deliver_policy: self.deliver,
                    ack_policy: AckPolicy::Explicit,
                    ack_wait: DURABLE_ACK_WAIT,
                    ..Default::default()
                },
            )
            .await
            .with_context(|| format!("open consumer '{}'", self.name))
    }

    /// Hands every message to `handle` and settles it with the outcome. Never returns: a consumer
    /// that fails is opened again.
    pub(crate) async fn drive(&self, stream: &Stream, handle: impl AsyncFn(&Message) -> Result<Next>) {
        loop {
            let ended = async {
                self.open(stream)
                    .await?
                    .messages()
                    .await?
                    .map_err(anyhow::Error::from)
                    .try_for_each_concurrent(DURABLE_CONCURRENCY, async |message| {
                        let next = handle(&message).await;
                        settle(&message, next).await;
                        Ok(())
                    })
                    .await
            };
            if let Err(error) = ended.await {
                tracing::warn!(
                    consumer = self.name,
                    error = format!("{error:#}"),
                    "consumer stopped and will be reopened"
                );
            }
            tokio::time::sleep(DURABLE_REOPEN_DELAY).await;
        }
    }
}

/// What a reactor wants done with a message it worked on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Done,
    /// The message's work is not finished; deliver it again after this long.
    Again(Duration),
}

/// Acknowledges `message`, or asks for it again. A failure backs off with each delivery.
pub(crate) async fn settle(message: &Message, next: Result<Next>) {
    let ack = match next {
        Ok(Next::Done) => AckKind::Ack,
        Ok(Next::Again(delay)) => AckKind::Nak(Some(delay)),
        Err(error) => {
            let delivered = message.info().map_or(1, |info| info.delivered);
            tracing::warn!(subject = %message.subject, delivered, error = format!("{error:#}"), "Board reactor will retry");
            AckKind::Nak(Some(retry_delay(delivered)))
        }
    };
    if let Err(error) = message.ack_with(ack).await {
        tracing::warn!(subject = %message.subject, %error, "Board reactor could not settle a message");
    }
}

fn retry_delay(delivered: i64) -> Duration {
    let doublings = u32::try_from(delivered.max(1) - 1).unwrap_or(u32::MAX).min(16);
    Duration::from_secs(1)
        .saturating_mul(1 << doublings)
        .min(DURABLE_RETRY_CEILING)
}

#[cfg(test)]
mod tests;
