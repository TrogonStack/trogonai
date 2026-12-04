//! Delivers the stored client notifications (`session/update` and
//! `elicitation/complete`) from the `CLIENT_OPS` stream, so what the agent
//! sent while NATS restarted, or while this bridge was reconnecting, still
//! reaches the client: once each, in the order the stream stored it.

use std::convert::Infallible;
use std::sync::Arc;

use async_nats::header::HeaderMap;

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, ReplayPolicy, pull};
use futures::StreamExt;
use futures::future::BoxFuture;
use tokio::sync::watch;
use tracing::{debug, info, warn};
use trogon_nats::jetstream::{
    JetStreamConsumer, JetStreamCreateConsumer, JetStreamGetStream, JetStreamGetStreamInfo,
    JetStreamLastRawMessageBySubject, JsMessageOf, JsMessageRef, consumer_sequence, stream_sequence,
};

use crate::acp_prefix::AcpPrefix;
use crate::client_handler::ClientHandler;
use crate::constants::{RESUME_BACKOFF_MAX, RESUME_BACKOFF_MIN, UPDATE_CATCH_UP_TIMEOUT};
use crate::nats::AcpStream;
use crate::nats::{ClientMethod, parse_client_subject};
use crate::session_id::AcpSessionId;
use crate::telemetry::metrics::Metrics;

type LastStored = Arc<dyn Fn(AcpSessionId) -> BoxFuture<'static, Option<u64>> + Send + Sync>;

/// What a running feed lets the bridge ask: how far it has delivered, and
/// where the stream's last update for a session is.
#[derive(Clone)]
pub(crate) struct UpdateFeedHandle {
    delivered: watch::Receiver<u64>,
    last_stored: LastStored,
}

impl UpdateFeedHandle {
    /// Waits until the feed has delivered every notification the stream held
    /// for `session_id` when this was called, or [`UPDATE_CATCH_UP_TIMEOUT`].
    ///
    /// The agent stores a turn's updates before it answers the turn, and the
    /// answer reaches the bridge on another stream, so without this a client
    /// could see the turn end before its last chunks and put them in the next.
    pub(crate) async fn caught_up(&self, session_id: &AcpSessionId) {
        let Some(target) = (self.last_stored)(session_id.clone()).await else {
            return;
        };
        let mut delivered = self.delivered.clone();
        let wait = delivered.wait_for(|seen| *seen >= target);
        if tokio::time::timeout(UPDATE_CATCH_UP_TIMEOUT, wait).await.is_err() {
            warn!(
                session_id = %session_id,
                target,
                delivered = *self.delivered.borrow(),
                "Answering before every update of the session reached the client"
            );
        }
    }
}

/// Why the feed stopped reading, before it starts again.
#[derive(Debug, thiserror::Error)]
enum FeedStop {
    #[error("open the stream: {0}")]
    Stream(String),
    #[error("read the stream's state: {0}")]
    Info(String),
    #[error("create the consumer: {0}")]
    Consumer(String),
    #[error("read the consumer: {0}")]
    Messages(String),
    #[error("a delivery had no stream position")]
    Unpositioned,
    #[error("delivery {got} arrived where {expected} was due")]
    Gap { expected: u64, got: u64 },
    #[error("the consumer ended")]
    Ended,
}

/// Where the feed is in the stream: the last sequence it delivered, or
/// passed over because the stream held it before the feed started.
struct Position {
    last: Option<u64>,
    delivered: watch::Sender<u64>,
}

impl Position {
    fn advance(&mut self, sequence: u64) {
        self.last = Some(sequence);
        self.delivered.send_replace(sequence);
    }
}

/// Starts the feed of `CLIENT_OPS` and returns the handle the
/// bridge waits on, with the future that runs it. The feed reads only what
/// is stored after it starts, as a core subscription would have, and never
/// ends on its own.
pub(crate) fn start<J, Cl>(
    js: J,
    prefix: AcpPrefix,
    client: Arc<Cl>,
    metrics: Metrics,
) -> (UpdateFeedHandle, impl Future<Output = ()> + Send)
where
    J: JetStreamGetStream,
    J::Stream: JetStreamGetStreamInfo + JetStreamLastRawMessageBySubject,
    JsMessageOf<J>: JsMessageRef,
    Cl: ClientHandler + Send + Sync + 'static,
{
    let (delivered, watching) = watch::channel(0);
    let stream_name = AcpStream::ClientOps.stream_name(&prefix);
    let handle = UpdateFeedHandle {
        delivered: watching,
        last_stored: last_stored(js.clone(), prefix.clone(), stream_name.clone()),
    };
    let run = async move {
        let mut position = Position { last: None, delivered };
        let mut backoff = RESUME_BACKOFF_MIN;
        info!(stream = %stream_name, "Reading session updates");
        loop {
            let before = position.last;
            let Err(stop) = read(&js, &prefix, &stream_name, &mut position, client.as_ref(), &metrics).await;
            if position.last != before {
                backoff = RESUME_BACKOFF_MIN;
            }
            warn!(stream = %stream_name, error = %stop, "Session update feed stopped; resuming after the last update it delivered");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(RESUME_BACKOFF_MAX);
        }
    };
    (handle, run)
}

fn last_stored<J>(js: J, prefix: AcpPrefix, stream_name: String) -> LastStored
where
    J: JetStreamGetStream,
    J::Stream: JetStreamLastRawMessageBySubject,
{
    let patterns = AcpStream::ClientOps.subject_patterns(&prefix);
    Arc::new(move |session_id: AcpSessionId| {
        let js = js.clone();
        let stream_name = stream_name.clone();
        // Each stored subject of this session; the stream is filtered by the
        // same patterns, with the session token as a wildcard.
        let session_token = format!(".session.{}.", session_id.as_str());
        let subjects: Vec<String> = patterns
            .iter()
            .map(|pattern| pattern.replacen(".session.*.", &session_token, 1))
            .collect();
        Box::pin(async move {
            let stream = match js.get_stream(&stream_name).await {
                Ok(stream) => stream,
                Err(e) => {
                    warn!(stream = %stream_name, error = %e, "Could not look up the session's last stored notification");
                    return None;
                }
            };
            let mut last = None;
            for subject in &subjects {
                match stream.get_last_raw_message_by_subject(subject).await {
                    Ok(message) => last = last.max(Some(message.sequence)),
                    // Most often the session has sent nothing the stream still holds here.
                    Err(e) => debug!(subject = %subject, error = %e, "No stored notification to wait for"),
                }
            }
            last
        })
    })
}

/// Reads from where `position` is until something stops the consumer.
async fn read<J, Cl>(
    js: &J,
    prefix: &AcpPrefix,
    stream_name: &str,
    position: &mut Position,
    client: &Cl,
    metrics: &Metrics,
) -> Result<Infallible, FeedStop>
where
    J: JetStreamGetStream,
    J::Stream: JetStreamGetStreamInfo,
    JsMessageOf<J>: JsMessageRef,
    Cl: ClientHandler + Sync,
{
    let stream = js
        .get_stream(stream_name)
        .await
        .map_err(|e| FeedStop::Stream(e.to_string()))?;
    let state = stream
        .get_info()
        .await
        .map_err(|e| FeedStop::Info(e.to_string()))?
        .state;
    match position.last {
        None => position.advance(state.last_sequence),
        // Its sequences restarted: it was deleted and made again, or the
        // server lost its storage. Everything it holds came after.
        Some(last) if state.last_sequence < last => {
            warn!(stream = %stream_name, last, "The update stream was replaced; reading it from its start");
            position.advance(state.first_sequence.saturating_sub(1));
        }
        Some(_) => {}
    }
    let from = position.last.unwrap_or_default() + 1;
    let consumer = stream
        .create_consumer(consumer_config(prefix, from))
        .await
        .map_err(|e| FeedStop::Consumer(e.to_string()))?;
    let mut messages = consumer
        .messages()
        .await
        .map_err(|e| FeedStop::Messages(e.to_string()))?;
    let no_headers = HeaderMap::new();
    let mut expected = 1;
    while let Some(delivery) = messages.next().await {
        let delivery = delivery.map_err(|e| FeedStop::Messages(e.to_string()))?;
        let message = delivery.message();
        let (Some(sequence), Some(delivered)) = (stream_sequence(message), consumer_sequence(message)) else {
            return Err(FeedStop::Unpositioned);
        };
        if delivered != expected {
            return Err(FeedStop::Gap {
                expected,
                got: delivered,
            });
        }
        expected += 1;
        let headers = message.headers.as_ref().unwrap_or(&no_headers);
        match parse_client_subject(&message.subject).map(|parsed| parsed.method) {
            Some(ClientMethod::SessionUpdate) => {
                super::session_update::handle(headers, &message.payload, client, false, metrics).await;
            }
            Some(ClientMethod::ElicitationComplete) => {
                super::elicitation_complete::handle(headers, &message.payload, client, false, metrics).await;
            }
            _ => warn!(subject = %message.subject, "Skipping a stored message that is not a client notification"),
        }
        position.advance(sequence);
    }
    Err(FeedStop::Ended)
}

/// Every session's updates from `from` on, unacked and held in memory on one
/// replica, as an ordered consumer is.
fn consumer_config(prefix: &AcpPrefix, from: u64) -> pull::Config {
    pull::Config {
        filter_subjects: AcpStream::ClientOps.subject_patterns(prefix),
        deliver_policy: DeliverPolicy::ByStartSequence { start_sequence: from },
        ack_policy: AckPolicy::None,
        replay_policy: ReplayPolicy::Instant,
        memory_storage: true,
        num_replicas: 1,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
