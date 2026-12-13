//! Durable signal inbox operations.
//!
//! A logical signal inbox belongs to one origin and survives workflow
//! generations. Messages are deduplicated by `(inbox, signal, messageId)`
//! and carry a per-signal sequence. Receives consume through a logical
//! cursor, so an accepted but unconsumed message crosses generation
//! rollover exactly once.
//!
//! `SignalClient` is the caller-facing API. Workflow code running in a task
//! can use [`crate::context::Context::signal_bind`] and
//! [`crate::context::Context::signal_receive`] to bind its task generation
//! and consume from the inbox.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{ClientError, Result};
use crate::network::Transport;
#[cfg(feature = "payload-protection")]
use crate::protection::{Field, SignalIdentity};
use crate::wire::Value;

/// Engine capability that advertises the durable signal inbox.
pub const SIGNAL_INBOX_CAPABILITY: &str = "signal.inbox.v1";

/// `data.code` for a send identity that already accepted a different payload.
pub const SIGNAL_CONFLICT_CODE: &str = "conflict";
/// `data.code` for a new message or bind on a terminal logical run.
pub const SIGNAL_WORKFLOW_FINISHED_CODE: &str = "workflow_finished";
/// `data.code` for an explicit generation that is not active.
pub const SIGNAL_GENERATION_CLOSED_CODE: &str = "generation_closed";
/// `data.code` for a send whose deadline already passed.
pub const SIGNAL_EXPIRED_CODE: &str = "expired";
/// `data.code` for a full inbox or per-signal queue.
pub const SIGNAL_INBOX_FULL_CODE: &str = "inbox_full";

/// The retained receipt for one `(inbox, signal, messageId)` identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalReceipt {
    pub inbox: String,
    pub signal: String,
    #[serde(rename = "messageId")]
    pub message_id: String,
    pub sequence: u64,
    /// `accepted`, `delivered`, or `expired`.
    pub state: String,
    #[serde(rename = "payloadHash")]
    pub payload_hash: String,
    #[serde(rename = "timeoutAt", default)]
    pub timeout_at: Option<i64>,
    #[serde(rename = "acceptedAt", default)]
    pub accepted_at: i64,
    #[serde(rename = "deliveredAt", default)]
    pub delivered_at: Option<i64>,
    #[serde(rename = "deliveryCount", default)]
    pub delivery_count: u64,
    /// Active generation when the send committed, or 0 before the first
    /// receive binds a generation.
    #[serde(default)]
    pub generation: u64,
}

/// A consumed message: its receipt plus the stored payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalDelivery {
    #[serde(flatten)]
    pub receipt: SignalReceipt,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone)]
enum SignalPayload {
    Empty,
    Wire(Value),
    Logical(serde_json::Value),
}

/// Options for [`SignalClient::send`].
#[derive(Debug, Clone)]
pub struct SignalSendOptions {
    inbox: String,
    signal: String,
    message_id: String,
    payload: SignalPayload,
    timeout_at: Option<i64>,
    generation: Option<u64>,
    inbox_capacity: Option<u64>,
    signal_capacity: Option<u64>,
}

impl SignalSendOptions {
    pub fn new(
        inbox: impl Into<String>,
        signal: impl Into<String>,
        message_id: impl Into<String>,
    ) -> Self {
        Self {
            inbox: inbox.into(),
            signal: signal.into(),
            message_id: message_id.into(),
            payload: SignalPayload::Empty,
            timeout_at: None,
            generation: None,
            inbox_capacity: None,
            signal_capacity: None,
        }
    }

    /// Payload stored with the message. Defaults to an empty value.
    pub fn payload(mut self, payload: Value) -> Self {
        self.payload = SignalPayload::Wire(payload);
        self
    }

    /// Logical payload encoded by the configured codec.
    pub fn payload_json(mut self, payload: serde_json::Value) -> Self {
        self.payload = SignalPayload::Logical(payload);
        self
    }

    /// Serialize a logical payload for the configured codec.
    pub fn payload_value<T: serde::Serialize>(mut self, payload: T) -> Result<Self> {
        self.payload = SignalPayload::Logical(serde_json::to_value(payload)?);
        Ok(self)
    }

    /// Absolute epoch-millisecond deadline for the message.
    pub fn timeout_at(mut self, timeout_at: i64) -> Self {
        self.timeout_at = Some(timeout_at);
        self
    }

    /// Explicit generation address. Any value other than the active
    /// generation is refused with `generation_closed`.
    pub fn generation(mut self, generation: u64) -> Self {
        self.generation = Some(generation);
        self
    }

    /// Queue capacity applied when the inbox is created. Default 1024.
    pub fn inbox_capacity(mut self, inbox_capacity: u64) -> Self {
        self.inbox_capacity = Some(inbox_capacity);
        self
    }

    /// Per-signal queue capacity applied when the inbox is created.
    /// Default 256.
    pub fn signal_capacity(mut self, signal_capacity: u64) -> Self {
        self.signal_capacity = Some(signal_capacity);
        self
    }
}

/// Options for [`SignalClient::receive`].
#[derive(Debug, Clone)]
pub struct SignalReceiveOptions {
    inbox: String,
    signal: String,
    task_id: Option<String>,
    version: Option<i32>,
    generation: Option<u64>,
    cursor: Option<u64>,
    wait: bool,
}

impl SignalReceiveOptions {
    pub fn new(inbox: impl Into<String>, signal: impl Into<String>) -> Self {
        Self {
            inbox: inbox.into(),
            signal: signal.into(),
            task_id: None,
            version: None,
            generation: None,
            cursor: None,
            wait: false,
        }
    }

    /// Workflow task performing the receive. Required when `wait` is true.
    pub fn task_id(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    /// Task acquisition version. Required when `wait` is true.
    pub fn version(mut self, version: i32) -> Self {
        self.version = Some(version);
        self
    }

    /// Generation performing the receive. Defaults to the active
    /// generation, or 1 for a new inbox.
    pub fn generation(mut self, generation: u64) -> Self {
        self.generation = Some(generation);
        self
    }

    /// Zero-based consume position for this generation and signal.
    pub fn cursor(mut self, cursor: u64) -> Self {
        self.cursor = Some(cursor);
        self
    }

    /// Suspend the task when no message is available.
    pub fn wait(mut self, wait: bool) -> Self {
        self.wait = wait;
        self
    }
}

/// Options for [`SignalClient::bind`].
#[derive(Debug, Clone)]
pub struct SignalBindOptions {
    inbox: String,
    generation: u64,
    task_id: String,
}

impl SignalBindOptions {
    pub fn new(inbox: impl Into<String>, generation: u64, task_id: impl Into<String>) -> Self {
        Self {
            inbox: inbox.into(),
            generation,
            task_id: task_id.into(),
        }
    }
}

/// Successful `signal.send` outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalSendOutcome {
    pub receipt: SignalReceipt,
    #[serde(default)]
    pub duplicate: bool,
    #[serde(rename = "activeGeneration", default)]
    pub active_generation: u64,
}

/// Successful `signal.receive` outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalReceiveOutcome {
    /// The consumed message, or `None` when no message was available.
    #[serde(default)]
    pub message: Option<SignalDelivery>,
    /// True when a waiting receive suspended the task.
    #[serde(default)]
    pub waiting: bool,
    /// True when this `(generation, signal, cursor)` assignment was already
    /// consumed. Replay reads do not increase `deliveryCount`.
    #[serde(default)]
    pub replay: bool,
    #[serde(rename = "activeGeneration", default)]
    pub active_generation: u64,
    /// True when the assignment points at a payload compacted by terminal
    /// state. `receipt` carries the retained dedupe record.
    #[serde(default)]
    pub compacted: bool,
    /// Retained receipt for a compacted assignment.
    #[serde(default)]
    pub receipt: Option<SignalReceipt>,
}

/// Successful `signal.bind` outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalBindOutcome {
    pub inbox: String,
    #[serde(rename = "activeGeneration")]
    pub active_generation: u64,
    #[serde(rename = "taskId")]
    pub task_id: String,
}

/// Successful `signal.receipt` lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalReceiptLookup {
    pub receipt: SignalReceipt,
    #[serde(rename = "activeGeneration", default)]
    pub active_generation: u64,
}

/// Successful `signal.close` outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalCloseOutcome {
    pub inbox: String,
    /// `terminal`.
    pub state: String,
}

#[derive(Debug, Clone, Serialize)]
struct SignalSendData {
    inbox: String,
    signal: String,
    #[serde(rename = "messageId")]
    message_id: String,
    payload: Value,
    #[serde(rename = "timeoutAt", skip_serializing_if = "Option::is_none")]
    timeout_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    #[serde(rename = "inboxCapacity", skip_serializing_if = "Option::is_none")]
    inbox_capacity: Option<u64>,
    #[serde(rename = "signalCapacity", skip_serializing_if = "Option::is_none")]
    signal_capacity: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct SignalReceiveData {
    inbox: String,
    signal: String,
    #[serde(rename = "taskId", skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<u64>,
    wait: bool,
}

#[derive(Debug, Clone, Serialize)]
struct SignalBindData {
    inbox: String,
    generation: u64,
    #[serde(rename = "taskId")]
    task_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct SignalReceiptData {
    inbox: String,
    signal: String,
    #[serde(rename = "messageId")]
    message_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct SignalCloseData {
    inbox: String,
}

/// Sub-client for the durable signal inbox.
///
/// Cheap to clone: it shares the underlying transport.
#[derive(Clone)]
pub struct SignalClient {
    transport: Arc<Transport>,
}

impl SignalClient {
    pub fn new(transport: Arc<Transport>) -> Self {
        Self { transport }
    }

    /// Append a message to a logical inbox.
    ///
    /// A retry with the same identity and payload returns the original
    /// receipt with `duplicate = true`. The same identity with a different
    /// payload returns a `conflict` error carrying the original receipt.
    pub async fn send(&self, opts: SignalSendOptions) -> Result<SignalSendOutcome> {
        #[cfg(feature = "payload-protection")]
        let payload = self.encode_payload(&opts)?;
        #[cfg(not(feature = "payload-protection"))]
        let payload = match opts.payload {
            SignalPayload::Empty => Value::default(),
            SignalPayload::Wire(value) => value,
            SignalPayload::Logical(value) => crate::codec::encode(&value)?,
        };
        let data = SignalSendData {
            inbox: opts.inbox,
            signal: opts.signal,
            message_id: opts.message_id,
            payload,
            timeout_at: opts.timeout_at,
            generation: opts.generation,
            inbox_capacity: opts.inbox_capacity,
            signal_capacity: opts.signal_capacity,
        };
        let resp = self.transport.send("signal.send", &data).await?;
        decode(resp.data, "signal.send")
    }

    /// Consume from a signal queue.
    ///
    /// The `(generation, signal, cursor)` assignment is replay-stable.
    /// Repeating the same receive returns the same message with
    /// `replay = true` and does not increase `deliveryCount`.
    pub async fn receive(&self, opts: SignalReceiveOptions) -> Result<SignalReceiveOutcome> {
        if opts.generation == Some(0) {
            return Err(invalid_generation("signal.receive"));
        }
        let data = SignalReceiveData {
            inbox: opts.inbox,
            signal: opts.signal,
            task_id: opts.task_id,
            version: opts.version,
            generation: opts.generation,
            cursor: opts.cursor,
            wait: opts.wait,
        };
        let resp = self.transport.send("signal.receive", &data).await?;
        let outcome: SignalReceiveOutcome = decode(resp.data, "signal.receive")?;
        #[cfg(feature = "payload-protection")]
        let outcome = self.decode_payload(outcome)?;
        Ok(outcome)
    }

    /// Activate or confirm the generation bound to a workflow task.
    ///
    /// Bind never consumes a message or assigns a sequence.
    pub async fn bind(&self, opts: SignalBindOptions) -> Result<SignalBindOutcome> {
        if opts.generation == 0 {
            return Err(invalid_generation("signal.bind"));
        }
        let data = SignalBindData {
            inbox: opts.inbox,
            generation: opts.generation,
            task_id: opts.task_id,
        };
        let resp = self.transport.send("signal.bind", &data).await?;
        decode(resp.data, "signal.bind")
    }

    /// Read the retained receipt for one message identity.
    ///
    /// Returns a 404 server error when no dedupe record exists.
    pub async fn receipt(
        &self,
        inbox: &str,
        signal: &str,
        message_id: &str,
    ) -> Result<SignalReceiptLookup> {
        let data = SignalReceiptData {
            inbox: inbox.to_owned(),
            signal: signal.to_owned(),
            message_id: message_id.to_owned(),
        };
        let resp = self.transport.send("signal.receipt", &data).await?;
        decode(resp.data, "signal.receipt")
    }

    /// Mark the logical inbox terminal and compact its payloads.
    ///
    /// Repeating close returns `state = "terminal"`.
    pub async fn close(&self, inbox: &str) -> Result<SignalCloseOutcome> {
        let data = SignalCloseData {
            inbox: inbox.to_owned(),
        };
        let resp = self.transport.send("signal.close", &data).await?;
        decode(resp.data, "signal.close")
    }

    #[cfg(feature = "payload-protection")]
    fn encode_payload(&self, opts: &SignalSendOptions) -> Result<Value> {
        let codec = self.transport.codec();
        let Some(protected) = codec.protected() else {
            return Ok(match &opts.payload {
                SignalPayload::Empty => Value::default(),
                SignalPayload::Wire(value) => value.clone(),
                SignalPayload::Logical(value) => crate::codec::encode(value)?,
            });
        };
        let identity = SignalIdentity::new(&opts.inbox, &opts.signal, &opts.message_id);
        let logical = match &opts.payload {
            SignalPayload::Empty => serde_json::json!({}),
            SignalPayload::Logical(value) => value.clone(),
            SignalPayload::Wire(_) => {
                return Err(ClientError::UnsupportedEnvelope {
                    reason: "invalid_value".to_owned(),
                    alias: None,
                    origin: protected.origin().to_owned(),
                    field: Some(Field::Signal.as_str().to_owned()),
                    promise_id: Some(Box::new(identity.error_id())),
                })
            }
        };
        protected.seal_logical(
            &logical,
            &identity.error_id(),
            Field::Signal,
            None,
            Some(&identity),
            None,
        )
    }

    #[cfg(feature = "payload-protection")]
    fn decode_payload(&self, mut outcome: SignalReceiveOutcome) -> Result<SignalReceiveOutcome> {
        let codec = self.transport.codec();
        let Some(protected) = codec.protected() else {
            return Ok(outcome);
        };
        if let Some(message) = outcome.message.as_mut() {
            let identity = SignalIdentity::new(
                &message.receipt.inbox,
                &message.receipt.signal,
                &message.receipt.message_id,
            );
            let logical = protected.decode_wire(
                &message.payload,
                &identity.error_id(),
                Field::Signal,
                None,
                Some(&identity),
            )?;
            message.payload = crate::codec::encode(&logical)?;
        }
        Ok(outcome)
    }
}

fn invalid_generation(operation: &str) -> ClientError {
    ClientError::InvalidRequest {
        operation: operation.to_owned(),
        message: "signal generation must be a positive integer".to_owned(),
    }
}

fn decode<T: serde::de::DeserializeOwned>(data: serde_json::Value, operation: &str) -> Result<T> {
    serde_json::from_value(data).map_err(|error| {
        ClientError::MalformedReply(<serde_json::Error as serde::de::Error>::custom(format!(
            "{operation} response: {error}"
        )))
    })
}
