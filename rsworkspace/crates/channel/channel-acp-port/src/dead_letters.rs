//! Where an inbound message goes once the bridge has given up on it.
//!
//! JetStream stops redelivering a message after `max_deliver` attempts and, on
//! its own, keeps nothing of it but a core-NATS advisory that only a subscriber
//! listening at that moment ever sees. A message that keeps failing (a claim
//! whose object expired, a bucket misconfiguration, a payload the pipeline
//! cannot handle) would cost a few loud failures and then silence. So the
//! bridge decides for itself: when a delivery fails and it was the last one, the
//! message is copied here, with where it came from and why it failed, and only
//! then terminated, so there is always something to inspect or replay.

#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::time::Duration;

use async_nats::jetstream::{self, AckKind};
use trogon_nats::jetstream::{
    NatsJetStreamClient, PublishOutcome, is_create_stream_already_exists, is_get_stream_not_found, publish_event,
};

use crate::delivery_limit::DeliveryLimit;

/// How long a dead letter is kept. Long enough for someone to notice, look and
/// replay after a weekend or a holiday; it is not an archive.
pub(crate) const DEAD_LETTER_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The stream a dead letter came from.
pub const HEADER_SOURCE_STREAM: &str = "Trogon-Dead-Letter-Stream";
/// How long to wait for the dead-letter stream to confirm it stored a copy
/// before giving up on it, so a stalled server cannot hold the chat's lane.
const STORE_TIMEOUT: Duration = Duration::from_secs(10);

/// The subject it was published to there, which names its platform and kind.
pub const HEADER_SOURCE_SUBJECT: &str = "Trogon-Dead-Letter-Subject";
/// Its sequence in that stream, which is what a replay fetches it by while the
/// stream still retains it.
pub const HEADER_SOURCE_SEQUENCE: &str = "Trogon-Dead-Letter-Sequence";
/// How many deliveries it took before the bridge gave up.
pub const HEADER_DELIVERIES: &str = "Trogon-Dead-Letter-Deliveries";
/// The failure of the last delivery, with its causes, on one line.
pub const HEADER_ERROR: &str = "Trogon-Dead-Letter-Error";

/// Why a last delivery could not be settled as a dead letter. Unless the copy
/// was stored (only [`Terminate`](Self::Terminate)), JetStream drops the
/// message with nothing kept of it.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DeadLetterError {
    #[error("message carries no JetStream delivery info")]
    Info(#[source] async_nats::Error),
    #[error("failed to publish the dead letter")]
    Publish(#[source] jetstream::context::PublishError),
    #[error("the dead-letter stream did not confirm storing the copy")]
    Store(#[source] jetstream::context::PublishError),
    #[error("the dead-letter stream did not confirm storing the copy within {0:?}")]
    StoreTimedOut(Duration),
    #[error("failed to store the dead letter's payload")]
    Payload(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("dead letter stored, but the original could not be terminated")]
    Terminate(#[source] async_nats::Error),
}

/// Why the dead-letter stream could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum EnsureDeadLettersError {
    #[error("failed to look up dead-letter stream '{stream}'")]
    Get {
        stream: String,
        #[source]
        source: jetstream::context::GetStreamError,
    },
    #[error("failed to create dead-letter stream '{stream}'")]
    Create {
        stream: String,
        #[source]
        source: jetstream::context::CreateStreamError,
    },
}

/// What became of a failed delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// Deliveries remain, so it is left for JetStream to redeliver.
    Retry { delivered: i64 },
    /// That was the last delivery: it is stored as a dead letter and terminated.
    DeadLettered { delivered: i64 },
}

/// The dead-letter stream of one environment, shared by every bridge in it:
/// `CHANNEL_DEAD_LETTERS_{prefix}`, one subject per source stream.
pub struct DeadLetters {
    js: NatsJetStreamClient,
    subject_prefix: String,
    limit: DeliveryLimit,
}

impl DeadLetters {
    /// Open the environment's dead-letter stream, creating it if this is the
    /// first bridge to need it. `limit` is the inbound consumer's own: the
    /// delivery that reaches it is the last one.
    ///
    /// Looked up before it is created, and created only when the lookup says it
    /// is not there: a create is also an update, so falling through to one on
    /// any other failure could reconfigure a stream that is already holding
    /// dead letters.
    pub async fn ensure(
        js: &jetstream::Context,
        prefix: &str,
        limit: DeliveryLimit,
    ) -> Result<Self, EnsureDeadLettersError> {
        let stream = format!("CHANNEL_DEAD_LETTERS_{prefix}");
        let subject_prefix = format!("channel.dead_letters.{prefix}");
        match js.get_stream(&stream).await {
            Ok(_) => {}
            Err(source) if is_get_stream_not_found(&source) => {
                let created = js
                    .create_stream(jetstream::stream::Config {
                        name: stream.clone(),
                        subjects: vec![format!("{subject_prefix}.>")],
                        max_age: DEAD_LETTER_RETENTION,
                        storage: jetstream::stream::StorageType::File,
                        ..Default::default()
                    })
                    .await;
                match created {
                    Ok(_) => {}
                    // Another bridge in the environment created it first.
                    Err(source) if is_create_stream_already_exists(&source) => {}
                    Err(source) => return Err(EnsureDeadLettersError::Create { stream, source }),
                }
            }
            Err(source) => return Err(EnsureDeadLettersError::Get { stream, source }),
        }
        Ok(Self {
            js: NatsJetStreamClient::new(js.clone()),
            subject_prefix,
            limit,
        })
    }

    /// Settle a delivery that failed. Only the last allowed delivery is
    /// dead-lettered; any earlier one is left for redelivery.
    ///
    /// The copy is published, and confirmed stored, before the original is
    /// terminated, so a failure in between leaves the copy rather than nothing.
    /// It carries a message id derived from the original's place in its
    /// stream, which makes storing it idempotent: settling the same delivery
    /// again, or republishing the copy within the stream's duplicate window,
    /// does not store a second one.
    pub(crate) async fn settle(
        &self,
        msg: &jetstream::Message,
        error: &dyn std::error::Error,
    ) -> Result<Settled, DeadLetterError> {
        let info = msg.info().map_err(DeadLetterError::Info)?;
        let delivered = info.delivered;
        if !self.limit.is_last(delivered) {
            return Ok(Settled::Retry { delivered });
        }

        let mut headers = msg.headers.clone().unwrap_or_default();
        headers.insert(HEADER_SOURCE_STREAM, info.stream);
        headers.insert(HEADER_SOURCE_SUBJECT, msg.subject.as_str());
        headers.insert(HEADER_SOURCE_SEQUENCE, info.stream_sequence.to_string());
        headers.insert(HEADER_DELIVERIES, delivered.to_string());
        headers.insert(HEADER_ERROR, one_line(error));
        headers.insert(
            async_nats::header::NATS_MESSAGE_ID,
            format!("{}:{}", info.stream, info.stream_sequence),
        );
        let subject = format!("{}.{}", self.subject_prefix, info.stream);

        match publish_event(&self.js, subject, headers, msg.payload.clone(), STORE_TIMEOUT).await {
            PublishOutcome::Published(_) => {}
            PublishOutcome::PublishFailed(source) => return Err(DeadLetterError::Publish(source)),
            PublishOutcome::AckFailed(source) => return Err(DeadLetterError::Store(source)),
            PublishOutcome::AckTimedOut(timeout) => return Err(DeadLetterError::StoreTimedOut(timeout)),
            PublishOutcome::StoreFailed(source) => return Err(DeadLetterError::Payload(source)),
        }
        msg.ack_with(AckKind::Term).await.map_err(DeadLetterError::Terminate)?;
        Ok(Settled::DeadLettered { delivered })
    }
}

/// An error and its causes as one header-safe line: a header value cannot
/// carry a line break, and the cause is usually the part worth reading.
fn one_line(error: &dyn std::error::Error) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let _ = write!(line, ": {cause}");
        source = cause.source();
    }
    line.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}
