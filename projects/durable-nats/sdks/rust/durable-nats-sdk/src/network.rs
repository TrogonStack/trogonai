//! Network trait and NATS implementation.
//!
//! The `Network` trait is the sole transport abstraction. `NatsNetwork` implements it
//! by publishing to [`publish_subject`] with a `Workflow-Reply-To` inbox
//! header, then awaiting the reply, mirroring `src/cmd/client.rs::send` in the
//! durable-nats server crate exactly.

use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(feature = "payload-protection")]
use std::sync::Mutex as StdMutex;
use std::time::Duration;

#[cfg(feature = "payload-protection")]
use std::collections::HashMap;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use durable_nats_tracing::{client, inject, operation};
use futures::{Stream, StreamExt};
use sha2::{Digest, Sha256};

use crate::error::{
    malformed_reply, payload_too_large_from_state_message, ClientError, PayloadLimitKind, Result,
};
#[cfg(feature = "payload-protection")]
use crate::protection::PayloadCodec;
use crate::wire::{
    RequestEnvelope, RequestHead, ResponseEnvelope, TaskAcquireData, WorkerAnnounceData,
    RETRY_POLICY_MISMATCH_CODE, VERSION,
};

const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const SUBJECT_PREFIX: &str = "workflow.requests";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RequestOperation {
    PromiseCreate,
    PromiseGet,
    PromiseRegisterListener,
    PromiseSearch,
    PromiseSettle,
    TaskAcquire,
    TaskFulfill,
    TaskHeartbeat,
    TaskRelease,
    TaskSuspend,
    ScheduleCreate,
    ScheduleGet,
    ScheduleDelete,
    EngineInfo,
    Subscribe,
    Other,
}

impl RequestOperation {
    pub(crate) fn from_kind(kind: &str) -> Self {
        match kind {
            "promise.create" => Self::PromiseCreate,
            "promise.get" => Self::PromiseGet,
            "promise.register_listener" => Self::PromiseRegisterListener,
            "promise.search" => Self::PromiseSearch,
            "promise.settle" => Self::PromiseSettle,
            "task.acquire" => Self::TaskAcquire,
            "task.fulfill" => Self::TaskFulfill,
            "task.heartbeat" => Self::TaskHeartbeat,
            "task.release" => Self::TaskRelease,
            "task.suspend" => Self::TaskSuspend,
            "schedule.create" => Self::ScheduleCreate,
            "schedule.get" => Self::ScheduleGet,
            "schedule.delete" => Self::ScheduleDelete,
            "engine.info" => Self::EngineInfo,
            _ => Self::Other,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::PromiseCreate => "promise.create",
            Self::PromiseGet => "promise.get",
            Self::PromiseRegisterListener => "promise.register_listener",
            Self::PromiseSearch => "promise.search",
            Self::PromiseSettle => "promise.settle",
            Self::TaskAcquire => "task.acquire",
            Self::TaskFulfill => "task.fulfill",
            Self::TaskHeartbeat => "task.heartbeat",
            Self::TaskRelease => "task.release",
            Self::TaskSuspend => "task.suspend",
            Self::ScheduleCreate => "schedule.create",
            Self::ScheduleGet => "schedule.get",
            Self::ScheduleDelete => "schedule.delete",
            Self::EngineInfo => "engine.info",
            Self::Subscribe => "subscribe",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestFailureReason {
    Timeout,
    ConnectionRefused,
    ConnectionError,
    Disconnected,
    SubscriptionEnded,
    Status503,
    Status5xx,
    Status4xx,
    MalformedReply,
    Other,
}

impl RequestFailureReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::ConnectionRefused => "connection_refused",
            Self::ConnectionError => "connection_error",
            Self::Disconnected => "disconnected",
            Self::SubscriptionEnded => "subscription_ended",
            Self::Status503 => "status_503",
            Self::Status5xx => "status_5xx",
            Self::Status4xx => "status_4xx",
            Self::MalformedReply => "malformed_reply",
            Self::Other => "other",
        }
    }
}

pub(crate) fn failure_reason<T>(result: &Result<T>) -> Option<RequestFailureReason> {
    result.as_ref().err().map(failure_reason_from_error)
}

pub(crate) fn failure_reason_from_error(error: &ClientError) -> RequestFailureReason {
    match error {
        ClientError::RequestTimeout { .. } | ClientError::AwaitTimeout => {
            RequestFailureReason::Timeout
        }
        ClientError::ServerError { code: 503, .. } | ClientError::ServerReply { code: 503, .. } => {
            RequestFailureReason::Status503
        }
        ClientError::ServerError { code, .. } | ClientError::ServerReply { code, .. }
            if *code >= 500 =>
        {
            RequestFailureReason::Status5xx
        }
        ClientError::ServerError {
            code: 401 | 403 | 408 | 429,
            ..
        }
        | ClientError::ServerReply {
            code: 401 | 403 | 408 | 429,
            ..
        } => RequestFailureReason::Status4xx,
        ClientError::ConnectionError(_) => RequestFailureReason::ConnectionError,
        ClientError::NetworkError(error) => {
            let message = error.to_string().to_ascii_lowercase();
            if message.contains("connection refused") || message.contains("econnrefused") {
                RequestFailureReason::ConnectionRefused
            } else if message.contains("disconnected") {
                RequestFailureReason::Disconnected
            } else if message.contains("timed out") || message.contains("timeout") {
                RequestFailureReason::Timeout
            } else {
                RequestFailureReason::ConnectionError
            }
        }
        ClientError::MalformedReply(_) => RequestFailureReason::MalformedReply,
        ClientError::EngineUnavailable { cause, .. } => cause
            .as_deref()
            .map(failure_reason_from_error)
            .unwrap_or(RequestFailureReason::ConnectionError),
        _ => RequestFailureReason::Other,
    }
}

pub fn publish_subject(origin: &str) -> String {
    let token = if origin.len() <= 1024 {
        URL_SAFE_NO_PAD.encode(origin.as_bytes())
    } else {
        format!(
            "h1={}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(origin.as_bytes()))
        )
    };
    format!("{SUBJECT_PREFIX}.{token}")
}

pub fn worker_subject(group: &str) -> String {
    let token = if group.len() <= 1024 && !group.starts_with("w1=") {
        group.to_owned()
    } else {
        format!(
            "w1={}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(group.as_bytes()))
        )
    };
    format!("workers.{}", worker_subject_token(&token))
}

/// Percent-encode one worker subject token.
///
/// Generated targets and subscriptions must use the same token. Only
/// characters that would break the subject or a `nats://` authority are
/// escaped, as uppercase UTF-8 octets. Every other character stays literal so
/// groups that already routed keep their subject.
fn worker_subject_token(token: &str) -> String {
    let mut encoded = String::with_capacity(token.len());
    for character in token.chars() {
        let code = character as u32;
        let escape = matches!(
            character,
            '%' | '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|' | '*'
        ) || character.is_whitespace()
            || code < 0x20
            || code == 0x7f;
        if escape {
            for byte in character.to_string().as_bytes() {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        } else {
            encoded.push(character);
        }
    }
    encoded
}

/// Worker subject for one function deployment version.
///
/// The version is appended after the bounded group token, so long and
/// reserved groups keep the same digest form as the legacy subject.
pub fn versioned_worker_subject(group: &str, version: &str) -> String {
    format!("{}.{version}", worker_subject(group))
}

/// Queue group a worker joins for one function deployment version.
pub fn versioned_queue_group(function: &str, version: &str) -> String {
    format!("{function}.{version}")
}

/// Connection state reported by a [`Network`] implementation.
///
/// `Disconnected` is recoverable. `Closed` is terminal for an
/// application-owned network because the worker must not replace it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NetworkConnectionState {
    Connected,
    Disconnected,
    Closed,
}

// ─── Network trait ────────────────────────────────────────────────────────────

/// Transport abstraction. Implementations send a serialized request JSON and
/// return the serialized response JSON.
#[async_trait::async_trait]
pub trait Network: Send + Sync {
    /// Send a JSON-serialized request envelope and return the JSON-serialized
    /// response envelope.
    async fn send(&self, request_json: String) -> Result<String>;

    /// Subscribe to a subject and return a stream of raw message payloads.
    ///
    /// Used by `Handle::await_result` to receive push notifications when a
    /// promise settles as a best-effort fast path alongside the poll backstop.
    ///
    /// `LocalNetwork` forwards to in-process channels; `NatsNetwork` forwards to
    /// `async_nats::Client::subscribe`.
    async fn subscribe(&self, subject: &str)
        -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>>;

    /// Subscribe as one member of `queue_group`.
    ///
    /// Network implementations that support queue groups should override this
    /// method. The default preserves the historical fan-out behavior for
    /// application-owned and in-process networks.
    async fn queue_subscribe(
        &self,
        subject: &str,
        _queue_group: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.subscribe(subject).await
    }

    /// Wait until subscriptions issued by this network are registered.
    async fn flush(&self) -> Result<()> {
        Ok(())
    }

    /// Return a unique inbox subject that can be passed to `subscribe`.
    ///
    /// For NATS this is `_INBOX.<random>`. For the local backend it is a
    /// simple UUID-style string.
    fn new_inbox(&self) -> String;

    /// Current connection state for the delivery side of this network.
    ///
    /// In-process networks are always connected. Implementations must keep
    /// this synchronous and non-blocking because readiness reads it directly.
    fn connection_state(&self) -> NetworkConnectionState {
        NetworkConnectionState::Connected
    }

    /// Routing origin exposed by a transport, when it has one.
    ///
    /// A protected client uses the same origin for routing and protection.
    /// Transports that do not expose an origin leave the configured one in
    /// place.
    fn routing_origin(&self) -> Option<&str> {
        None
    }

    /// Whether this network can report run-wide retry accounting directly.
    ///
    /// In-process networks use this to avoid a discovery request. A `None`
    /// answer lets the worker resolve the capability through `engine.info`.
    fn retry_accounting_capability(&self) -> Option<bool> {
        None
    }
}

// ─── NatsNetwork ──────────────────────────────────────────────────────────────

/// NATS-based network implementation.
///
/// Publishes requests to the bounded subject returned by [`publish_subject`] with a
/// `Workflow-Reply-To` header pointing to a fresh inbox, then waits up to
/// 30 s for the server to reply.
#[derive(Clone)]
pub struct NatsNetwork {
    client: async_nats::Client,
    /// Origin string for this SDK instance (e.g. "default").
    origin: String,
}

impl NatsNetwork {
    /// Connect to NATS and construct a `NatsNetwork`.
    pub async fn connect(nats_url: &str, origin: impl Into<String>) -> Result<Self> {
        let client = async_nats::connect(nats_url)
            .await
            .map_err(|e| ClientError::ConnectionError(e.to_string()))?;
        Ok(Self {
            client,
            origin: origin.into(),
        })
    }

    /// Wrap an application-owned `async-nats` client.
    ///
    /// The SDK does not close this client. Dropping a worker that uses it
    /// leaves the application's client usable.
    pub fn from_client(client: async_nats::Client, origin: impl Into<String>) -> Self {
        Self {
            client,
            origin: origin.into(),
        }
    }

    /// The publish subject for this origin.
    pub fn subject(&self) -> String {
        publish_subject(&self.origin)
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    async fn request(&self, request_json: String) -> Result<String> {
        let inbox = self.client.new_inbox();
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Workflow-Reply-To", inbox.as_str());
        inject(|name, value| headers.insert(name, value));

        // `publish_with_headers` bypasses async-nats' payload-only guard.
        // Measure the full HPUB body (headers plus payload) against the
        // server's advertised limit before subscribing or publishing.
        let observed = request_json.len() + nats_headers_size(&headers);
        let limit = self.client.server_info().max_payload;
        if limit > 0 && observed > limit {
            return Err(ClientError::PayloadTooLarge {
                operation: request_kind(&request_json),
                observed: Some(observed),
                limit,
                kind: PayloadLimitKind::Transport,
                status: 400,
            });
        }

        let mut sub = operation("subscribe inbox", self.client.subscribe(inbox))
            .await
            .map_err(|e| anyhow::anyhow!("subscribe inbox: {e}"))?;

        operation(
            "publish request",
            self.client
                .publish_with_headers(self.subject(), headers, request_json.into()),
        )
        .await
        .map_err(|e| anyhow::anyhow!("publish: {e}"))?;

        operation("await reply", async {
            match tokio::time::timeout(REPLY_TIMEOUT, sub.next()).await {
                Ok(Some(msg)) => decode_nats_message(&msg),
                Ok(None) => Err(anyhow::anyhow!("subscription closed before reply").into()),
                Err(_) => Err(ClientError::AwaitTimeout),
            }
        })
        .await
    }
}

#[async_trait::async_trait]
impl Network for NatsNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        client("send request", "nats", self.request(request_json)).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        let sub = self
            .client
            .subscribe(subject.to_owned())
            .await
            .map_err(|e| anyhow::anyhow!("subscribe {subject}: {e}"))?;
        let stream = sub.map(|msg| msg.payload.to_vec());
        Ok(Box::pin(stream))
    }

    async fn queue_subscribe(
        &self,
        subject: &str,
        queue_group: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        let sub = self
            .client
            .queue_subscribe(subject.to_owned(), queue_group.to_owned())
            .await
            .map_err(|e| anyhow::anyhow!("queue subscribe {subject} in {queue_group}: {e}"))?;
        let stream = sub.map(|msg| msg.payload.to_vec());
        Ok(Box::pin(stream))
    }

    async fn flush(&self) -> Result<()> {
        self.client
            .flush()
            .await
            .map_err(|e| anyhow::anyhow!("flush subscriptions: {e}").into())
    }

    fn new_inbox(&self) -> String {
        self.client.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        nats_connection_state(self.client.connection_state())
    }

    fn routing_origin(&self) -> Option<&str> {
        Some(&self.origin)
    }
}

fn nats_connection_state(state: async_nats::connection::State) -> NetworkConnectionState {
    match state {
        async_nats::connection::State::Connected => NetworkConnectionState::Connected,
        async_nats::connection::State::Pending | async_nats::connection::State::Disconnected => {
            NetworkConnectionState::Disconnected
        }
    }
}

fn request_kind(request_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(request_json)
        .ok()
        .and_then(|request| {
            request
                .get("kind")
                .and_then(|kind| kind.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// Broker-visible HPUB body size: the serialized header block plus payload.
fn nats_headers_size(headers: &async_nats::HeaderMap) -> usize {
    let mut size = "NATS/1.0\r\n".len();
    for (name, values) in headers.iter() {
        for value in values {
            let name: &str = name.as_ref();
            size += name.len() + ": ".len() + value.as_str().len() + "\r\n".len();
        }
    }
    size + "\r\n".len()
}

/// Interpret one NATS reply message.
///
/// A status-only 503 is the broker reporting that no engine received the
/// request. It is a recognized infrastructure failure, not an unparseable
/// engine reply.
pub fn decode_nats_message(message: &async_nats::Message) -> Result<String> {
    if message.status == Some(async_nats::StatusCode::NO_RESPONDERS) {
        let description = message
            .description
            .clone()
            .unwrap_or_else(|| "no responders".to_owned());
        return Err(ClientError::ServerError {
            code: 503,
            message: description,
        });
    }
    Ok(String::from_utf8_lossy(&message.payload).into_owned())
}

// ─── Transport ────────────────────────────────────────────────────────────────

/// One observed request outcome.
pub(crate) struct RequestObservation {
    pub(crate) reached: bool,
    pub(crate) generation: u64,
    pub(crate) operation: RequestOperation,
    pub(crate) reason: Option<RequestFailureReason>,
}

pub(crate) type RequestObserver = Arc<dyn Fn(RequestObservation) + Send + Sync>;

fn validate_request_data(kind: &str, data: &serde_json::Value) -> Result<()> {
    let validated = match kind {
        "task.acquire" => serde_json::from_value::<TaskAcquireData>(data.clone()).map(|_| ()),
        "worker.announce" => serde_json::from_value::<WorkerAnnounceData>(data.clone()).map(|_| ()),
        _ => return Ok(()),
    };
    validated.map_err(|error| ClientError::InvalidRequest {
        operation: kind.to_owned(),
        message: error.to_string(),
    })
}

/// Typed layer over a `Network`. Serialises `RequestEnvelope<D>` to JSON,
/// calls `Network::send`, deserialises the `ResponseEnvelope`, and checks
/// the status code and correlation ID.
pub struct Transport {
    network: Arc<dyn Network>,
    origin: String,
    listener_nonce: String,
    observer: Option<(Arc<AtomicU64>, RequestObserver)>,
    #[cfg(feature = "payload-protection")]
    codec: Arc<PayloadCodec>,
    #[cfg(feature = "payload-protection")]
    parked_tasks: Arc<StdMutex<HashMap<String, String>>>,
}

impl Transport {
    pub fn new(network: Arc<dyn Network>, origin: impl Into<String>) -> Self {
        Self {
            network,
            origin: origin.into(),
            listener_nonce: new_listener_nonce(),
            observer: None,
            #[cfg(feature = "payload-protection")]
            codec: Arc::new(PayloadCodec::Clear),
            #[cfg(feature = "payload-protection")]
            parked_tasks: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Return a transport that uses the configured payload codec.
    #[cfg(feature = "payload-protection")]
    pub fn with_codec(
        network: Arc<dyn Network>,
        origin: impl Into<String>,
        codec: PayloadCodec,
    ) -> Self {
        Self {
            network,
            origin: origin.into(),
            listener_nonce: new_listener_nonce(),
            observer: None,
            codec: Arc::new(codec),
            parked_tasks: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// The payload codec used by this transport.
    #[cfg(feature = "payload-protection")]
    pub fn codec(&self) -> &Arc<PayloadCodec> {
        &self.codec
    }

    /// Task IDs parked by a protection failure in this process.
    #[cfg(feature = "payload-protection")]
    pub fn parked_tasks(&self) -> Arc<StdMutex<HashMap<String, String>>> {
        self.parked_tasks.clone()
    }

    /// Return a transport that reports each request result to `observer`.
    ///
    /// The generation is read when a request starts. A result that completes
    /// after a worker restart carries the old generation and can be ignored.
    pub(crate) fn with_result_observer(
        &self,
        generation: Arc<AtomicU64>,
        observer: RequestObserver,
    ) -> Self {
        Self {
            network: self.network.clone(),
            origin: self.origin.clone(),
            listener_nonce: self.listener_nonce.clone(),
            observer: Some((generation, observer)),
            #[cfg(feature = "payload-protection")]
            codec: self.codec.clone(),
            #[cfg(feature = "payload-protection")]
            parked_tasks: self.parked_tasks.clone(),
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn network(&self) -> Arc<dyn Network> {
        self.network.clone()
    }

    /// Subscribe to a NATS subject and return a raw-bytes stream.
    pub async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.network.subscribe(subject).await
    }

    /// Return a unique inbox subject.
    pub fn new_inbox(&self) -> String {
        self.network.new_inbox()
    }

    pub(crate) fn listener_inbox(&self, promise_id: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(self.listener_nonce.as_bytes());
        digest.update([0]);
        digest.update(promise_id.as_bytes());
        format!("_INBOX.{}", URL_SAFE_NO_PAD.encode(digest.finalize()))
    }

    /// Build a request head for this transport.
    pub fn make_head(&self) -> RequestHead {
        RequestHead {
            corr_id: crate::wire::new_corr_id(),
            version: VERSION.to_owned(),
            origin: self.origin.clone(),
        }
    }

    /// Send a request without reporting it to the readiness observer.
    pub(crate) async fn send_unobserved<D: serde::Serialize>(
        &self,
        kind: &str,
        data: D,
    ) -> Result<ResponseEnvelope> {
        self.send_inner(kind, data).await
    }

    /// Send a typed envelope and return the parsed response envelope.
    pub async fn send<D: serde::Serialize>(&self, kind: &str, data: D) -> Result<ResponseEnvelope> {
        let Some((generation, observer)) = &self.observer else {
            return self.send_inner(kind, data).await;
        };
        let generation = generation.load(Ordering::SeqCst);
        let operation = RequestOperation::from_kind(kind);
        let result = self.send_inner(kind, data).await;
        let reached = reply_reached_engine(&result);
        observer(RequestObservation {
            reached,
            generation,
            operation,
            reason: if reached {
                None
            } else {
                failure_reason(&result)
            },
        });
        result
    }

    async fn send_inner<D: serde::Serialize>(
        &self,
        kind: &str,
        data: D,
    ) -> Result<ResponseEnvelope> {
        let (request, resp) = operation("call engine", async {
            let (request, body) = operation("prepare request", async {
                let head = self.make_head();
                let data = serde_json::to_value(data)?;
                validate_request_data(kind, &data)?;
                let envelope = RequestEnvelope {
                    kind: kind.to_owned(),
                    head,
                    data,
                };
                let body = serde_json::to_string(&envelope)?;
                Ok::<_, ClientError>((envelope, body))
            })
            .await?;
            tracing::debug!(direction = "send_req", payload_bytes = body.len(), kind = %kind, "transport");

            let resp_str = self.network.send(body).await?;
            tracing::debug!(direction = "send_res", payload_bytes = resp_str.len(), kind = %kind, "transport");

            let resp: ResponseEnvelope =
                serde_json::from_str(&resp_str).map_err(ClientError::MalformedReply)?;
            Ok::<_, ClientError>((request, resp))
        })
        .await?;

        let corr_id = request.head.corr_id;
        let request_data = request.data;
        let status = resp.head.status;
        // The engine answers an unparseable request with an empty kind and
        // correlation id. That reply is a recognized rejection, not a reply
        // to a different operation.
        let malformed_engine_envelope = resp.kind.is_empty()
            && resp.head.corr_id.is_empty()
            && status == 400
            && kind != "engine.info";

        if resp.kind != kind && !malformed_engine_envelope {
            return Err(malformed_reply(format!(
                "reply kind {:?} does not match request kind {kind:?}",
                resp.kind
            )));
        }

        if resp.head.corr_id != corr_id && !malformed_engine_envelope {
            return Err(malformed_reply(format!(
                "corrId mismatch: sent {corr_id}, got {}",
                resp.head.corr_id
            )));
        }

        if status >= 400 {
            if let Some(error) =
                crate::cancellation::cancellation_refusal(kind, &resp.data, &request_data)
            {
                return Err(error);
            }
            if matches!(
                kind,
                "object.commit" | "object.turn.commit" | "object.invoke"
            ) && status == 409
            {
                match resp.data["code"]
                    .as_str()
                    .or_else(|| resp.data["message"].as_str())
                    .or_else(|| resp.data.as_str())
                {
                    Some("invocation_conflict") => {
                        return Err(ClientError::ActorInvocationConflict)
                    }
                    Some("command_conflict") => return Err(ClientError::ObjectCommandConflict),
                    Some("turn_busy") => return Err(ClientError::ObjectTurnBusy),
                    Some("turn_lost") => return Err(ClientError::ObjectTurnLost),
                    _ => {}
                }
            }
            if status == 409 && is_retry_policy_mismatch(&resp.data) {
                return Err(ClientError::RetryPolicyMismatch {
                    task_id: request_data["id"].as_str().unwrap_or("").to_owned(),
                    version: request_data["version"].as_i64().unwrap_or(-1) as i32,
                    expected_policy_id: resp.data["expectedPolicyId"].as_str().map(str::to_owned),
                    provided_policy_id: resp.data["providedPolicyId"].as_str().map(str::to_owned),
                });
            }
            let version_mismatch = resp.data.get("reason").and_then(|value| value.as_str())
                == Some(crate::wire::VERSION_MISMATCH_CODE);
            if version_mismatch {
                let message = resp
                    .data
                    .get("message")
                    .and_then(|value| value.as_str())
                    .unwrap_or("server error")
                    .to_owned();
                return Err(ClientError::ServerReply {
                    code: status,
                    message,
                    data: resp.data,
                });
            }
            let msg = resp
                .data
                .get("message")
                .and_then(|m| m.as_str())
                .or_else(|| resp.data.as_str())
                .unwrap_or("server error")
                .to_owned();
            if let Some(error) = payload_too_large_from_state_message(kind, status, &msg) {
                return Err(error);
            }
            // Signal refusals carry an engine `data.code` that distinguishes
            // a corrected request from a conflict to reconcile. Keep the
            // structured payload instead of collapsing it to a status-only
            // error.
            if kind.starts_with("signal.")
                && resp
                    .data
                    .get("code")
                    .and_then(|code| code.as_str())
                    .is_some()
            {
                return Err(ClientError::ServerReply {
                    code: status,
                    message: msg,
                    data: resp.data,
                });
            }
            return Err(ClientError::ServerError {
                code: status,
                message: msg,
            });
        }

        if !is_success_status(kind, status) {
            return Err(ClientError::ServerError {
                code: status,
                message: format!("unrecognized success status {status} for {kind}"),
            });
        }

        Ok(resp)
    }
}

fn new_listener_nonce() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether one request result proves that the request reached the engine.
///
/// A reply with an HTTP-style status in 200..500 proves reachability except
/// for the statuses that describe the request path: 401, 403, 408 and 429.
/// Transport failures, timeouts and malformed replies prove nothing.
pub(crate) fn reply_reached_engine(result: &Result<ResponseEnvelope>) -> bool {
    match result {
        Ok(_) => true,
        Err(ClientError::ServerError { code, .. }) | Err(ClientError::ServerReply { code, .. }) => {
            (200..500).contains(code) && !matches!(code, 401 | 403 | 408 | 429)
        }
        Err(ClientError::PayloadTooLarge { status, kind, .. }) => {
            *kind == PayloadLimitKind::State
                && (200..500).contains(status)
                && !matches!(status, 401 | 403 | 408 | 429)
        }
        Err(_) => false,
    }
}

fn is_retry_policy_mismatch(data: &serde_json::Value) -> bool {
    data.get("code").and_then(|code| code.as_str()) == Some(RETRY_POLICY_MISMATCH_CODE)
        || data.as_str() == Some("retry policy mismatch")
}

fn is_success_status(kind: &str, status: i32) -> bool {
    status == 200 || (kind == "task.suspend" && status == 300)
}

// ─── LocalNetwork ─────────────────────────────────────────────────────────────

/// Re-export the in-process local network so users only need one import path.
pub use crate::local_network::LocalNetwork;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn retry_policy_mismatch_is_typed_from_nats_and_connect_error_shapes() {
        let nats = serde_json::json!({
            "code": RETRY_POLICY_MISMATCH_CODE,
            "expectedPolicyId": "policy-a",
            "providedPolicyId": "policy-b"
        });
        assert!(is_retry_policy_mismatch(&nats));
        assert!(is_retry_policy_mismatch(&serde_json::json!(
            "retry policy mismatch"
        )));
        assert!(!is_retry_policy_mismatch(&serde_json::json!("conflict")));
    }

    struct ScriptedNetwork {
        status: Option<i32>,
    }

    struct MismatchStatusNetwork {
        status: i32,
    }

    struct PlainConflictNetwork;

    #[async_trait::async_trait]
    impl Network for PlainConflictNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            Ok(serde_json::json!({
                "kind": request["kind"],
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": 409,
                    "version": VERSION,
                },
                "data": { "message": "conflict" },
            })
            .to_string())
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            unreachable!("plain conflict test does not subscribe")
        }

        fn new_inbox(&self) -> String {
            "_INBOX.test".to_owned()
        }
    }

    #[async_trait::async_trait]
    impl Network for MismatchStatusNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            Ok(serde_json::json!({
                "kind": request["kind"],
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": self.status,
                    "version": VERSION,
                },
                "data": {
                    "code": RETRY_POLICY_MISMATCH_CODE,
                    "message": "retry policy mismatch",
                    "expectedPolicyId": "policy-a",
                    "providedPolicyId": "policy-b",
                },
            })
            .to_string())
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            unreachable!("mismatch status test does not subscribe")
        }

        fn new_inbox(&self) -> String {
            "_INBOX.test".to_owned()
        }
    }

    #[tokio::test]
    async fn retry_mismatch_guard_requires_the_conflict_status() {
        let transport = Transport::new(
            Arc::new(MismatchStatusNetwork { status: 400 }),
            "mismatch-status",
        );
        let error = transport
            .send(
                "task.release",
                serde_json::json!({ "id": "t", "version": 1 }),
            )
            .await
            .expect_err("400 with a mismatch body is still a bad request");
        assert!(matches!(error, ClientError::ServerError { code: 400, .. }));

        let transport = Transport::new(
            Arc::new(MismatchStatusNetwork { status: 409 }),
            "mismatch-status",
        );
        let error = transport
            .send(
                "task.release",
                serde_json::json!({ "id": "t", "version": 1 }),
            )
            .await
            .expect_err("409 mismatch must be typed");
        assert!(matches!(error, ClientError::RetryPolicyMismatch { .. }));

        let transport = Transport::new(Arc::new(PlainConflictNetwork), "plain-conflict");
        let error = transport
            .send(
                "task.release",
                serde_json::json!({ "id": "t", "version": 1 }),
            )
            .await
            .expect_err("ordinary 409 must stay a server error");
        assert!(matches!(error, ClientError::ServerError { code: 409, .. }));
    }

    #[async_trait::async_trait]
    impl Network for ScriptedNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let Some(status) = self.status else {
                return Err(ClientError::NetworkError(anyhow::anyhow!(
                    "scripted transport failure"
                )));
            };
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            Ok(serde_json::json!({
                "kind": request["kind"],
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": status,
                    "version": VERSION,
                },
                "data": { "message": "scripted" },
            })
            .to_string())
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            unreachable!("transport observer test does not subscribe")
        }

        fn new_inbox(&self) -> String {
            "_INBOX.test".to_owned()
        }
    }

    async fn observe_send(status: Option<i32>) -> (bool, bool) {
        let observations = Arc::new(Mutex::new(Vec::new()));
        let observed = observations.clone();
        let observer: RequestObserver = Arc::new(move |observation| {
            assert_eq!(observation.generation, 3);
            observed.lock().unwrap().push(observation.reached);
        });
        let transport = Transport::new(Arc::new(ScriptedNetwork { status }), "observer-test")
            .with_result_observer(Arc::new(AtomicU64::new(3)), observer);

        let result = transport
            .send("promise.get", serde_json::json!({ "id": "promise" }))
            .await;
        let observations = observations.lock().unwrap();
        assert_eq!(observations.len(), 1);
        (result.is_ok(), observations[0])
    }

    #[tokio::test]
    async fn request_observer_only_marks_engine_replies_as_reached() {
        assert_eq!(observe_send(Some(200)).await, (true, true));
        assert_eq!(observe_send(Some(401)).await, (false, false));
        assert_eq!(observe_send(Some(503)).await, (false, false));
        assert_eq!(observe_send(None).await, (false, false));
    }

    #[test]
    fn pending_nats_connections_are_not_connected() {
        assert_eq!(
            nats_connection_state(async_nats::connection::State::Connected),
            NetworkConnectionState::Connected
        );
        assert_eq!(
            nats_connection_state(async_nats::connection::State::Pending),
            NetworkConnectionState::Disconnected
        );
        assert_eq!(
            nats_connection_state(async_nats::connection::State::Disconnected),
            NetworkConnectionState::Disconnected
        );
    }

    #[test]
    fn request_operation_vocabulary_is_bounded() {
        let known = [
            "promise.create",
            "promise.get",
            "promise.register_listener",
            "promise.search",
            "promise.settle",
            "task.acquire",
            "task.fulfill",
            "task.heartbeat",
            "task.release",
            "task.suspend",
            "schedule.create",
            "schedule.get",
            "schedule.delete",
            "engine.info",
        ];
        for kind in known {
            assert_ne!(RequestOperation::from_kind(kind), RequestOperation::Other);
            assert_eq!(RequestOperation::from_kind(kind).as_str(), kind);
        }
        assert_eq!(
            RequestOperation::from_kind("unrecognized.operation"),
            RequestOperation::Other
        );
        assert_eq!(RequestOperation::Other.as_str(), "other");
        assert_eq!(RequestOperation::Subscribe.as_str(), "subscribe");
    }

    #[test]
    fn failure_reasons_use_a_fixed_vocabulary() {
        let reason = |error: &ClientError| failure_reason_from_error(error).as_str();
        assert_eq!(
            reason(&ClientError::RequestTimeout { millis: 1 }),
            "timeout"
        );
        assert_eq!(reason(&ClientError::AwaitTimeout), "timeout");
        assert_eq!(
            reason(&ClientError::NetworkError(anyhow::anyhow!(
                "connection refused"
            ))),
            "connection_refused"
        );
        assert_eq!(
            reason(&ClientError::NetworkError(anyhow::anyhow!("disconnected"))),
            "disconnected"
        );
        assert_eq!(
            reason(&ClientError::NetworkError(anyhow::anyhow!("boom"))),
            "connection_error"
        );
        assert_eq!(
            reason(&ClientError::ServerError {
                code: 503,
                message: "unavailable".to_owned()
            }),
            "status_503"
        );
        assert_eq!(
            reason(&ClientError::ServerError {
                code: 500,
                message: "unavailable".to_owned()
            }),
            "status_5xx"
        );
        assert_eq!(
            reason(&ClientError::ServerError {
                code: 401,
                message: "unauthorized".to_owned()
            }),
            "status_4xx"
        );
        assert_eq!(
            reason(&ClientError::MalformedReply(
                serde_json::from_str::<serde_json::Value>("{{").unwrap_err()
            )),
            "malformed_reply"
        );
        assert_eq!(
            reason(&ClientError::ConnectionError("refused".to_owned())),
            "connection_error"
        );
        assert_eq!(reason(&ClientError::Terminal("other".to_owned())), "other");
    }

    #[test]
    fn listener_addresses_are_stable_per_transport_and_promise() {
        let network = Arc::new(ScriptedNetwork { status: Some(200) });
        let first = Transport::new(network.clone(), "listener-test");
        let second = Transport::new(network, "listener-test");

        assert_eq!(
            first.listener_inbox("promise-a"),
            first.listener_inbox("promise-a")
        );
        assert_ne!(
            first.listener_inbox("promise-a"),
            first.listener_inbox("promise-b")
        );
        assert_ne!(
            first.listener_inbox("promise-a"),
            second.listener_inbox("promise-a")
        );
    }
}
