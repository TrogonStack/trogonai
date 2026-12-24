//! Gateway-owned JetStream pull pipe for streaming ingress
//! (`SendStreamingMessage`, `SubscribeToTask`).
//!
//! Operator guide:
//! [`../../../../../docs/a2a/how-to/operators/streaming-backpressure.md`](../../../../../docs/a2a/how-to/operators/streaming-backpressure.md).

use std::collections::HashMap;
use std::sync::Mutex;

use a2a_nats::{A2aPrefix, A2aTaskId, ReqId};
use tokio_util::sync::CancellationToken;
use trogon_std::env::ReadEnv;

use a2a_nats::jetstream::consumers::{gateway_stream_events_consumer, resubscribe_consumer_with_flow};
use a2a_nats::jetstream::streams::events_stream_name;
use async_nats::jetstream::{self, AckKind};
use futures::{Stream, StreamExt};
use tracing::{debug, warn};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::jetstream::message::{JsAck, JsAckWith, JsDoubleAck, JsMessageRef};
use trogon_nats::jetstream::traits::{
    JetStreamConsumer, JetStreamCreateConsumer, JetStreamDeleteConsumer, JetStreamGetStream,
};

use crate::constants::STREAMING_INGRESS_MAX_FORWARD_ATTEMPTS;
pub use crate::constants::{
    DEFAULT_STREAMING_MAX_ACK_PENDING, DEFAULT_STREAMING_MAX_INFLIGHT, ENV_GATEWAY_STREAMING_INGRESS,
    ENV_GATEWAY_STREAMING_MAX_ACK_PENDING, ENV_GATEWAY_STREAMING_MAX_INFLIGHT,
};

/// JetStream max-ack-pending for a streaming pump. Floored at 1 so a config
/// can't construct a value that stalls the consumer with zero unacked slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamingMaxAckPending(i64);

impl StreamingMaxAckPending {
    #[must_use]
    pub fn new(value: i64) -> Self {
        Self(value.max(1))
    }

    pub fn as_i64(self) -> i64 {
        self.0
    }
}

/// Per-caller concurrent stream cap. Floored at 1 so the inflight gate
/// always lets at least one request through per caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamingMaxInflightPerCaller(usize);

impl StreamingMaxInflightPerCaller {
    #[must_use]
    pub fn new(value: usize) -> Self {
        Self(value.max(1))
    }

    pub fn as_usize(self) -> usize {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatewayStreamingIngressConfig {
    max_ack_pending: StreamingMaxAckPending,
    max_inflight_per_caller: StreamingMaxInflightPerCaller,
}

impl GatewayStreamingIngressConfig {
    /// Construct from validated value objects. Used by tests and callers
    /// that already hold typed configs.
    #[must_use]
    pub fn new(
        max_ack_pending: StreamingMaxAckPending,
        max_inflight_per_caller: StreamingMaxInflightPerCaller,
    ) -> Self {
        Self {
            max_ack_pending,
            max_inflight_per_caller,
        }
    }

    pub fn from_env<E: ReadEnv>(env: &E) -> Self {
        let max_ack_pending = env
            .var(ENV_GATEWAY_STREAMING_MAX_ACK_PENDING)
            .ok()
            .and_then(|raw| raw.trim().parse::<i64>().ok())
            .unwrap_or(DEFAULT_STREAMING_MAX_ACK_PENDING);
        let max_inflight_per_caller = env
            .var(ENV_GATEWAY_STREAMING_MAX_INFLIGHT)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_STREAMING_MAX_INFLIGHT);
        Self {
            max_ack_pending: StreamingMaxAckPending::new(max_ack_pending),
            max_inflight_per_caller: StreamingMaxInflightPerCaller::new(max_inflight_per_caller),
        }
    }

    pub fn max_ack_pending(&self) -> StreamingMaxAckPending {
        self.max_ack_pending
    }

    pub fn max_inflight_per_caller(&self) -> StreamingMaxInflightPerCaller {
        self.max_inflight_per_caller
    }
}

pub fn gateway_streaming_ingress_enabled<E: ReadEnv>(env: &E) -> bool {
    let Ok(flag) = env.var(ENV_GATEWAY_STREAMING_INGRESS) else {
        return false;
    };
    matches!(flag.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// What kind of stream this spawn is — encodes the required-field shape so
/// `TasksResubscribe` can't be represented without a `task_id` (the
/// previous flat struct allowed `task_id: None` which the pump silently
/// dropped at runtime).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamingIngressKind {
    MessageStream {
        req_id: ReqId,
        last_seq: u64,
    },
    TasksResubscribe {
        req_id: ReqId,
        task_id: A2aTaskId,
        last_seq: u64,
    },
}

pub struct StreamingIngressSpawn {
    pub kind: StreamingIngressKind,
    pub reply: async_nats::Subject,
    pub caller: SubjectPrincipal,
}

impl StreamingIngressSpawn {
    fn req_id(&self) -> &ReqId {
        match &self.kind {
            StreamingIngressKind::MessageStream { req_id, .. }
            | StreamingIngressKind::TasksResubscribe { req_id, .. } => req_id,
        }
    }

    fn method_label(&self) -> &'static str {
        match &self.kind {
            StreamingIngressKind::MessageStream { .. } => "message_stream",
            StreamingIngressKind::TasksResubscribe { .. } => "tasks_resubscribe",
        }
    }
}

/// Shared per-caller inflight cap for all streaming-ingress pumps spawned
/// against the same gateway. The runtime constructs one instance and hands
/// it to every `spawn_streaming_ingress_pump` call — otherwise each pump
/// would build a fresh gate and `max_inflight_per_caller` would never
/// constrain concurrent pumps for the same caller.
#[derive(Clone)]
pub struct StreamingIngressGate {
    inner: std::sync::Arc<CallerInflightGate>,
}

impl StreamingIngressGate {
    /// Build a gate with the configured per-caller limit. Pass the same
    /// instance (clone the cheap `Arc`) to every spawned pump.
    #[must_use]
    pub fn new(config: GatewayStreamingIngressConfig) -> Self {
        Self {
            inner: std::sync::Arc::new(CallerInflightGate::new(config.max_inflight_per_caller.as_usize())),
        }
    }

    pub(crate) fn try_acquire(&self, caller: &SubjectPrincipal) -> Option<CallerInflightPermit> {
        self.inner.clone().try_acquire(caller)
    }
}

#[derive(Debug)]
pub(crate) struct CallerInflightGate {
    limit: usize,
    inflight: Mutex<HashMap<SubjectPrincipal, usize>>,
}

impl CallerInflightGate {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            inflight: Mutex::new(HashMap::new()),
        }
    }

    /// Take a permit. Returns `None` once the per-caller bucket has reached
    /// the configured limit. The returned permit holds an `Arc` back to the
    /// gate so it can be moved into a spawned task and released on drop.
    pub(crate) fn try_acquire(self: std::sync::Arc<Self>, caller: &SubjectPrincipal) -> Option<CallerInflightPermit> {
        // Recover from a poisoned lock — the inflight map is plain counters;
        // a partial inc/dec can't leave it logically corrupt, and panicking
        // every caller after an unrelated panic would turn the gate into a
        // service-wide DoS.
        let mut guard = match self.inflight.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let count = guard.entry(caller.clone()).or_insert(0);
        if *count >= self.limit {
            return None;
        }
        *count += 1;
        drop(guard);
        Some(CallerInflightPermit {
            gate: self,
            caller: caller.clone(),
        })
    }
}

#[derive(Debug)]
pub struct CallerInflightPermit {
    gate: std::sync::Arc<CallerInflightGate>,
    caller: SubjectPrincipal,
}

impl Drop for CallerInflightPermit {
    fn drop(&mut self) {
        let mut guard = match self.gate.inflight.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        // `try_acquire` inserted + incremented this bucket and each permit
        // decrements only its own key, so the entry is always present here.
        // Use `entry().or_insert(0)` instead of `if let Some` to avoid a
        // defensive branch that the type system already rules out.
        let count = guard.entry(self.caller.clone()).or_insert(0);
        *count = count.saturating_sub(1);
        if *count == 0 {
            guard.remove(&self.caller);
        }
    }
}

/// Spawn-time failure surfaced to the request path so backpressure is
/// observable instead of swallowed inside a detached task.
#[derive(Debug, thiserror::Error)]
pub enum StreamingIngressSpawnError {
    /// The shared gate refused this spawn because the caller is already at
    /// `max_inflight_per_caller`. The request path should map this to a
    /// 429-style response to the caller.
    #[error("caller {caller} is at the per-caller inflight limit")]
    PerCallerLimit { caller: SubjectPrincipal },
}

/// Spawn the streaming-ingress pump on a background task.
///
/// Acquires the per-caller permit BEFORE the detached task so the request
/// path can observe backpressure synchronously — otherwise the caller
/// couldn't tell a successful spawn from one that the gate refused inside
/// the spawned task. The permit moves into the task and releases on drop.
/// Cancellation may already be set when this is called. A cancelled pump returns
/// its permit without starting consumption. Once created, its ephemeral consumer
/// is explicitly deleted on exit, with a bounded best-effort cleanup request.
pub fn spawn_streaming_ingress_pump<J>(
    client: async_nats::Client,
    jetstream: J,
    prefix: A2aPrefix,
    config: GatewayStreamingIngressConfig,
    gate: StreamingIngressGate,
    spawn: StreamingIngressSpawn,
    shutdown: CancellationToken,
) -> Result<(), StreamingIngressSpawnError>
where
    J: JetStreamGetStream,
    J::Stream:
        JetStreamCreateConsumer<Consumer: JetStreamConsumer<Message = jetstream::Message>> + JetStreamDeleteConsumer,
{
    let permit = try_acquire_streaming_permit(&gate, &spawn)?;
    tokio::spawn(async move {
        run_streaming_ingress_pump(client, jetstream, prefix, config, permit, spawn, shutdown).await;
    });
    Ok(())
}

/// Permit-acquire that surfaces a typed error so the request path can map
/// gate-full to a 429-style response synchronously. Split out from
/// `spawn_streaming_ingress_pump` so the permit gate's behavior is unit
/// testable without needing a real `async_nats::Client`.
fn try_acquire_streaming_permit(
    gate: &StreamingIngressGate,
    spawn: &StreamingIngressSpawn,
) -> Result<CallerInflightPermit, StreamingIngressSpawnError> {
    gate.try_acquire(&spawn.caller)
        .ok_or_else(|| StreamingIngressSpawnError::PerCallerLimit {
            caller: spawn.caller.clone(),
        })
}

/// Publish a JetStream-delivered payload to the caller's reply subject.
async fn publish_to_caller_reply<C: trogon_nats::PublishClient>(
    client: &C,
    reply: &async_nats::Subject,
    payload: bytes::Bytes,
) -> Result<(), C::PublishError> {
    client
        .publish_with_headers(reply.clone(), async_nats::HeaderMap::new(), payload)
        .await
}

/// Read the events stream head so a `SendStreamingMessage` pump can start just past it.
///
/// Must be called before the request is forwarded to the agent: the pump is
/// spawned after the forward and creates its consumer asynchronously, so an
/// anchor taken any later could sit behind events the agent has already
/// published. `None` means the stream could not be reached, in which case there
/// is no safe start position and the caller declines to spawn.
pub async fn events_stream_last_seq(client: &async_nats::Client, prefix: &A2aPrefix) -> Option<u64> {
    let stream_name = events_stream_name(prefix);
    match jetstream::new(client.clone()).get_stream(&stream_name).await {
        Ok(stream) => Some(stream.cached_info().state.last_sequence),
        Err(error) => {
            warn!(
                stream = %stream_name,
                error = %error,
                "gateway streaming ingress could not open events stream",
            );
            None
        }
    }
}

async fn run_streaming_ingress_pump<J>(
    client: async_nats::Client,
    jetstream: J,
    prefix: A2aPrefix,
    config: GatewayStreamingIngressConfig,
    _permit: CallerInflightPermit,
    spawn: StreamingIngressSpawn,
    shutdown: CancellationToken,
) where
    J: JetStreamGetStream,
    J::Stream:
        JetStreamCreateConsumer<Consumer: JetStreamConsumer<Message = jetstream::Message>> + JetStreamDeleteConsumer,
{
    if shutdown.is_cancelled() {
        return;
    }
    let stream_name = events_stream_name(&prefix);
    let opened = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return,
        result = jetstream.get_stream(&stream_name) => result,
    };
    let stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            warn!(
                stream = %stream_name,
                error = %error,
                "gateway streaming ingress failed to open events stream",
            );
            return;
        }
    };

    let mut consumer_config = match &spawn.kind {
        StreamingIngressKind::MessageStream { last_seq, .. } => {
            gateway_stream_events_consumer(&prefix, &spawn.caller, *last_seq, config.max_ack_pending.as_i64())
        }
        StreamingIngressKind::TasksResubscribe { task_id, last_seq, .. } => resubscribe_consumer_with_flow(
            &prefix,
            task_id,
            &spawn.caller,
            *last_seq,
            config.max_ack_pending.as_i64(),
        ),
    };

    // A host-owned name lets cancellation clean up an in-flight creation even
    // when its acknowledgement has not arrived. The consumer remains ephemeral.
    let consumer_name = format!("gateway_{}", uuid::Uuid::new_v4().simple());
    consumer_config.name = Some(consumer_name.clone());
    let consume = async {
        let consumer = match stream.create_consumer(consumer_config).await {
            Ok(consumer) => consumer,
            Err(error) => {
                warn!(error = %error, "gateway streaming ingress failed to create ephemeral consumer");
                return;
            }
        };
        let messages = match consumer.messages().await {
            Ok(messages) => messages,
            Err(error) => {
                warn!(error = %error, "gateway streaming ingress messages stream unavailable");
                return;
            }
        };

        let deliveries = messages.map(|item| {
            item.map(|message| StreamingDelivery {
                attempt: message.info().map(|info| info.delivered).unwrap_or(1),
                message,
            })
        });
        forward_stream_deliveries(&client, &spawn, shutdown.clone(), deliveries).await;
    };
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => {}
        () = consume => {}
    }
    delete_streaming_consumer(&stream, &consumer_name).await;
}

/// The SDK's response timeout starts after enqueueing. Bound the whole deletion
/// so a saturated command queue cannot retain the caller permit after cancellation.
async fn delete_streaming_consumer<S: JetStreamDeleteConsumer>(stream: &S, name: &str) {
    match tokio::time::timeout(std::time::Duration::from_secs(5), stream.delete_consumer(name)).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => warn!(%error, "gateway streaming consumer cleanup failed"),
        Err(error) => warn!(%error, "gateway streaming consumer cleanup timed out"),
    }
}

struct StreamingDelivery<M> {
    message: M,
    attempt: i64,
}

async fn forward_stream_deliveries<C, M, E>(
    client: &C,
    spawn: &StreamingIngressSpawn,
    shutdown: CancellationToken,
    mut messages: impl Stream<Item = Result<StreamingDelivery<M>, E>> + Unpin,
) where
    C: trogon_nats::PublishClient,
    M: JsMessageRef + JsAck + JsAckWith + JsDoubleAck,
    E: std::fmt::Display,
{
    let demux_req_id = match &spawn.kind {
        StreamingIngressKind::MessageStream { req_id, .. } => Some(req_id),
        StreamingIngressKind::TasksResubscribe { .. } => None,
    };
    debug!(
        reply = %spawn.reply,
        req_id = %spawn.req_id(),
        method = spawn.method_label(),
        "gateway streaming ingress pump started",
    );

    while !shutdown.is_cancelled() {
        let item = tokio::select! {
            _ = shutdown.cancelled() => break,
            item = messages.next() => item,
        };

        let Some(item) = item else {
            break;
        };

        let StreamingDelivery { message, attempt } = match item {
            Ok(delivery) => delivery,
            Err(error) => {
                warn!(error = %error, "gateway streaming ingress fetch item error");
                break;
            }
        };

        // A `SendStreamingMessage` consumer cannot filter by task, because the agent
        // answers the caller's inbox directly and the gateway never sees the
        // bootstrap reply that names it. So it sees every task's events and
        // drops what `Trogon-Req-Id` says belongs to another request.
        // `SubscribeToTask` is exempt: its consumer is already task-filtered, and
        // the events carry the `req_id` of the original subscription, not of the
        // resubscribe request.
        if let Some(req_id) = demux_req_id
            && !req_id.matches_event_headers(message.message().headers.as_ref())
        {
            let _ = message.ack().await;
            continue;
        }

        // JetStream tracks per-message delivery attempts; carry that count
        // so a permanently failing publish (bad reply subject, ACL, etc.)
        // doesn't NAK-loop forever — match the egress path's 3-attempt
        // budget before Term'ing.
        if let Err(error) = publish_to_caller_reply(client, &spawn.reply, message.message().payload.clone()).await {
            let disposition = if attempt >= STREAMING_INGRESS_MAX_FORWARD_ATTEMPTS {
                AckKind::Term
            } else {
                AckKind::Nak(None)
            };
            warn!(
                reply = %spawn.reply,
                error = %error,
                attempt,
                ?disposition,
                "gateway streaming ingress forward to caller reply failed",
            );
            let _ = message.ack_with(disposition).await;
            continue;
        }

        // `double_ack` waits for the JetStream server to confirm the ack so
        // a dropped ack doesn't trigger redelivery + duplicate publish to
        // the caller. On persistent ack failure we Term the message: the
        // payload already shipped to the caller, and another redelivery
        // would publish a duplicate.
        if let Err(error) = message.double_ack().await {
            warn!(
                error = %error,
                "gateway streaming ingress double-ack failed; terminating to avoid duplicate publish",
            );
            let _ = message.ack_with(AckKind::Term).await;
        }
    }

    debug!(reply = %spawn.reply, "gateway streaming ingress pump stopped");
}

/// Wire shape of the `SubscribeToTask` request params. Parsing through a
/// dedicated struct surfaces "missing" vs. "malformed" vs. "invalid value"
/// as distinct typed errors instead of collapsing every failure into
/// `Option::None`.
#[derive(Debug, serde::Deserialize)]
pub struct ResubscribeParamsWire {
    #[serde(alias = "task_id", alias = "taskId")]
    pub id: Option<String>,
    #[serde(default, alias = "lastSeq", alias = "lastSequence", alias = "last_sequence")]
    pub last_seq: Option<u64>,
    /// SSE-style `metadata.lastEventId` envelope used by bridge/SDK clients
    /// that resume from a stored event-id cursor. Treated as a fallback —
    /// the explicit `last_seq` aliases win when both are present.
    #[serde(default)]
    pub metadata: Option<ResubscribeMetadata>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ResubscribeMetadata {
    #[serde(default, alias = "lastEventId", alias = "last_event_id")]
    pub last_event_id: Option<serde_json::Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResubscribeParamsError {
    #[error("SubscribeToTask params: failed to deserialize")]
    Deserialize(#[source] serde_json::Error),
    #[error("SubscribeToTask params: missing task id (expected `id`, `task_id`, or `taskId`)")]
    MissingTaskId,
    #[error("SubscribeToTask params: task id failed validation")]
    InvalidTaskId(#[source] a2a_nats::TaskIdError),
}

/// Parse `SubscribeToTask` params into a typed shape. Returns the
/// resolved task id plus the optional `last_seq` resume cursor (`0` when
/// absent — the consumer starts from the beginning).
///
/// Accepted cursor aliases (in priority order):
/// - `last_seq` / `lastSeq` / `lastSequence` / `last_sequence` — explicit u64
/// - `metadata.lastEventId` / `metadata.last_event_id` — SSE-style envelope,
///   parsed as u64 when the value is a number or a digit string
///
/// Without these aliases a resume-from-disconnect request would silently
/// replay the whole stream from sequence 0 because bridge/SDK clients use
/// non-snake_case cursor keys.
pub fn parse_resubscribe_params(params: &serde_json::Value) -> Result<(A2aTaskId, u64), ResubscribeParamsError> {
    let wire: ResubscribeParamsWire =
        serde_json::from_value(params.clone()).map_err(ResubscribeParamsError::Deserialize)?;
    let raw = wire.id.ok_or(ResubscribeParamsError::MissingTaskId)?;
    let task_id = A2aTaskId::new(raw).map_err(ResubscribeParamsError::InvalidTaskId)?;
    let last_seq = wire.last_seq.or_else(|| {
        wire.metadata
            .and_then(|m| m.last_event_id)
            .and_then(parse_last_event_id_as_u64)
    });
    Ok((task_id, last_seq.unwrap_or(0)))
}

/// Coerce an `SSE-style lastEventId` value into the JetStream sequence cursor.
/// Accepts both numeric JSON values and digit strings so clients that store
/// the cursor as a string round-trip without forcing the gateway to surface a
/// parse error to a reconnect path.
fn parse_last_event_id_as_u64(value: serde_json::Value) -> Option<u64> {
    match value {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Correlation id for a streaming ingress envelope. Falls back to
/// [`a2a_nats::jsonrpc::correlation_key_from_body`], which yields the same text
/// the agent stamps its task events with, so the pump's filter can match; a
/// `null` or absent id spawns no pump at all.
pub fn req_id_from_headers_or_payload(headers: &async_nats::HeaderMap, payload: &[u8]) -> Option<ReqId> {
    if let Some(value) = headers.get(a2a_nats::constants::REQ_ID_HEADER) {
        return Some(ReqId::from_header(value.as_str()));
    }
    Some(ReqId::from_header(a2a_nats::jsonrpc::correlation_key_from_body(
        payload,
    )?))
}

#[cfg(test)]
mod tests;
