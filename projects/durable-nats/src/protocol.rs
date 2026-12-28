use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use validator::Validate;

fn hex_encode_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    format!(
        "{}-{}-{}-{}-{}",
        hex_encode_lower(&b[0..4]),
        hex_encode_lower(&b[4..6]),
        hex_encode_lower(&b[6..8]),
        hex_encode_lower(&b[8..10]),
        hex_encode_lower(&b[10..16]),
    )
}

pub use crate::constants::{
    MAX_TIMESTAMP_MS, MAX_TTL_MS, TAG_BRANCH, TAG_DELAY, TAG_EXTERNAL, TAG_FN_VERSION, TAG_INVOKE,
    TAG_ORIGIN, TAG_PARENT, TAG_PREFIX, TAG_SCHEDULE, TAG_SCOPE, TAG_TARGET, TAG_TIMER, VERSION,
};

/// Converts a millisecond timestamp to a `DateTime<Utc>`, clamping
/// out-of-range values instead of silently substituting wall-clock time.
pub fn timestamp_ms_to_datetime(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms.clamp(0, MAX_TIMESTAMP_MS))
        .expect("clamped timestamp is always representable")
}

/// The JetStream `@at` schedule for a deadline in milliseconds. The schedule
/// has whole-second precision, so it rounds up: firing early would deliver a
/// timeout its handler ignores as not yet due.
pub fn schedule_at(ms: i64) -> String {
    let secs = ms.div_euclid(1000) + i64::from(ms.rem_euclid(1000) > 0);
    let dt = timestamp_ms_to_datetime(secs.saturating_mul(1000));
    format!(
        "@at {}",
        dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

/// Serializes a payload into a boxed `RawValue` for outbox use. Returns
/// `None` (with an error log) instead of panicking on serialization failure.
pub fn to_raw_value(v: &impl Serialize) -> Option<Box<RawValue>> {
    match serde_json::to_string(v) {
        Ok(s) => match RawValue::from_string(s) {
            Ok(raw) => Some(raw),
            Err(e) => {
                tracing::error!(err = %e, "outbox payload is not valid JSON");
                None
            }
        },
        Err(e) => {
            tracing::error!(err = %e, "serialize outbox payload");
            None
        }
    }
}

// ---- Value ----

#[derive(Debug, Clone, Serialize, Default)]
pub struct Value {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::HashMap<String, String>>,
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
            headers: Option<std::collections::HashMap<String, String>>,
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

// ---- Tags ----

#[derive(Debug, Clone, Serialize, Default)]
pub struct Tags(pub std::collections::HashMap<String, String>);

impl std::ops::Deref for Tags {
    type Target = std::collections::HashMap<String, String>;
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
        let inner: std::collections::HashMap<String, String> =
            serde_json::from_value(v).map_err(serde::de::Error::custom)?;
        Ok(Tags(inner))
    }
}

/// True when the tags carry both `workflow:timer` and a non-empty
/// `workflow:target`. A timer is never targeted: this combination is
/// rejected at creation in promise.create, task.create, schedule.create,
/// and the promise.create action of task.fence.
pub fn tags_timer_targeted(tags: &Tags) -> bool {
    let is_timer = tags.get(TAG_TIMER).map(|s| s == "true").unwrap_or(false);
    let has_target = tags.get(TAG_TARGET).map(|s| !s.is_empty()).unwrap_or(false);
    is_timer && has_target
}

// ---- Domain types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Promise {
    pub id: String,
    pub state: String,
    pub param: Value,
    pub value: Value,
    pub tags: std::collections::HashMap<String, String>,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "settledAt", skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    #[serde(rename = "settlementSeq", skip_serializing_if = "Option::is_none")]
    pub settlement_seq: Option<u64>,
}

impl Promise {
    pub fn is_pending(&self) -> bool {
        self.state == "pending"
    }

    pub fn is_settled(&self) -> bool {
        self.state != "pending"
    }

    pub fn has_target(&self) -> bool {
        self.tags
            .get(TAG_TARGET)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    pub fn is_timer(&self) -> bool {
        self.tags
            .get(TAG_TIMER)
            .map(|s| s == "true")
            .unwrap_or(false)
    }
}

/// Maximum length of a retry policy identity.
pub const RETRY_POLICY_ID_MAX_LEN: usize = 256;

/// Upper bound for a worker-requested retry delay.
pub const RETRY_AFTER_MAX_MS: i64 = MAX_TTL_MS;

/// Wire code returned when a retry decision names a different policy than the
/// one retained on the task.
pub const RETRY_POLICY_MISMATCH_CODE: &str = "retry_policy_mismatch";

/// Wire code for a worker declaration that does not serve the function
/// version recorded on a run or child.
pub const VERSION_MISMATCH_CODE: &str = "version_mismatch";

/// Wire code for a `workflow:fn-version` value outside `[A-Za-z0-9_-]{1,64}`.
pub const INVALID_FUNCTION_VERSION_CODE: &str = "invalid_function_version";

pub const SIGNAL_CONFLICT_CODE: &str = "conflict";
pub const SIGNAL_EXPIRED_CODE: &str = "expired";
pub const SIGNAL_WORKFLOW_FINISHED_CODE: &str = "workflow_finished";
pub const SIGNAL_GENERATION_CLOSED_CODE: &str = "generation_closed";
pub const SIGNAL_INBOX_FULL_CODE: &str = "inbox_full";

/// Longest accepted deployment version. The bound keeps a version to one
/// valid NATS subject token.
pub const FUNCTION_VERSION_MAX_LEN: usize = 64;

/// A `workflow:fn-version` value that is not an exact version token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidFunctionVersion {
    pub value: String,
}

impl std::fmt::Display for InvalidFunctionVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "workflow:fn-version must match [A-Za-z0-9_-]{{1,{}}}, got {:?}",
            FUNCTION_VERSION_MAX_LEN, self.value
        )
    }
}

impl std::error::Error for InvalidFunctionVersion {}

/// Versions are opaque, case-sensitive tokens. They are never ordered or
/// parsed as numbers.
pub fn validate_function_version(value: &str) -> Result<(), InvalidFunctionVersion> {
    let valid = !value.is_empty()
        && value.len() <= FUNCTION_VERSION_MAX_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(InvalidFunctionVersion {
            value: value.to_owned(),
        })
    }
}

/// Validates the deployment version tag when a promise is created. A missing
/// tag is legacy and always valid.
pub fn validate_function_version_tag(tags: &Tags) -> Result<(), InvalidFunctionVersion> {
    match tags.get(TAG_FN_VERSION) {
        Some(value) => validate_function_version(value),
        None => Ok(()),
    }
}

/// Why a task is parked. The engine does not know subscriber counts, so the
/// reason says no compatible worker has claimed the dispatch, not that no
/// compatible worker exists.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskParkedReason {
    VersionUnavailable,
}

impl TaskParkedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskParkedReason::VersionUnavailable => "version_unavailable",
        }
    }
}

/// Retained diagnostics for a versioned task that was dispatched and has not
/// been acquired. Present only while the task is pending.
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

/// One `(function, version)` pair a worker serves. A missing version means the
/// legacy function name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
pub struct WorkerFunction {
    #[validate(length(min = 1))]
    pub function: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Stable identity of the retry policy that owns the durable attempt count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RetryPolicyId(String);

impl RetryPolicyId {
    pub fn new(value: impl Into<String>) -> Result<Self, String> {
        let value = value.into();
        if value.is_empty() {
            return Err("retry policy id must not be empty".to_owned());
        }
        if value.len() > RETRY_POLICY_ID_MAX_LEN {
            return Err("retry policy id is too long".to_owned());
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
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Most recent failure classification retained on a task's retry envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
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
    pub fn as_str(self) -> &'static str {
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

/// Optional retry decision carried by a task release. The engine computes the
/// due time from its own clock and owns the attempt count.
#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TaskRetryDecision {
    #[serde(rename = "policyId")]
    pub policy_id: RetryPolicyId,
    #[serde(rename = "failureClass")]
    pub failure_class: RetryFailureClass,
    #[serde(rename = "retryAfter")]
    #[validate(range(min = 0, max = RETRY_AFTER_MAX_MS))]
    pub retry_after: i64,
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    #[serde(rename = "attemptCount", skip_serializing_if = "Option::is_none")]
    pub attempt_count: Option<u64>,
    #[serde(rename = "policyId", skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<RetryPolicyId>,
    #[serde(rename = "failureClass", skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<RetryFailureClass>,
    #[serde(rename = "nextRetryAt", skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked: Option<TaskParking>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub cron: String,
    #[serde(rename = "promiseId")]
    pub promise_id: String,
    #[serde(rename = "promiseTimeout")]
    pub promise_timeout: i64,
    #[serde(rename = "promiseParam")]
    pub promise_param: Value,
    #[serde(rename = "promiseTags")]
    pub promise_tags: std::collections::HashMap<String, String>,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "nextRunAt")]
    pub next_run_at: i64,
    #[serde(rename = "lastRunAt", skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
}

// ---- Request / Response types ----

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestHead {
    // corrId and version default to empty string when absent from an inner-action
    // envelope. The outer dispatch (server.rs::process_message) explicitly rejects
    // top-level requests with empty corr_id or version, so this leniency only affects
    // nested action envelopes (task.create / fulfill / suspend / fence).
    #[serde(rename = "corrId", default)]
    pub corr_id: String,
    #[serde(default)]
    pub version: String,
    #[serde(
        rename = "workflow:origin",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub origin: String,
    #[serde(
        rename = "workflow:debug_time",
        skip_serializing_if = "Option::is_none"
    )]
    pub debug_time: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseHead {
    #[serde(rename = "corrId")]
    pub corr_id: String,
    pub status: i32,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawRequest {
    pub kind: String,
    // `head` defaults to empty/zero values when absent from an inner-action
    // envelope. Top-level RawRequests are validated by server.rs::process_message.
    #[serde(default)]
    pub head: RequestHead,
    pub data: Box<RawValue>,
}

// ---- Promise request data ----

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct PromiseGetData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Deserialize, validator::Validate)]
pub(crate) struct PromiseGetRequest {
    #[serde(flatten)]
    #[validate(nested)]
    pub get: PromiseGetData,
    #[serde(default, rename = "journalLimit")]
    #[validate(range(max = 32))]
    pub journal_limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct PromiseCreateData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[serde(rename = "timeoutAt")]
    #[validate(required, range(min = 0))]
    pub timeout_at: Option<i64>,
    #[serde(default)]
    pub param: Value,
    #[serde(default)]
    #[validate(custom(function = "crate::validate::no_archive_reference"))]
    pub tags: Tags,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct PromiseSettleData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::promise_settle_state")
    )]
    pub state: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct PromiseRegisterCallbackData {
    #[validate(length(min = 1))]
    pub awaiter: String,
    #[validate(length(min = 1))]
    pub awaited: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct PromiseRegisterListenerData {
    #[validate(length(min = 1))]
    pub awaited: String,
    #[validate(length(min = 1))]
    pub address: String,
}

// ---- Task request data ----

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskGetData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskCreateData {
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(range(min = 1, max = 31_536_000_000i64))]
    pub ttl: i64,
    // Raw nested action; parsed separately via decode_task_create
    pub action: Box<RawValue>,
    #[serde(skip)]
    pub parsed_action: Option<PromiseCreateData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskAcquireData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(required, range(min = 0))]
    pub version: Option<i32>,
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(range(min = 1, max = 31_536_000_000i64))]
    pub ttl: i64,
    /// `(function, version)` pairs this worker serves. An absent or empty
    /// declaration cannot acquire a versioned task.
    #[serde(default)]
    #[validate(nested)]
    pub declaration: Vec<WorkerFunction>,
}

/// Worker announce is only a wake signal. The engine does not retain the
/// declaration as a roster.
#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct WorkerAnnounceData {
    #[validate(length(min = 1))]
    pub group: String,
    #[serde(default)]
    #[validate(nested)]
    pub declaration: Vec<WorkerFunction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAnnounceResponseData {
    pub reoffered: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskReleaseData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(required, range(min = 0))]
    pub version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub retry: Option<TaskRetryDecision>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskSuspendData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(required, range(min = 0))]
    pub version: Option<i32>,
    #[validate(length(min = 1))]
    pub actions: Vec<Box<RawValue>>,
    #[serde(skip)]
    pub parsed_actions: Vec<PromiseRegisterCallbackData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskHaltData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskContinueData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskFulfillData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(required, range(min = 0))]
    pub version: Option<i32>,
    pub action: Box<RawValue>,
    #[serde(skip)]
    pub parsed_action: Option<PromiseSettleData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskFenceData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(required, range(min = 0))]
    pub version: Option<i32>,
    pub action: Box<RawValue>,
    #[serde(skip)]
    pub parsed_action_req: Option<Box<RawRequest>>,
    #[serde(skip)]
    pub parsed_create_action: Option<PromiseCreateData>,
    #[serde(skip)]
    pub parsed_settle_action: Option<PromiseSettleData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct HeartbeatItem {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(range(min = 0))]
    pub version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskHeartbeatData {
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(nested)]
    pub tasks: Vec<HeartbeatItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct TaskSearchData {
    #[validate(custom(function = "crate::validate::task_search_state"))]
    pub state: Option<String>,
    #[validate(range(min = 1))]
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSearchResponseData {
    pub tasks: Vec<Task>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct PromiseSearchData {
    #[validate(custom(function = "crate::validate::promise_search_state"))]
    pub state: Option<String>,
    #[serde(default)]
    pub tags: Option<std::collections::HashMap<String, String>>,
    #[validate(range(min = 1))]
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    #[serde(rename = "inventoryToken")]
    pub inventory_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromiseSearchResponseData {
    pub promises: Vec<Promise>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(rename = "inventoryToken")]
    pub inventory_token: String,
    #[serde(rename = "inventoryRevision")]
    pub inventory_revision: u64,
    #[serde(rename = "inventoryCount")]
    pub inventory_count: usize,
    #[serde(rename = "inventoryComplete")]
    pub inventory_complete: bool,
}

// ---- Durable objects ----

pub const MAX_OBJECT_VERSION: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnAction {
    Enqueue,
    Poll,
    Withdraw,
    Acquire,
    Renew,
    Release,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase")]
#[validate(schema(function = "validate_turn"))]
pub struct ObjectTurnData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub name: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub key: String,
    pub action: TurnAction,
    #[validate(range(min = 1000, max = 300000))]
    pub lease_ms: Option<u32>,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub turn_token: Option<String>,
    #[validate(
        length(min = 1, max = 128),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub waiter_id: Option<String>,
}

fn validate_turn(data: &ObjectTurnData) -> Result<(), validator::ValidationError> {
    match (
        data.action,
        data.lease_ms,
        &data.turn_token,
        &data.waiter_id,
    ) {
        (TurnAction::Enqueue | TurnAction::Poll, Some(_), None, Some(_))
        | (TurnAction::Withdraw, None, None, Some(_))
        | (TurnAction::Acquire, Some(_), None, None)
        | (TurnAction::Renew, Some(_), Some(_), None)
        | (TurnAction::Release, None, Some(_), None) => Ok(()),
        _ => Err(validator::ValidationError::new("invalid_object_turn")),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectTurnResponse {
    pub granted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase")]
pub struct ObjectGetData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub name: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub key: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub command_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase")]
#[validate(schema(function = "validate_object_commit"))]
pub struct ObjectCommitData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub name: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub key: String,
    #[validate(range(max = MAX_OBJECT_VERSION))]
    pub expected_version: u64,
    pub state: Value,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub command_id: Option<String>,
    pub fingerprint: Option<String>,
    pub result: Option<Value>,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_token: Option<String>,
}

fn validate_object_commit(data: &ObjectCommitData) -> Result<(), validator::ValidationError> {
    match (&data.command_id, &data.fingerprint) {
        (None, None) if data.result.is_none() => Ok(()),
        (Some(_), Some(hash))
            if hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            Ok(())
        }
        _ => Err(validator::ValidationError::new("invalid_object_command")),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectReceipt {
    pub version: u64,
    pub fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ObjectGetResponse<V = Value, R = ObjectReceipt> {
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<V>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<R>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ObjectCommitResponse<R = ObjectReceipt> {
    pub version: u64,
    pub committed: bool,
    pub duplicate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<R>,
}

// ---- Signal inbox request data ----

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct SignalSendData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub inbox: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub signal: String,
    #[serde(rename = "messageId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub message_id: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(rename = "timeoutAt", default, alias = "deadline")]
    pub timeout_at: Option<i64>,
    #[serde(default)]
    pub generation: Option<u64>,
    #[serde(rename = "inboxCapacity", default)]
    pub inbox_capacity: Option<usize>,
    #[serde(rename = "signalCapacity", default)]
    pub signal_capacity: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct SignalReceiveData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub inbox: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub signal: String,
    #[serde(rename = "taskId", alias = "id", default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub generation: Option<u64>,
    #[serde(default)]
    pub cursor: Option<u64>,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct SignalReceiptData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub inbox: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub signal: String,
    #[serde(rename = "messageId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub message_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct SignalBindData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub inbox: String,
    #[serde(rename = "taskId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub task_id: String,
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct SignalCloseData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub inbox: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalReceipt {
    pub inbox: String,
    pub signal: String,
    #[serde(rename = "messageId")]
    pub message_id: String,
    pub sequence: u64,
    pub state: String,
    #[serde(rename = "payloadHash")]
    pub payload_hash: String,
    #[serde(rename = "timeoutAt", skip_serializing_if = "Option::is_none")]
    pub timeout_at: Option<i64>,
    #[serde(rename = "acceptedAt")]
    pub accepted_at: i64,
    #[serde(rename = "deliveredAt", skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    #[serde(rename = "deliveryCount")]
    pub delivery_count: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SignalDelivery {
    #[serde(flatten)]
    pub receipt: SignalReceipt,
    pub payload: Value,
}

// ---- Cancellation request data ----

/// The only cancellation reason-envelope version this engine writes.
pub const CANCEL_REASON_VERSION: u32 = 1;
pub const CANCEL_ID_MAX_LEN: u64 = 256;
pub const CANCEL_REASON_CODE_MAX_LEN: u64 = 64;
pub const CANCEL_REASON_DETAIL_MAX_LEN: u64 = 1024;
pub const CANCEL_REQUESTER_MAX_LEN: u64 = 256;
pub const CANCEL_EVIDENCE_MAX_LEN: u64 = 2048;

pub const CANCEL_NOT_FOUND_CODE: &str = "not_found";
pub const CANCEL_INTENT_CONFLICT_CODE: &str = "cancel_id_conflict";
pub const CANCEL_UNSUPPORTED_REASON_VERSION_CODE: &str = "unsupported_reason_version";
pub const CANCEL_LEASE_HOLDER_MISMATCH_CODE: &str = "lease_holder_mismatch";
pub const CANCEL_NOT_ACQUIRED_CODE: &str = "not_acquired";
pub const CANCEL_ACK_CONFLICT_CODE: &str = "ack_conflict";
pub const CANCEL_RECONCILE_CONFLICT_CODE: &str = "reconcile_conflict";
pub const CANCEL_PARENT_CANCELED_CODE: &str = "parent_canceled";

/// Whether an effect happened before cancellation. `unknown` requires
/// reconciliation; `completed` means the worker or a reconciler reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectCertainty {
    None,
    Completed,
    Unknown,
}

impl EffectCertainty {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Completed => "completed",
            Self::Unknown => "unknown",
        }
    }
}

/// One bounded cleanup attempt reported by the recorded lease holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupOutcome {
    Completed,
    Failed,
    Skipped,
    TimedOut,
}

impl CleanupOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
        }
    }
}

/// The outcome of checking a provider or other external effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileOutcome {
    NoEffect,
    EffectKept,
    EffectReverted,
}

impl ReconcileOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoEffect => "no_effect",
            Self::EffectKept => "effect_kept",
            Self::EffectReverted => "effect_reverted",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelReasonInput {
    pub version: u32,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_reason_code_max_bytes")
    )]
    pub code: String,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_reason_detail_max_bytes")
    )]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelRequestData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[serde(rename = "cancelId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_id_max_bytes")
    )]
    pub cancel_id: String,
    #[validate(nested)]
    pub reason: CancelReasonInput,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_requester_max_bytes")
    )]
    pub requester: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelGetData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelEffectInput {
    pub certainty: EffectCertainty,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_evidence_max_bytes")
    )]
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelCleanupInput {
    pub outcome: CleanupOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelAckData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(range(min = 0))]
    pub version: i32,
    #[validate(nested)]
    pub effect: CancelEffectInput,
    #[validate(nested)]
    pub cleanup: CancelCleanupInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CancelReconcileData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    pub outcome: ReconcileOutcome,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_evidence_max_bytes")
    )]
    pub evidence: String,
}

// ---- Compensation request data ----

pub const COMPENSATION_RECORD_VERSION: u32 = 1;
pub const COMPENSATION_ACTION_ID_MAX_LEN: u64 = 256;
pub const COMPENSATION_TARGET_CHILD_ID_MAX_LEN: u64 = 512;
pub const COMPENSATION_GROUP_MAX_LEN: u64 = 128;
pub const COMPENSATION_WAIT_ID_MAX_LEN: u64 = 512;
pub const COMPENSATION_REASON_MAX_LEN: u64 = 1024;
pub const COMPENSATION_RESOLUTION_MAX_LEN: u64 = 64;
pub const COMPENSATION_MAX_ACTIONS: usize = 256;
pub const COMPENSATION_MAX_ALLOWED_RESOLUTIONS: usize = 16;

pub const COMPENSATION_NOT_FOUND_CODE: &str = "not_found";
pub const COMPENSATION_UNSUPPORTED_VERSION_CODE: &str = "unsupported_compensation_version";
pub const COMPENSATION_PLAN_CONFLICT_CODE: &str = "compensation_plan_conflict";
pub const COMPENSATION_INVALID_PLAN_CODE: &str = "invalid_compensation_plan";
pub const COMPENSATION_ACTION_CONFLICT_CODE: &str = "compensation_action_outcome_conflict";
pub const COMPENSATION_ACTION_NOT_FOUND_CODE: &str = "compensation_action_not_found";
pub const COMPENSATION_OPEN_CODE: &str = "compensation_open";
pub const COMPENSATION_CLOSED_CODE: &str = "compensation_closed";
pub const COMPENSATION_INTERVENTION_CONFLICT_CODE: &str = "intervention_conflict";
pub const COMPENSATION_RESOLUTION_CONFLICT_CODE: &str = "resolution_conflict";
pub const COMPENSATION_INVALID_RESOLUTION_CODE: &str = "invalid_resolution";
pub const COMPENSATION_RUN_NOT_PENDING_CODE: &str = "run_not_pending";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompensationActionOutcome {
    Completed,
    Failed,
    Unknown,
}

impl CompensationActionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Validate)]
pub struct CompensationFailureInput {
    #[serde(rename = "childId", default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_child_id_max_bytes")
    )]
    pub child_id: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CompensationActionInput {
    #[serde(rename = "actionId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_action_id_max_bytes")
    )]
    pub action_id: String,
    #[serde(rename = "targetChildId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_target_child_id_max_bytes")
    )]
    pub target_child_id: String,
    #[serde(default)]
    pub order: Option<u32>,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_group_max_bytes")
    )]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CompensationBeginData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(range(min = 0))]
    pub version: i32,
    #[serde(rename = "recordVersion")]
    pub record_version: u32,
    #[serde(rename = "originalFailure")]
    #[validate(nested)]
    pub original_failure: CompensationFailureInput,
    #[validate(length(max = 256), nested)]
    pub actions: Vec<CompensationActionInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CompensationReportActionData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(range(min = 0))]
    pub version: i32,
    #[serde(rename = "actionId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_action_id_max_bytes")
    )]
    pub action_id: String,
    #[serde(default)]
    pub outcome: Option<CompensationActionOutcome>,
    #[serde(default)]
    #[validate(nested)]
    pub failure: CompensationFailureInput,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_evidence_max_bytes")
    )]
    pub evidence: String,
    #[serde(rename = "externalWaitId", default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_wait_id_max_bytes")
    )]
    pub external_wait_id: String,
    #[serde(rename = "waitReason", default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_reason_max_bytes")
    )]
    pub wait_reason: String,
    #[serde(rename = "allowedResolutions", default)]
    #[validate(custom(function = "crate::validate::compensation_optional_allowed_resolutions"))]
    pub allowed_resolutions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CompensationOpenInterventionData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[validate(length(min = 1))]
    pub pid: String,
    #[validate(range(min = 0))]
    pub version: i32,
    #[serde(rename = "actionId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_action_id_max_bytes")
    )]
    pub action_id: String,
    #[serde(default)]
    #[validate(nested)]
    pub failure: CompensationFailureInput,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_evidence_max_bytes")
    )]
    pub evidence: String,
    #[serde(rename = "allowedResolutions")]
    #[validate(custom(function = "crate::validate::compensation_allowed_resolutions"))]
    pub allowed_resolutions: Vec<String>,
    #[serde(rename = "externalWaitId", default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_wait_id_max_bytes")
    )]
    pub external_wait_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CompensationResolveData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
    #[serde(rename = "actionId")]
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_action_id_max_bytes")
    )]
    pub action_id: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::compensation_resolution_max_bytes")
    )]
    pub resolution: String,
    #[serde(default)]
    #[validate(
        custom(function = "crate::validate::no_null_bytes_str"),
        custom(function = "crate::validate::cancel_evidence_max_bytes")
    )]
    pub evidence: String,
    #[serde(rename = "actionOutcome", default)]
    pub action_outcome: Option<CompensationActionOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CompensationGetData {
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::no_null_bytes_str")
    )]
    pub id: String,
}

// ---- Schedule request data ----

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ScheduleGetData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ScheduleCreateData {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(
        length(min = 1),
        custom(function = "crate::validate::validate_cron_fields")
    )]
    pub cron: String,
    #[serde(rename = "promiseId")]
    #[validate(length(min = 1))]
    pub promise_id: String,
    #[serde(rename = "promiseTimeout")]
    #[validate(required, range(min = 0))]
    pub promise_timeout: Option<i64>,
    #[serde(rename = "promiseParam", default)]
    pub promise_param: Value,
    #[serde(rename = "promiseTags", default)]
    #[validate(custom(function = "crate::validate::no_archive_reference"))]
    pub promise_tags: Tags,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ScheduleDeleteData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ScheduleSearchData {
    #[validate(range(min = 1))]
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleSearchResponseData {
    pub schedules: Vec<Schedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

// ---- Debug types ----

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct DebugTickData {
    #[validate(range(min = 0))]
    pub time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugTickAction {
    pub kind: String,
    pub data: Box<RawValue>,
}

// ---- Execute/Unblock message types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsgTaskRef {
    pub id: String,
    pub version: i32,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub origin: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsgData {
    pub task: ExecuteMsgTaskRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsgHead {
    #[serde(
        rename = "serverUrl",
        skip_serializing_if = "String::is_empty",
        default
    )]
    pub server_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteMsg {
    pub kind: String,
    pub head: ExecuteMsgHead,
    pub data: ExecuteMsgData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnblockMsgData {
    pub promise: Option<Promise>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnblockMsgHead {
    #[serde(rename = "serverUrl", skip_serializing_if = "String::is_empty")]
    pub server_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnblockMsg {
    pub kind: String,
    pub head: UnblockMsgHead,
    pub data: UnblockMsgData,
}

// ---- Outbox types ----

fn is_false(b: &bool) -> bool {
    !b
}

/// Exclusive right of one request to publish an outbox entry until `until`
/// (epoch milliseconds). Stamped under the state's CAS, so of several servers
/// that load the same entry only the one whose save lands may send it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxLease {
    pub owner: u64,
    pub until: i64,
}

impl OutboxLease {
    pub fn is_live(&self, now: i64) -> bool {
        self.until > now
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutgoingMessage {
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub key: String,
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::HashMap<String, String>>,
    pub message: Box<RawValue>,
    #[serde(skip_serializing_if = "is_false", default)]
    pub confirm: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lease: Option<OutboxLease>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutgoingTimeout {
    #[serde(default, skip_serializing_if = "TimeoutSource::is_request")]
    pub source: TimeoutSource,
    pub op: String,
    pub subject: String,
    #[serde(
        rename = "scheduleAt",
        skip_serializing_if = "String::is_empty",
        default
    )]
    pub schedule_at: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lease: Option<OutboxLease>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutSource {
    #[default]
    Request,
    Migration,
}

impl TimeoutSource {
    fn is_request(&self) -> bool {
        *self == Self::Request
    }
}

// ---- Timeout request data (broker-scheduled) ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromiseTimeoutData {
    pub id: String,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskTimeoutData {
    pub id: String,
    pub version: i32,
    #[serde(rename = "type")]
    pub timeout_type: i32,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleTimeoutData {
    pub id: String,
    pub token: String,
}

pub use crate::constants::{
    SEARCH_LIMIT_DEFAULT, SEARCH_LIMIT_MAX, TASK_RETRY_TTL, TASK_TIMEOUT_TYPE_LEASE,
    TASK_TIMEOUT_TYPE_RETRY,
};

// ---- Response builder ----

pub fn response(kind: &str, corr_id: &str, status: i32, data: impl Serialize) -> Vec<u8> {
    #[derive(Serialize)]
    struct Envelope<'a, D: Serialize> {
        kind: &'a str,
        head: ResponseHead,
        data: D,
    }
    let env = Envelope {
        kind,
        head: ResponseHead {
            corr_id: corr_id.to_owned(),
            status,
            version: VERSION.to_owned(),
        },
        data,
    };
    serde_json::to_vec(&env).unwrap_or_else(|e| {
        tracing::error!(err = %e, kind, "serialize response envelope");
        format!(
            r#"{{"kind":"","head":{{"corrId":"","status":500,"version":"{}"}},"data":"response serialization failure"}}"#,
            VERSION
        )
        .into_bytes()
    })
}

pub fn invalid_function_version_response(
    kind: &str,
    corr_id: &str,
    error: &InvalidFunctionVersion,
) -> Vec<u8> {
    response(
        kind,
        corr_id,
        400,
        serde_json::json!({
            "code": INVALID_FUNCTION_VERSION_CODE,
            "message": error.to_string(),
            "version": error.value,
        }),
    )
}
