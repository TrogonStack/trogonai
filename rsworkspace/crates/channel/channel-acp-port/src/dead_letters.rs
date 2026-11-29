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

/// How long a dead letter is kept. Long enough for someone to notice, look and
/// replay after a weekend or a holiday; it is not an archive.
pub const DEAD_LETTER_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The stream a dead letter came from.
pub const HEADER_SOURCE_STREAM: &str = "Trogon-Dead-Letter-Stream";
/// The subject it was published to there, which names its platform and kind.
pub const HEADER_SOURCE_SUBJECT: &str = "Trogon-Dead-Letter-Subject";
/// Its sequence in that stream, which is what a replay fetches it by while the
/// stream still retains it.
pub const HEADER_SOURCE_SEQUENCE: &str = "Trogon-Dead-Letter-Sequence";
/// How many deliveries it took before the bridge gave up.
pub const HEADER_DELIVERIES: &str = "Trogon-Dead-Letter-Deliveries";
/// The failure of the last delivery, with its causes, on one line.
pub const HEADER_ERROR: &str = "Trogon-Dead-Letter-Error";

/// Why a message could not be settled as a dead letter. The message is then
/// left unacked, so JetStream's own redelivery or exhaustion still applies.
#[derive(Debug, thiserror::Error)]
pub enum DeadLetterError {
    #[error("message carries no JetStream delivery info")]
    Info(#[source] async_nats::Error),
    #[error("failed to publish the dead letter")]
    Publish(#[source] jetstream::context::PublishError),
    #[error("dead letter stored, but the original could not be terminated")]
    Terminate(#[source] async_nats::Error),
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
    js: jetstream::Context,
    subject_prefix: String,
    max_deliver: i64,
}

impl DeadLetters {
    /// Open the environment's dead-letter stream, creating it if this is the
    /// first bridge to need it. `max_deliver` is the inbound consumer's: the
    /// delivery that reaches it is the last one, and a value below 1 (no limit)
    /// means nothing is ever given up on.
    pub async fn ensure(
        js: &jetstream::Context,
        prefix: &str,
        max_deliver: i64,
    ) -> Result<Self, jetstream::context::CreateStreamError> {
        let subject_prefix = format!("channel.dead_letters.{prefix}");
        js.get_or_create_stream(jetstream::stream::Config {
            name: format!("CHANNEL_DEAD_LETTERS_{prefix}"),
            subjects: vec![format!("{subject_prefix}.>")],
            max_age: DEAD_LETTER_RETENTION,
            storage: jetstream::stream::StorageType::File,
            ..Default::default()
        })
        .await?;
        Ok(Self {
            js: js.clone(),
            subject_prefix,
            max_deliver,
        })
    }

    /// Settle a delivery that failed. Only the last allowed delivery is
    /// dead-lettered; any earlier one is left for redelivery.
    ///
    /// The copy is published before the original is terminated, and under a
    /// message id derived from the original's place in its stream. A crash
    /// between the two redelivers the original, and its second copy is then
    /// dropped as a duplicate rather than stored twice.
    pub(crate) async fn settle(
        &self,
        msg: &jetstream::Message,
        error: &dyn std::error::Error,
    ) -> Result<Settled, DeadLetterError> {
        let info = msg.info().map_err(DeadLetterError::Info)?;
        let delivered = info.delivered;
        if self.max_deliver < 1 || delivered < self.max_deliver {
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

        self.js
            .publish_with_headers(subject, headers, msg.payload.clone())
            .await
            .map_err(DeadLetterError::Publish)?
            .await
            .map_err(DeadLetterError::Publish)?;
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
