//! Wire types shared between SDK and server.
//!
//! These types are copied from `durable-nats`'s `src/protocol.rs` so the SDK
//! remains a standalone crate with no dependency on the server library.
//! The wire format MUST remain byte-for-byte compatible with the server.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

/// Protocol version sent in every request envelope.
pub const VERSION: &str = "2026-04-01";

/// Maximum length of a retry policy identity, in UTF-8 bytes.
pub const RETRY_POLICY_ID_MAX_BYTES: usize = 256;

/// Upper bound for a worker-requested retry delay.
pub const RETRY_AFTER_MAX_MS: i64 = 31_536_000_000;

/// Wire code returned when a retry decision names a different policy than the
/// one retained on the task.
pub const RETRY_POLICY_MISMATCH_CODE: &str = "retry_policy_mismatch";

/// Wire reason and code returned when a worker declaration does not cover
/// the function version recorded on a task.
pub const VERSION_MISMATCH_CODE: &str = "version_mismatch";

/// Longest accepted deployment version. The bound keeps a version to one
/// valid NATS subject token.
pub const FUNCTION_VERSION_MAX_LEN: usize = 64;

/// Promise tag carrying the deployment version of a function invocation.
pub const FUNCTION_VERSION_TAG: &str = "workflow:fn-version";

/// Maximum number of (function, version) pairs one worker declaration may
/// carry. The engine retains no worker roster, so the bound is per request.
pub const MAX_WORKER_DECLARATION_PAIRS: usize = 256;

/// Versions are opaque, case-sensitive tokens. They are never ordered or
/// parsed as numbers.
pub fn validate_function_version(value: &str) -> std::result::Result<(), String> {
    let valid = !value.is_empty()
        && value.len() <= FUNCTION_VERSION_MAX_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "function version must match [A-Za-z0-9_-]{{1,{FUNCTION_VERSION_MAX_LEN}}}, got {value:?}"
        ))
    }
}

pub(crate) fn validate_declaration(
    declaration: &[WorkerFunction],
) -> std::result::Result<(), String> {
    if declaration.len() > MAX_WORKER_DECLARATION_PAIRS {
        return Err(format!(
            "worker declaration exceeds {MAX_WORKER_DECLARATION_PAIRS} pairs"
        ));
    }
    Ok(())
}

pub(crate) fn validate_worker_declaration(
    declaration: &[WorkerFunction],
) -> std::result::Result<(), String> {
    validate_declaration(declaration)?;
    for pair in declaration {
        if pair.function.is_empty() {
            return Err("worker declaration function must not be empty".to_owned());
        }
        if let Some(version) = pair.version.as_deref() {
            validate_function_version(version)?;
        }
    }
    Ok(())
}

// ─── corr_id ──────────────────────────────────────────────────────────────────

/// Generate a UUID-style correlation ID using 16 random bytes.
/// Format: `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (lower-hex groups).
pub fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    format!(
        "{}-{}-{}-{}-{}",
        hex(&b[0..4]),
        hex(&b[4..6]),
        hex(&b[6..8]),
        hex(&b[8..10]),
        hex(&b[10..16]),
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

// ─── Value ────────────────────────────────────────────────────────────────────

/// The data carrier used in promises, params, and results.
///
/// `data` is a URL-safe-no-pad base64 encoded JSON string of the actual payload.
/// Both fields are optional on the wire; absent fields are treated as null/empty.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Value {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        if v.is_null() {
            return Err(serde::de::Error::custom("value cannot be null"));
        }
        #[derive(Deserialize)]
        struct Inner {
            #[serde(default)]
            headers: Option<HashMap<String, String>>,
            #[serde(default)]
            data: Option<String>,
        }
        let inner: Inner = serde_json::from_value(v).map_err(serde::de::Error::custom)?;
        Ok(Value {
            headers: inner.headers,
            data: inner.data,
        })
    }
}

// ─── Tags ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Default)]
pub struct Tags(pub HashMap<String, String>);

impl std::ops::Deref for Tags {
    type Target = HashMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Tags {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<'de> Deserialize<'de> for Tags {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        if v.is_null() {
            return Err(serde::de::Error::custom("tags cannot be null"));
        }
        let inner: HashMap<String, String> =
            serde_json::from_value(v).map_err(serde::de::Error::custom)?;
        Ok(Tags(inner))
    }
}

// ─── Domain types ─────────────────────────────────────────────────────────────

/// A durable promise record returned by the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DurablePromise {
    pub id: String,
    pub state: String,
    pub param: Value,
    pub value: Value,
    pub tags: HashMap<String, String>,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "settledAt", skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    /// Per-origin settlement order. Absent while the promise is pending and
    /// on records settled before the engine assigned sequences.
    #[serde(rename = "settlementSeq", skip_serializing_if = "Option::is_none")]
    pub settlement_seq: Option<u64>,
}

impl DurablePromise {
    pub fn is_pending(&self) -> bool {
        self.state == "pending"
    }

    pub fn is_settled(&self) -> bool {
        self.state != "pending"
    }

    pub fn is_resolved(&self) -> bool {
        self.state == "resolved"
    }

    pub fn is_rejected(&self) -> bool {
        self.state == "rejected" || self.state == "rejected_canceled"
    }
}

/// A durable task record returned by the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub state: String,
    pub version: i32,
    pub resumes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<String>,
    /// Engine acquisition count. Absent until the task is first acquired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    /// Application failures charged to the retained retry policy.
    #[serde(rename = "attemptCount", skip_serializing_if = "Option::is_none")]
    pub attempt_count: Option<u64>,
    /// Stable identity of the retry policy that owns `attempt_count`.
    #[serde(rename = "policyId", skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<RetryPolicyId>,
    /// Most recent classified application failure.
    #[serde(rename = "failureClass", skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<RetryFailureClass>,
    /// Engine-authoritative earliest retry time.
    #[serde(rename = "nextRetryAt", skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<i64>,
    /// Dispatch diagnostics for a versioned task that no compatible worker
    /// has claimed yet. Absent and null both mean "not parked".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked: Option<TaskParking>,
}

/// Why a task is parked. The engine has no subscriber counts, so this does
/// not claim that compatible capacity is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskParkedReason {
    VersionUnavailable,
}

/// Retained diagnostics for a versioned task that was dispatched and has not
/// been acquired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskParking {
    pub reason: TaskParkedReason,
    pub function: String,
    pub version: String,
    pub subject: String,
    pub dispatch_count: u64,
    pub last_dispatch_at: i64,
}

/// One (function, version) pair a worker serves. A missing version means the
/// legacy function name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerFunction {
    pub function: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl<'de> Deserialize<'de> for WorkerFunction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            function: String,
            #[serde(default)]
            version: Option<String>,
        }

        let raw = Raw::deserialize(deserializer)?;
        if raw.function.is_empty() {
            return Err(serde::de::Error::custom(
                "worker declaration function must not be empty",
            ));
        }
        if let Some(version) = raw.version.as_deref() {
            validate_function_version(version).map_err(serde::de::Error::custom)?;
        }
        Ok(Self {
            function: raw.function,
            version: raw.version,
        })
    }
}

/// Stable identity of the retry policy that owns a run-wide attempt count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RetryPolicyId(String);

impl RetryPolicyId {
    pub fn new(value: impl Into<String>) -> std::result::Result<Self, String> {
        let value = value.into();
        if value.is_empty() {
            return Err("retry policy id must not be empty".to_owned());
        }
        if value.len() > RETRY_POLICY_ID_MAX_BYTES {
            return Err(format!(
                "retry policy id must be at most {RETRY_POLICY_ID_MAX_BYTES} bytes"
            ));
        }
        if value.contains('\0') {
            return Err("retry policy id must not contain null bytes".to_owned());
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RetryPolicyId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RetryPolicyId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Failure classification carried by a retry decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryFailureClass {
    Business,
    Infrastructure,
    LeaseLoss,
    Cancellation,
    Timeout,
    UnknownProviderOutcome,
}

impl RetryFailureClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Business => "business",
            Self::Infrastructure => "infrastructure",
            Self::LeaseLoss => "lease_loss",
            Self::Cancellation => "cancellation",
            Self::Timeout => "timeout",
            Self::UnknownProviderOutcome => "unknown_provider_outcome",
        }
    }
}

/// A retry decision committed atomically with `task.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskRetryDecision {
    #[serde(rename = "policyId")]
    pub policy_id: RetryPolicyId,
    #[serde(rename = "failureClass")]
    pub failure_class: RetryFailureClass,
    #[serde(rename = "retryAfter")]
    pub retry_after: i64,
}

impl TaskRetryDecision {
    pub fn new(
        policy_id: RetryPolicyId,
        failure_class: RetryFailureClass,
        retry_after: i64,
    ) -> std::result::Result<Self, String> {
        if !(0..=RETRY_AFTER_MAX_MS).contains(&retry_after) {
            return Err(format!(
                "retryAfter must be between 0 and {RETRY_AFTER_MAX_MS} milliseconds"
            ));
        }
        Ok(Self {
            policy_id,
            failure_class,
            retry_after,
        })
    }
}

impl<'de> Deserialize<'de> for TaskRetryDecision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "policyId")]
            policy_id: RetryPolicyId,
            #[serde(rename = "failureClass")]
            failure_class: RetryFailureClass,
            #[serde(rename = "retryAfter")]
            retry_after: i64,
        }

        let raw = Raw::deserialize(deserializer)?;
        Self::new(raw.policy_id, raw.failure_class, raw.retry_after)
            .map_err(serde::de::Error::custom)
    }
}

// ─── Envelope / Head ──────────────────────────────────────────────────────────

/// Request envelope head sent by the SDK to the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestHead {
    #[serde(rename = "corrId")]
    pub corr_id: String,
    pub version: String,
    #[serde(
        rename = "workflow:origin",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub origin: String,
}

/// Response envelope head returned by the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseHead {
    #[serde(rename = "corrId")]
    pub corr_id: String,
    pub status: i32,
    pub version: String,
}

/// A request envelope as sent to the server.
#[derive(Debug, Clone, Serialize)]
pub struct RequestEnvelope<D: Serialize> {
    pub kind: String,
    pub head: RequestHead,
    pub data: D,
}

/// A response envelope as received from the server (data is raw JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub kind: String,
    pub head: ResponseHead,
    pub data: serde_json::Value,
}

// ─── Request data shapes ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct PromiseGetData {
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromiseSearchData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub tags: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(rename = "inventoryToken", skip_serializing_if = "Option::is_none")]
    pub inventory_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromiseCreateData {
    pub id: String,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
    #[serde(default)]
    pub param: Value,
    #[serde(default)]
    pub tags: Tags,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromiseSettleData {
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskAcquireData {
    pub id: String,
    pub version: i32,
    pub pid: String,
    pub ttl: i64,
    /// Function versions this worker serves. An absent or empty declaration
    /// cannot acquire a versioned task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declaration: Vec<WorkerFunction>,
}

impl<'de> Deserialize<'de> for TaskAcquireData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            id: String,
            version: i32,
            pid: String,
            ttl: i64,
            #[serde(default)]
            declaration: Vec<WorkerFunction>,
        }

        let raw = Raw::deserialize(deserializer)?;
        validate_declaration(&raw.declaration).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: raw.id,
            version: raw.version,
            pid: raw.pid,
            ttl: raw.ttl,
            declaration: raw.declaration,
        })
    }
}

/// A worker wake signal. The engine retains no roster from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerAnnounceData {
    pub group: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declaration: Vec<WorkerFunction>,
}

impl<'de> Deserialize<'de> for WorkerAnnounceData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            group: String,
            #[serde(default)]
            declaration: Vec<WorkerFunction>,
        }

        let raw = Raw::deserialize(deserializer)?;
        if raw.group.is_empty() {
            return Err(serde::de::Error::custom(
                "worker announce group must not be empty",
            ));
        }
        validate_declaration(&raw.declaration).map_err(serde::de::Error::custom)?;
        Ok(Self {
            group: raw.group,
            declaration: raw.declaration,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskFulfillData<'a> {
    pub id: &'a str,
    pub version: i32,
    pub action: SubEnvelope<'a, PromiseSettleData>,
}

/// A sub-envelope wrapping an action within a parent request (e.g. task.fulfill).
#[derive(Debug, Clone, Serialize)]
pub struct SubEnvelope<'a, D: Serialize> {
    pub kind: &'a str,
    pub head: RequestHead,
    pub data: D,
}

// ─── Additional task request shapes ──────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskReleaseData {
    pub id: String,
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<TaskRetryDecision>,
}

/// A single callback registration action embedded inside a `task.suspend` request.
#[derive(Debug, Clone, Serialize)]
pub struct RegisterCallbackAction<'a> {
    pub kind: &'a str,
    pub head: RequestHead,
    pub data: PromiseRegisterCallbackData,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromiseRegisterCallbackData {
    pub awaiter: String,
    pub awaited: String,
}

/// `task.suspend` - suspend the current task waiting for one or more child promises.
///
/// `actions` is a list of serialized `promise.register_callback` sub-envelopes.
#[derive(Debug, Clone, Serialize)]
pub struct TaskSuspendData<'a> {
    pub id: &'a str,
    pub version: i32,
    pub actions: Vec<serde_json::Value>,
}

/// A single heartbeat entry.
#[derive(Debug, Clone, Serialize)]
pub struct HeartbeatItem {
    pub id: String,
    pub version: i32,
}

/// `task.heartbeat` - renew leases for multiple in-flight tasks at once.
#[derive(Debug, Clone, Serialize)]
pub struct TaskHeartbeatData {
    pub pid: String,
    pub tasks: Vec<HeartbeatItem>,
}

/// `promise.register_listener` - register a NATS subject to receive an
/// `unblock` push when the promise settles.
#[derive(Debug, Clone, Serialize)]
pub struct PromiseRegisterListenerData {
    pub awaited: String,
    pub address: String,
}

// ─── Execute / Unblock message types (inbound from server) ────────────────────

/// Reference to a task within an execute message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsgTaskRef {
    pub id: String,
    pub version: i32,
}

/// Data payload of an execute message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsgData {
    pub task: ExecuteMsgTaskRef,
}

/// Execute message sent by the server to a worker.
///
/// Wire format: `{ kind: "execute", head: { serverUrl }, data: { task: { id, version } } }`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsg {
    pub kind: String,
    pub data: ExecuteMsgData,
}

/// Inbound `unblock` message pushed to a registered listener subject.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnblockMsgData {
    pub promise: Option<DurablePromise>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnblockMsg {
    pub kind: String,
    pub data: UnblockMsgData,
}
