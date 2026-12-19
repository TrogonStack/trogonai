//! Error types for the durable-nats SDK.

use thiserror::Error;

use std::collections::{BTreeSet, HashMap};

use crate::durable::ChildIdentity;
use crate::engine::EngineInfo;
use crate::local_network::LocalUnsupportedOperationError;
use crate::promises::TaskLease;
use crate::wire::Value;

use crate::cancellation::CancellationRecord;

/// Stable machine-readable code for a transport or state payload refusal.
pub const PAYLOAD_TOO_LARGE_CODE: &str = "payload_too_large";

const PAYLOAD_OPERATION_HEADER: &str = "workflow:payload_operation";
const PAYLOAD_SIZE_HEADER: &str = "workflow:payload_size";
const PAYLOAD_LIMIT_HEADER: &str = "workflow:payload_limit";
const PAYLOAD_KIND_HEADER: &str = "workflow:payload_kind";

/// Which ceiling refused a request or stored value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadLimitKind {
    /// The broker's advertised NATS `max_payload` or the HTTP body limit.
    Transport,
    /// The engine's serialized-state budget.
    State,
}

impl PayloadLimitKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::State => "state",
        }
    }
}

impl std::fmt::Display for PayloadLimitKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The canonical error type for all SDK operations.
#[derive(Debug, Error)]
pub enum ClientError {
    /// The same invocation ID was submitted with different input, method or retry limit.
    #[error("actor invocation ID already used for a different request")]
    ActorInvocationConflict,

    /// Return from an actor handler to fail the invocation without retrying.
    #[error("terminal actor failure")]
    ActorTerminal,

    /// The actor persisted a wait and released its attempt lease.
    #[error("actor invocation suspended")]
    ActorSuspended,

    /// The command ID already identifies a different object operation.
    #[error("object command ID was already used for a different operation")]
    ObjectCommandConflict,

    /// An optimistic write conflicts with an active or queued turn.
    #[error("object has an active or queued exclusive turn")]
    ObjectTurnBusy,

    /// The caller lost its queue entry or its right to commit.
    #[error("exclusive object turn lost")]
    ObjectTurnLost,

    /// The caller did not acquire the turn before its wait timeout.
    #[error("timed out waiting for an exclusive object turn")]
    ObjectTurnTimeout,

    /// Another writer won each optimistic commit attempt.
    #[error("object changed during every commit attempt")]
    ObjectContention,

    /// The server returned a non-2xx status code.
    #[error("server error {code}: {message}")]
    ServerError { code: i32, message: String },

    /// The server returned a structured non-2xx reply with a machine-readable
    /// reason. Kept separate from [`ClientError::ServerError`] so existing
    /// status-only error matching is unchanged.
    #[error("server error {code}: {message}")]
    ServerReply {
        code: i32,
        message: String,
        data: serde_json::Value,
    },

    /// An encoded request or resulting state exceeded a transport or engine
    /// state payload limit. The rejected value is never retained.
    #[error(
        "{operation} exceeded the {kind} payload limit of {limit} bytes (observed {observed:?})"
    )]
    PayloadTooLarge {
        operation: String,
        observed: Option<usize>,
        limit: usize,
        kind: PayloadLimitKind,
        status: i32,
    },

    /// Network or transport failure.
    #[error("network error: {0}")]
    NetworkError(#[from] anyhow::Error),

    /// JSON serialization or deserialization error.
    #[error("codec error: {0}")]
    CodecError(#[from] serde_json::Error),

    /// A typed request violated its wire contract before it was sent.
    #[error("invalid {operation} request: {message}")]
    InvalidRequest { operation: String, message: String },

    /// The server replied, but the reply could not be parsed.
    #[error("malformed server reply: {0}")]
    MalformedReply(#[source] serde_json::Error),

    /// The server refused a task-scoped call because this worker no longer
    /// holds the lease: the task moved to another version or another worker.
    /// The worker abandons the attempt without settling or releasing it.
    #[error("lease lost on {0}")]
    LeaseLost(TaskLease),

    /// The server refused to suspend the task, so waiting on a child cannot
    /// end. The attempt ends and counts as a failure.
    #[error("suspend of {lease} refused with status {status}")]
    SuspendRefused { lease: TaskLease, status: i32 },

    /// The engine retained a retry budget owned by a different policy. The
    /// worker fails the run instead of executing under an incompatible
    /// budget. Policy migration is not provided.
    #[error(
        "retry policy mismatch on task {task_id} version {version}: retained {expected_policy_id:?}, worker registered {provided_policy_id:?}"
    )]
    RetryPolicyMismatch {
        task_id: String,
        version: i32,
        expected_policy_id: Option<String>,
        provided_policy_id: Option<String>,
    },

    /// A base64 decode failure.
    #[error("base64 decode error: {0}")]
    Base64Error(#[from] base64::DecodeError),

    /// A promise that should have been resolved was rejected.
    #[error("promise rejected: {0}")]
    Rejected(String),

    /// The workflow reached its own deadline and was settled as timed out.
    #[error("promise {id} timed out")]
    PromiseTimedOut { id: String },

    /// The promise was not found.
    #[error("promise not found: {id}")]
    NotFound { id: String },

    /// The run has no cancellation record.
    #[error("cancellation not found for run {id}")]
    CancelNotFound { id: String },

    /// The engine only writes cancellation reason version 1.
    #[error("unsupported cancellation reason version {version} for run {id}")]
    UnsupportedReasonVersion { id: String, version: u32 },

    /// A cancel id was reused with a different reason or requester.
    #[error("cancel id {cancel_id} for run {id} was already used with a different intent")]
    CancelIdConflict {
        id: String,
        cancel_id: String,
        record: Option<Box<CancellationRecord>>,
    },

    /// A run that was never acquired has no worker that can acknowledge it.
    #[error("run {id} was never acquired and has no worker acknowledgement")]
    NotAcquired { id: String },

    /// The acknowledgement came from a different pid or lease version.
    #[error("lease holder mismatch acknowledging run {id}")]
    LeaseHolderMismatch {
        id: String,
        pid: String,
        version: i32,
        record: Option<Box<CancellationRecord>>,
    },

    /// The lease holder already acknowledged a different body.
    #[error("cancellation acknowledgement conflict for run {id}")]
    AckConflict {
        id: String,
        record: Option<Box<CancellationRecord>>,
    },

    /// The cancellation was already reconciled with a different body.
    #[error("cancellation reconciliation conflict for run {id}")]
    ReconcileConflict {
        id: String,
        record: Option<Box<CancellationRecord>>,
    },

    /// A normal child write named a parent whose cancellation won.
    #[error("parent run {parent_id} is canceled")]
    ParentCanceled { parent_id: String },

    /// The worker observed cancellation for the run it is executing.
    #[error("run {id} was canceled at lease version {version}")]
    RunCanceled { id: String, version: i32 },

    /// One execution may register only one cleanup hook.
    #[error("cleanup hook already registered for run {id}")]
    CleanupHookAlreadyRegistered { id: String },

    /// Awaiting a handle timed out.
    #[error("await timeout")]
    AwaitTimeout,

    /// A Connect-RPC request exceeded its configured elapsed-time budget.
    #[error("request timeout after {millis} ms")]
    RequestTimeout { millis: u64 },

    /// Connection to the NATS server failed.
    #[error("connection error: {0}")]
    ConnectionError(String),

    /// The code made a call whose identity does not match the stored child.
    ///
    /// `expected` is the identity recorded on the stored child and `found` is
    /// the identity of the call being made now. The worker releases the task
    /// instead of settling it.
    #[error("nondeterminism at {child_id}: stored child is {expected}, current call is {found}")]
    Nondeterminism {
        child_id: String,
        expected: ChildIdentity,
        found: ChildIdentity,
    },

    /// A function registered as not idempotent started and left no recorded
    /// outcome, so it may or may not have taken effect.
    #[error("interrupted: {child_id} started without a recorded outcome")]
    Interrupted { child_id: String },

    /// A read or write the replay contract depends on (journal load, version
    /// marker) failed. The worker releases the task without consuming a retry.
    #[error("transient error: {0}")]
    Transient(String),

    /// The function failed in a way a retry cannot change, so the task is
    /// rejected without consuming the retry policy.
    #[error("{0}")]
    Terminal(String),

    /// A replay stopped at a call that would write to the server.
    #[error("replay stopped")]
    ReplayStopped,

    /// Engine discovery did not complete because the responding instance or
    /// the transport was temporarily unavailable. The original failure is
    /// retained in `cause` when one exists.
    #[error("engine discovery unavailable: {message}")]
    EngineUnavailable {
        message: String,
        status: Option<i32>,
        cause: Option<Box<ClientError>>,
    },

    /// The responding engine cannot satisfy the requested discovery contract.
    #[error("engine incompatible: {message}")]
    EngineIncompatible {
        message: String,
        status: Option<i32>,
        missing_capabilities: BTreeSet<String>,
        engine_info: Option<Box<EngineInfo>>,
    },

    /// The in-process backend does not implement the requested operation.
    /// The capability names the explicit gap when one exists.
    #[error("{0}")]
    LocalUnsupportedOperation(#[from] LocalUnsupportedOperationError),

    /// Replay attempted a network operation outside its read-only contract.
    #[error("replay attempted a write: {operation}")]
    ReplayReadOnly { operation: String },

    /// The configured keyring does not contain the alias named by a
    /// protected Value or fingerprint.
    #[error("payload protection key not found ({reason})")]
    KeyNotFound {
        reason: String,
        alias: Option<Box<String>>,
        origin: String,
        field: Option<String>,
        promise_id: Option<Box<String>>,
    },

    /// A protected Value failed authenticated decryption.
    #[error("payload protection authentication failed ({reason})")]
    AuthenticationFailed {
        reason: String,
        alias: Option<Box<String>>,
        origin: String,
        field: Option<String>,
        promise_id: Option<Box<String>>,
    },

    /// A Value is not a supported protected envelope in this context.
    #[error("unsupported payload envelope ({reason})")]
    UnsupportedEnvelope {
        reason: String,
        alias: Option<Box<String>>,
        origin: String,
        field: Option<String>,
        promise_id: Option<Box<String>>,
    },
}

impl ClientError {
    /// Whether the error comes from the server, the network, or the SDK's own
    /// plumbing rather than from the durable function or a divergence.
    ///
    /// A server status of 0 or 5xx or a reply that cannot be parsed is
    /// infrastructure; every 4xx is an application error. A task suspension
    /// travels as a network error and is not one.
    pub fn is_infrastructure(&self) -> bool {
        match self {
            ClientError::ServerError { code, .. } | ClientError::ServerReply { code, .. } => {
                *code == 0 || *code >= 500
            }
            ClientError::ConnectionError(_)
            | ClientError::AwaitTimeout
            | ClientError::RequestTimeout { .. }
            | ClientError::MalformedReply(_)
            | ClientError::Transient(_)
            | ClientError::EngineUnavailable { .. } => true,
            ClientError::NetworkError(e) => !e.to_string().contains("task suspended"),
            _ => false,
        }
    }

    /// Whether this error is a reply the SDK does not recognize.
    ///
    /// An unrecognized status, Connect code, operation kind, or body shape is
    /// ambiguous: the mutation may have committed, so the caller must
    /// reconcile durable state before any further irreversible effect.
    pub fn is_ambiguous_reply(&self) -> bool {
        match self {
            ClientError::MalformedReply(_) => true,
            ClientError::ServerError { code, .. } | ClientError::ServerReply { code, .. } => {
                !is_known_error_status(*code)
            }
            _ => false,
        }
    }

    /// Whether this is the typed transport or state payload-limit refusal.
    pub fn is_payload_too_large(&self) -> bool {
        matches!(self, ClientError::PayloadTooLarge { .. })
    }

    /// Whether this is a typed payload-protection failure.
    pub fn is_protection_error(&self) -> bool {
        matches!(
            self,
            ClientError::KeyNotFound { .. }
                | ClientError::AuthenticationFailed { .. }
                | ClientError::UnsupportedEnvelope { .. }
        )
    }

    /// Stable reason code for a payload-protection failure.
    pub fn protection_reason(&self) -> Option<&str> {
        match self {
            ClientError::KeyNotFound { reason, .. }
            | ClientError::AuthenticationFailed { reason, .. }
            | ClientError::UnsupportedEnvelope { reason, .. } => Some(reason),
            _ => None,
        }
    }

    /// The limit class when this is a payload-limit refusal.
    pub fn payload_limit_kind(&self) -> Option<PayloadLimitKind> {
        match self {
            ClientError::PayloadTooLarge { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    /// Build the compact terminal value a worker stores when the original
    /// result or failure cannot fit. The rejected value is not included.
    pub fn payload_too_large_failure_value(&self) -> Option<Value> {
        let ClientError::PayloadTooLarge {
            operation,
            observed,
            limit,
            kind,
            ..
        } = self
        else {
            return None;
        };
        let mut headers = HashMap::from([
            (
                crate::durable::ERROR_HEADER.to_owned(),
                PAYLOAD_TOO_LARGE_CODE.to_owned(),
            ),
            (PAYLOAD_OPERATION_HEADER.to_owned(), operation.clone()),
            (PAYLOAD_LIMIT_HEADER.to_owned(), limit.to_string()),
            (PAYLOAD_KIND_HEADER.to_owned(), kind.as_str().to_owned()),
        ]);
        if let Some(observed) = observed {
            headers.insert(PAYLOAD_SIZE_HEADER.to_owned(), observed.to_string());
        }
        let data = serde_json::json!({
            "code": PAYLOAD_TOO_LARGE_CODE,
            "message": format!("{operation} exceeded the {kind} payload limit"),
            "operation": operation,
            "size": observed,
            "limit": limit,
            "limitKind": kind.as_str(),
        })
        .to_string();
        Some(Value {
            headers: Some(headers),
            data: Some(data),
        })
    }

    /// Whether this reply is the engine's version-admission refusal.
    pub fn is_version_mismatch(&self) -> bool {
        let ClientError::ServerReply { code, data, .. } = self else {
            return false;
        };
        *code == 409
            && data.get("reason").and_then(|value| value.as_str())
                == Some(crate::wire::VERSION_MISMATCH_CODE)
    }

    /// The structured reply payload for errors that carry one.
    pub fn server_reply_data(&self) -> Option<&serde_json::Value> {
        match self {
            ClientError::ServerReply { data, .. } => Some(data),
            _ => None,
        }
    }

    /// The engine's `data.code` for a structured server refusal.
    ///
    /// Signal refusals use this to distinguish a corrected request from a
    /// conflict that must be reconciled. Returns `None` for status-only
    /// errors and for replies without a string `code`.
    pub fn data_code(&self) -> Option<&str> {
        self.server_reply_data()?.get("code")?.as_str()
    }
}

/// Engine error statuses this SDK revision understands.
pub(crate) fn is_known_error_status(code: i32) -> bool {
    matches!(
        code,
        400 | 401 | 403 | 404 | 408 | 409 | 410 | 422 | 429 | 500 | 501 | 503
    )
}

/// Map the engine's state-budget refusal to the typed error.
///
/// The message is matched exactly so an unrelated 400 keeps its existing
/// `ServerError` mapping and no rejected value is retained.
pub(crate) fn payload_too_large_from_state_message(
    operation: &str,
    status: i32,
    message: &str,
) -> Option<ClientError> {
    if status != 400 {
        return None;
    }
    let (observed, limit) = parse_state_payload_limit(message)?;
    Some(ClientError::PayloadTooLarge {
        operation: operation.to_owned(),
        observed: Some(observed),
        limit,
        kind: PayloadLimitKind::State,
        status,
    })
}

/// Map the HTTP library's body-limit refusal to the typed error.
///
/// The HTTP library rejects the body before the service can measure it, so
/// the observed size is unknown.
pub(crate) fn payload_too_large_from_http_body(
    operation: &str,
    status: i32,
    code: &str,
    message: &str,
) -> Option<ClientError> {
    if status != 429 || code != "resource_exhausted" {
        return None;
    }
    let limit = message.strip_prefix("request body size exceeds limit ")?;
    if !is_decimal(limit) {
        return None;
    }
    Some(ClientError::PayloadTooLarge {
        operation: operation.to_owned(),
        observed: None,
        limit: limit.parse().ok()?,
        kind: PayloadLimitKind::Transport,
        status,
    })
}

/// Rebuild the typed error from a compact worker rejection, if present.
pub(crate) fn payload_too_large_from_value(value: &Value) -> Option<ClientError> {
    let headers = value.headers.as_ref()?;
    if headers.get(crate::durable::ERROR_HEADER)?.as_str() != PAYLOAD_TOO_LARGE_CODE {
        return None;
    }
    let limit = headers.get(PAYLOAD_LIMIT_HEADER)?.parse().ok()?;
    let kind = match headers.get(PAYLOAD_KIND_HEADER)?.as_str() {
        "transport" => PayloadLimitKind::Transport,
        "state" => PayloadLimitKind::State,
        _ => return None,
    };
    let observed = match headers.get(PAYLOAD_SIZE_HEADER) {
        Some(size) => Some(size.parse().ok()?),
        None => None,
    };
    let operation = headers
        .get(PAYLOAD_OPERATION_HEADER)
        .cloned()
        .unwrap_or_else(|| "task.fulfill".to_owned());
    Some(ClientError::PayloadTooLarge {
        operation,
        observed,
        limit,
        kind,
        status: 400,
    })
}

fn parse_state_payload_limit(message: &str) -> Option<(usize, usize)> {
    let rest = message.strip_prefix("resulting state of ")?;
    let (observed, rest) = rest.split_once(" bytes exceeds the ")?;
    let (limit, rest) = rest.split_once(" byte payload limit")?;
    if !rest.is_empty() || !is_decimal(observed) || !is_decimal(limit) {
        return None;
    }
    Some((observed.parse().ok()?, limit.parse().ok()?))
}

fn is_decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Build a malformed-reply error from a shape or recognition failure.
pub(crate) fn malformed_reply(reason: impl Into<String>) -> ClientError {
    ClientError::MalformedReply(<serde_json::Error as serde::de::Error>::custom(
        reason.into(),
    ))
}

impl ClientError {
    /// Whether the error is a failure of the function that raised it, which
    /// settles the child promise. A divergence, a suspension, a lost lease, a
    /// refused suspend and an infrastructure fault belong to the attempt, not
    /// to the child.
    pub fn settles_child(&self) -> bool {
        if self.is_ambiguous_reply() {
            return false;
        }
        !(self.is_infrastructure()
            || matches!(
                self,
                ClientError::Nondeterminism { .. }
                    | ClientError::LeaseLost(_)
                    | ClientError::ParentCanceled { .. }
                    | ClientError::RunCanceled { .. }
                    | ClientError::SuspendRefused { .. }
                    | ClientError::ServerReply { .. }
                    | ClientError::EngineIncompatible { .. }
                    | ClientError::KeyNotFound { .. }
                    | ClientError::AuthenticationFailed { .. }
                    | ClientError::UnsupportedEnvelope { .. }
            )
            || crate::durable::is_suspension(self))
    }
}

impl ClientError {
    /// The original discovery failure when this error represents an
    /// unavailable engine.
    pub fn engine_discovery_cause(&self) -> Option<&ClientError> {
        match self {
            ClientError::EngineUnavailable { cause, .. } => cause.as_deref(),
            _ => None,
        }
    }

    /// Missing required capabilities when admission was refused.
    pub fn missing_capabilities(&self) -> Option<&BTreeSet<String>> {
        match self {
            ClientError::EngineIncompatible {
                missing_capabilities,
                ..
            } => Some(missing_capabilities),
            _ => None,
        }
    }

    /// The discovery response that established an incompatibility.
    pub fn engine_info(&self) -> Option<&EngineInfo> {
        match self {
            ClientError::EngineIncompatible { engine_info, .. } => engine_info.as_deref(),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;

#[cfg(test)]
mod tests {
    use super::*;

    fn server_error(code: i32) -> ClientError {
        ClientError::ServerError {
            code,
            message: "boom".into(),
        }
    }

    #[test]
    fn server_status_zero_and_5xx_are_infrastructure() {
        for code in [0, 500, 503, 599] {
            assert!(server_error(code).is_infrastructure(), "{code}");
        }
    }

    #[test]
    fn server_4xx_is_an_application_error() {
        for code in [400, 403, 404, 409, 413, 499] {
            assert!(!server_error(code).is_infrastructure(), "{code}");
        }
    }

    #[test]
    fn transport_failures_are_infrastructure() {
        assert!(
            ClientError::NetworkError(anyhow::anyhow!("connection closed")).is_infrastructure()
        );
        assert!(ClientError::ConnectionError("refused".into()).is_infrastructure());
        assert!(ClientError::AwaitTimeout.is_infrastructure());
    }

    fn json_error() -> serde_json::Error {
        serde_json::from_str::<serde_json::Value>("{").unwrap_err()
    }

    #[test]
    fn a_malformed_server_reply_is_infrastructure() {
        assert!(ClientError::MalformedReply(json_error()).is_infrastructure());
    }

    #[test]
    fn a_payload_that_fails_to_decode_is_an_application_error() {
        assert!(!ClientError::CodecError(json_error()).is_infrastructure());
    }

    #[test]
    fn payload_too_large_is_typed_and_not_infrastructure() {
        let error = ClientError::PayloadTooLarge {
            operation: "promise.create".to_owned(),
            observed: Some(11),
            limit: 10,
            kind: PayloadLimitKind::Transport,
            status: 400,
        };
        assert!(error.is_payload_too_large());
        assert_eq!(
            error.payload_limit_kind(),
            Some(PayloadLimitKind::Transport)
        );
        assert!(!error.is_infrastructure());
        assert!(!error.is_ambiguous_reply());
        assert!(error.settles_child());
    }

    #[test]
    fn state_refusal_parses_only_the_exact_engine_message() {
        let error = payload_too_large_from_state_message(
            "promise.create",
            400,
            "resulting state of 40000 bytes exceeds the 32512 byte payload limit",
        )
        .expect("state refusal");
        assert!(matches!(
            error,
            ClientError::PayloadTooLarge {
                observed: Some(40_000),
                limit: 32_512,
                kind: PayloadLimitKind::State,
                status: 400,
                ..
            }
        ));

        let sentinel = "SECRET";
        assert!(payload_too_large_from_state_message(
            "promise.create",
            400,
            &format!(
                "resulting state of 40000 bytes exceeds the 32512 byte payload limit {sentinel}"
            ),
        )
        .is_none());
        assert!(payload_too_large_from_state_message(
            "promise.create",
            409,
            "resulting state of 40000 bytes exceeds the 32512 byte payload limit",
        )
        .is_none());
    }

    #[test]
    fn http_body_refusal_parses_only_the_library_message() {
        let error = payload_too_large_from_http_body(
            "promise.get",
            429,
            "resource_exhausted",
            "request body size exceeds limit 4194304",
        )
        .expect("body refusal");
        assert!(matches!(
            error,
            ClientError::PayloadTooLarge {
                observed: None,
                limit: 4_194_304,
                kind: PayloadLimitKind::Transport,
                status: 429,
                ..
            }
        ));
        assert!(payload_too_large_from_http_body(
            "promise.get",
            429,
            "resource_exhausted",
            "quota reached",
        )
        .is_none());
        assert!(payload_too_large_from_http_body(
            "promise.get",
            429,
            "unavailable",
            "request body size exceeds limit 4194304",
        )
        .is_none());
    }

    #[test]
    fn compact_payload_failure_round_trips_without_the_value() {
        let error = ClientError::PayloadTooLarge {
            operation: "task.fulfill".to_owned(),
            observed: Some(99_999),
            limit: 32_768,
            kind: PayloadLimitKind::Transport,
            status: 400,
        };
        let value = error.payload_too_large_failure_value().expect("value");
        let data = value.data.as_deref().expect("data");
        assert!(!data.contains("rejected result"));
        let decoded: serde_json::Value = serde_json::from_str(data).expect("json");
        assert_eq!(decoded["code"], PAYLOAD_TOO_LARGE_CODE);
        assert_eq!(decoded["limitKind"], "transport");
        assert_eq!(decoded["size"], 99_999);

        let rebuilt = payload_too_large_from_value(&value).expect("typed error");
        assert!(matches!(
            rebuilt,
            ClientError::PayloadTooLarge {
                observed: Some(99_999),
                limit: 32_768,
                kind: PayloadLimitKind::Transport,
                ..
            }
        ));
    }
}
