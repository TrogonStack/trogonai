//! Durable run cancellation.
//!
//! Cancellation records are engine-owned facts. The caller can request one,
//! read it back, and reconcile its external effect; the worker that held the
//! lease reports what its in-flight work did before acknowledging it.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures::FutureExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex};

use crate::error::{malformed_reply, ClientError, Result};
use crate::network::Transport;
use crate::wire::DurablePromise;

/// Engine capability that advertises durable run cancellation.
pub const RUN_CANCELLATION_CAPABILITY: &str = "run.cancellation.v1";

/// Default upper bound for one cleanup hook.
pub const DEFAULT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

const CANCEL_REQUEST_ATTEMPTS: u32 = 5;
const ACK_ATTEMPTS: u32 = 8;
const UNKNOWN_EFFECT_EVIDENCE: &str = "worker could not determine the external effect";

/// The terminal winner recorded for a cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationWinner {
    Canceled,
    CompletedBeforeCancel,
}

impl CancellationWinner {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Canceled => "canceled",
            Self::CompletedBeforeCancel => "completed_before_cancel",
        }
    }
}

/// Observable progress of a cancellation, separate from its promise state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationStage {
    Accepted,
    WorkerObserved,
    Acknowledged,
    Reconciled,
}

impl CancellationStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::WorkerObserved => "worker_observed",
            Self::Acknowledged => "acknowledged",
            Self::Reconciled => "reconciled",
        }
    }
}

/// What is known about an external effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectCertainty {
    None,
    Completed,
    Unknown,
}

impl EffectCertainty {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Completed => "completed",
            Self::Unknown => "unknown",
        }
    }
}

/// What the worker's cleanup hook did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupOutcome {
    Completed,
    Failed,
    Skipped,
    TimedOut,
}

impl CleanupOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Caller-recorded resolution of the external effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileOutcome {
    NoEffect,
    EffectKept,
    EffectReverted,
}

impl ReconcileOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoEffect => "no_effect",
            Self::EffectKept => "effect_kept",
            Self::EffectReverted => "effect_reverted",
        }
    }
}

/// Effect evidence supplied by a cleanup hook or reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelEffect {
    pub certainty: EffectCertainty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

impl CancelEffect {
    pub fn new(certainty: EffectCertainty, evidence: impl Into<String>) -> Self {
        Self {
            certainty,
            evidence: Some(evidence.into()),
        }
    }

    pub fn without_evidence(certainty: EffectCertainty) -> Self {
        Self {
            certainty,
            evidence: None,
        }
    }
}

/// Worker cleanup outcome carried by an acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelCleanup {
    pub outcome: CleanupOutcome,
}

/// Reason envelope stored with a cancellation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelReason {
    pub version: u32,
    pub code: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    #[serde(default)]
    pub requester_authenticated: bool,
    #[serde(default)]
    pub requested_at: i64,
}

/// Lease that owned the run when cancellation committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelLease {
    pub pid: String,
    pub version: i32,
}

/// Worker acknowledgement retained on the cancellation record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelWorkerAck {
    pub pid: String,
    pub version: i32,
    pub effect: CancelEffect,
    pub cleanup: CancelCleanup,
    #[serde(default)]
    pub acknowledged_at: i64,
}

/// Bounded summary of a normal child.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelChildSummary {
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub canceled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

/// Bounded summary of a detached child.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelDetachedSummary {
    pub id: String,
    pub state: String,
}

/// Caller reconciliation retained on the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelReconciliation {
    pub outcome: ReconcileOutcome,
    pub evidence: String,
    #[serde(default)]
    pub reconciled_at: i64,
}

/// The durable cancellation record for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancellationRecord {
    pub id: String,
    pub cancel_id: String,
    pub root_id: String,
    pub root_cancel_id: String,
    pub stage: CancellationStage,
    pub winner: CancellationWinner,
    pub reason: CancelReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<CancelLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<CancelWorkerAck>,
    pub effect: CancelEffect,
    #[serde(default)]
    pub children: Vec<CancelChildSummary>,
    #[serde(default)]
    pub detached: Vec<CancelDetachedSummary>,
    #[serde(default)]
    pub children_truncated: bool,
    #[serde(default)]
    pub detached_truncated: bool,
    #[serde(default)]
    pub accepted_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_observed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation: Option<CancelReconciliation>,
    pub root_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    #[serde(default)]
    pub intent_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconcile_digest: Option<String>,
}

/// Heartbeat item that tells a lease holder its run was canceled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancellationNotice {
    pub id: String,
    pub cancel_id: String,
    pub stage: CancellationStage,
    pub reason: CancelReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<CancelLease>,
    pub effect: CancelEffect,
    #[serde(default)]
    pub accepted_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_observed_at: Option<i64>,
}

/// Parameters for [`CancellationClient::cancel`].
#[derive(Debug, Clone)]
pub struct CancelOptions {
    code: String,
    detail: String,
    requester: Option<String>,
    cancel_id: Option<String>,
}

impl CancelOptions {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: String::new(),
            requester: None,
            cancel_id: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn requester(mut self, requester: impl Into<String>) -> Self {
        self.requester = Some(requester.into());
        self
    }

    /// Reuse a caller-chosen cancellation identity. When omitted, one is
    /// generated for the call and reused by every retry of that call.
    pub fn cancel_id(mut self, cancel_id: impl Into<String>) -> Self {
        self.cancel_id = Some(cancel_id.into());
        self
    }
}

/// Alias that names the run-oriented use of [`CancelOptions`].
pub type CancelRunOptions = CancelOptions;

/// Result of a successful cancel request.
#[derive(Debug, Clone)]
pub struct CancelRequestResult {
    pub cancellation: CancellationRecord,
    pub promise: DurablePromise,
    pub created: bool,
}

/// Result of a cancellation read or reconciliation.
#[derive(Debug, Clone)]
pub struct CancellationStatus {
    pub cancellation: CancellationRecord,
    pub promise: DurablePromise,
}

/// Parameters for [`CancellationClient::reconcile`].
#[derive(Debug, Clone)]
pub struct ReconcileOptions {
    outcome: ReconcileOutcome,
    evidence: String,
}

impl ReconcileOptions {
    pub fn new(outcome: ReconcileOutcome, evidence: impl Into<String>) -> Self {
        Self {
            outcome,
            evidence: evidence.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelReasonInput<'a> {
    version: u32,
    code: &'a str,
    detail: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelRequestData<'a> {
    id: &'a str,
    cancel_id: &'a str,
    reason: CancelReasonInput<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requester: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
struct CancelGetData<'a> {
    id: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelAckData<'a> {
    id: &'a str,
    pid: &'a str,
    version: i32,
    effect: &'a CancelEffect,
    cleanup: CancelCleanup,
}

#[derive(Debug, Clone, Serialize)]
struct CancelReconcileData<'a> {
    id: &'a str,
    outcome: ReconcileOutcome,
    evidence: &'a str,
}

/// Client operations for durable run cancellation.
#[derive(Clone)]
pub struct CancellationClient {
    transport: Arc<Transport>,
}

impl CancellationClient {
    pub fn new(transport: Arc<Transport>) -> Self {
        Self { transport }
    }

    /// Cancel a run. A caller-supplied or generated `cancelId` is retained
    /// across every retry of this call.
    pub async fn cancel(
        &self,
        run_id: &str,
        options: CancelOptions,
    ) -> Result<CancelRequestResult> {
        let generated;
        let cancel_id = match options.cancel_id.as_deref() {
            Some(cancel_id) => cancel_id,
            None => {
                generated = crate::wire::new_corr_id();
                &generated
            }
        };
        let data = CancelRequestData {
            id: run_id,
            cancel_id,
            reason: CancelReasonInput {
                version: 1,
                code: &options.code,
                detail: &options.detail,
            },
            requester: options.requester.as_deref(),
        };
        let response = match send_idempotent(&self.transport, "cancel.request", &data).await {
            Ok(response) => response,
            Err(error) => return Err(self.with_retained_record(error).await),
        };
        Ok(CancelRequestResult {
            cancellation: extract_cancellation(&response.data)?,
            promise: extract_promise(&response.data)?,
            created: response
                .data
                .get("created")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        })
    }

    /// Read the cancellation record and current root promise for `run_id`.
    pub async fn get(&self, run_id: &str) -> Result<CancellationStatus> {
        let response =
            send_idempotent(&self.transport, "cancel.get", &CancelGetData { id: run_id }).await?;
        Ok(CancellationStatus {
            cancellation: extract_cancellation(&response.data)?,
            promise: extract_promise(&response.data)?,
        })
    }

    /// Record the external effect after a cancellation.
    pub async fn reconcile(
        &self,
        run_id: &str,
        options: ReconcileOptions,
    ) -> Result<CancellationStatus> {
        let data = CancelReconcileData {
            id: run_id,
            outcome: options.outcome,
            evidence: &options.evidence,
        };
        let response = match send_idempotent(&self.transport, "cancel.reconcile", &data).await {
            Ok(response) => response,
            Err(error) => return Err(self.with_retained_record(error).await),
        };
        Ok(CancellationStatus {
            cancellation: extract_cancellation(&response.data)?,
            promise: extract_promise(&response.data)?,
        })
    }

    pub(crate) async fn ack(
        &self,
        run_id: &str,
        pid: &str,
        version: i32,
        effect: &CancelEffect,
        cleanup: CancelCleanup,
    ) -> Result<CancellationStatus> {
        let data = CancelAckData {
            id: run_id,
            pid,
            version,
            effect,
            cleanup,
        };
        let response = match self.transport.send("cancel.ack", &data).await {
            Ok(response) => response,
            Err(error) => return Err(self.with_retained_record(error).await),
        };
        Ok(CancellationStatus {
            cancellation: extract_cancellation(&response.data)?,
            promise: extract_promise(&response.data)?,
        })
    }
}

impl CancellationClient {
    async fn with_retained_record(&self, error: ClientError) -> ClientError {
        match error {
            ClientError::CancelIdConflict {
                id,
                cancel_id,
                record: None,
            } => {
                let fallback = ClientError::CancelIdConflict {
                    id: id.clone(),
                    cancel_id: cancel_id.clone(),
                    record: None,
                };
                match self.get(&id).await {
                    Ok(status) => ClientError::CancelIdConflict {
                        id,
                        cancel_id,
                        record: Some(Box::new(status.cancellation)),
                    },
                    Err(_) => fallback,
                }
            }
            ClientError::LeaseHolderMismatch {
                id,
                pid,
                version,
                record: None,
            } => {
                let fallback = ClientError::LeaseHolderMismatch {
                    id: id.clone(),
                    pid: pid.clone(),
                    version,
                    record: None,
                };
                match self.get(&id).await {
                    Ok(status) => ClientError::LeaseHolderMismatch {
                        id,
                        pid,
                        version,
                        record: Some(Box::new(status.cancellation)),
                    },
                    Err(_) => fallback,
                }
            }
            ClientError::AckConflict { id, record: None } => {
                let fallback = ClientError::AckConflict {
                    id: id.clone(),
                    record: None,
                };
                match self.get(&id).await {
                    Ok(status) => ClientError::AckConflict {
                        id,
                        record: Some(Box::new(status.cancellation)),
                    },
                    Err(_) => fallback,
                }
            }
            ClientError::ReconcileConflict { id, record: None } => {
                let fallback = ClientError::ReconcileConflict {
                    id: id.clone(),
                    record: None,
                };
                match self.get(&id).await {
                    Ok(status) => ClientError::ReconcileConflict {
                        id,
                        record: Some(Box::new(status.cancellation)),
                    },
                    Err(_) => fallback,
                }
            }
            other => other,
        }
    }
}

async fn send_idempotent<D: Serialize>(
    transport: &Transport,
    kind: &str,
    data: &D,
) -> Result<crate::wire::ResponseEnvelope> {
    let mut attempt = 0;
    loop {
        match transport.send(kind, data).await {
            Ok(response) => return Ok(response),
            Err(error)
                if attempt + 1 < CANCEL_REQUEST_ATTEMPTS
                    && (error.is_infrastructure() || error.is_ambiguous_reply()) =>
            {
                attempt += 1;
                let _timer = crate::__test_resource_counters::sleep();
                tokio::time::sleep(Duration::from_millis(25 * u64::from(attempt))).await;
            }
            Err(error) => return Err(error),
        }
    }
}

fn extract_cancellation(data: &serde_json::Value) -> Result<CancellationRecord> {
    let value = data
        .get("cancellation")
        .cloned()
        .ok_or_else(|| malformed_reply(format!("cancellation response missing record: {data}")))?;
    serde_json::from_value(value).map_err(ClientError::MalformedReply)
}

fn extract_promise(data: &serde_json::Value) -> Result<DurablePromise> {
    let value = data
        .get("promise")
        .cloned()
        .ok_or_else(|| malformed_reply(format!("cancellation response missing promise: {data}")))?;
    serde_json::from_value(value).map_err(ClientError::MalformedReply)
}

/// Map an engine cancellation refusal to the SDK's typed errors.
pub(crate) fn cancellation_refusal(
    kind: &str,
    data: &serde_json::Value,
    request: &serde_json::Value,
) -> Option<ClientError> {
    let code = data.get("code")?.as_str()?;
    let run_id = || {
        request
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let record = || {
        data.get("cancellation")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
            .map(Box::new)
    };
    match code {
        "not_found" if kind.starts_with("cancel.") => {
            Some(ClientError::CancelNotFound { id: run_id() })
        }
        "unsupported_reason_version" if kind == "cancel.request" => {
            let version = request
                .get("reason")
                .and_then(|reason| reason.get("version"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_default() as u32;
            Some(ClientError::UnsupportedReasonVersion {
                id: run_id(),
                version,
            })
        }
        "cancel_id_conflict" if kind == "cancel.request" => Some(ClientError::CancelIdConflict {
            id: run_id(),
            cancel_id: request
                .get("cancelId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            record: record(),
        }),
        "not_acquired" if kind == "cancel.ack" => Some(ClientError::NotAcquired { id: run_id() }),
        "lease_holder_mismatch" if kind == "cancel.ack" => Some(ClientError::LeaseHolderMismatch {
            id: run_id(),
            pid: request
                .get("pid")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            version: request
                .get("version")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_default() as i32,
            record: record(),
        }),
        "ack_conflict" if kind == "cancel.ack" => Some(ClientError::AckConflict {
            id: run_id(),
            record: record(),
        }),
        "reconcile_conflict" if kind == "cancel.reconcile" => {
            Some(ClientError::ReconcileConflict {
                id: run_id(),
                record: record(),
            })
        }
        "parent_canceled" if kind == "promise.create" || kind == "task.create" => {
            let parent_id = data
                .get("parent")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .or_else(|| parent_from_request(kind, request))?;
            Some(ClientError::ParentCanceled { parent_id })
        }
        _ => None,
    }
}

fn parent_from_request(kind: &str, request: &serde_json::Value) -> Option<String> {
    let tags = if kind == "task.create" {
        request.get("action")?.get("data")?.get("tags")?
    } else {
        request.get("tags")?
    };
    tags.get("workflow:parent")?
        .as_str()
        .filter(|parent| !parent.is_empty())
        .map(str::to_owned)
}

/// Value a cleanup hook can return as effect evidence.
pub trait IntoCleanupEffect {
    fn into_cleanup_effect(self) -> Option<CancelEffect>;
}

impl IntoCleanupEffect for () {
    fn into_cleanup_effect(self) -> Option<CancelEffect> {
        None
    }
}

impl IntoCleanupEffect for CancelEffect {
    fn into_cleanup_effect(self) -> Option<CancelEffect> {
        Some(self)
    }
}

impl IntoCleanupEffect for Option<CancelEffect> {
    fn into_cleanup_effect(self) -> Option<CancelEffect> {
        self
    }
}

/// Result of one cleanup hook invocation.
pub trait CleanupHookResult {
    fn into_cleanup_result(self) -> (CleanupOutcome, Option<CancelEffect>);
}

impl<T, E> CleanupHookResult for std::result::Result<T, E>
where
    T: IntoCleanupEffect,
    E: std::fmt::Display,
{
    fn into_cleanup_result(self) -> (CleanupOutcome, Option<CancelEffect>) {
        match self {
            Ok(value) => (CleanupOutcome::Completed, value.into_cleanup_effect()),
            Err(_) => (CleanupOutcome::Failed, None),
        }
    }
}

impl CleanupHookResult for () {
    fn into_cleanup_result(self) -> (CleanupOutcome, Option<CancelEffect>) {
        (CleanupOutcome::Completed, None)
    }
}

impl CleanupHookResult for CancelEffect {
    fn into_cleanup_result(self) -> (CleanupOutcome, Option<CancelEffect>) {
        (CleanupOutcome::Completed, Some(self))
    }
}

impl CleanupHookResult for Option<CancelEffect> {
    fn into_cleanup_result(self) -> (CleanupOutcome, Option<CancelEffect>) {
        (CleanupOutcome::Completed, self)
    }
}

impl CleanupHookResult for (CleanupOutcome, Option<CancelEffect>) {
    fn into_cleanup_result(self) -> (CleanupOutcome, Option<CancelEffect>) {
        self
    }
}

type CleanupFuture = Pin<Box<dyn Future<Output = (CleanupOutcome, Option<CancelEffect>)> + Send>>;
type CleanupHook = Box<dyn FnOnce() -> CleanupFuture + Send>;

struct CleanupSlot {
    hook: Option<CleanupHook>,
    registered: bool,
}

struct RunCancellationInner {
    run_id: String,
    pid: String,
    version: i32,
    transport: Arc<Transport>,
    cleanup_timeout: Duration,
    cancel_tx: watch::Sender<bool>,
    ack_tx: watch::Sender<bool>,
    late_discovery_started: AtomicBool,
    cleanup: StdMutex<CleanupSlot>,
    cleanup_lock: Mutex<()>,
}

/// A cheap clonable observation signal for one run lease.
///
/// The worker marks it when a heartbeat notice or late lease-loss read proves
/// cancellation. Context operations then fail with [`ClientError::RunCanceled`]
/// before writing to the engine.
#[derive(Clone)]
pub struct RunCancellation {
    inner: Arc<RunCancellationInner>,
}

impl std::fmt::Debug for RunCancellation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunCancellation")
            .field("run_id", &self.inner.run_id)
            .field("version", &self.inner.version)
            .field("canceled", &self.is_canceled())
            .finish()
    }
}

impl RunCancellation {
    pub(crate) fn new(
        run_id: impl Into<String>,
        pid: impl Into<String>,
        version: i32,
        transport: Arc<Transport>,
        cleanup_timeout: Duration,
    ) -> Self {
        let (cancel_tx, _) = watch::channel(false);
        let (ack_tx, _) = watch::channel(false);
        Self {
            inner: Arc::new(RunCancellationInner {
                run_id: run_id.into(),
                pid: pid.into(),
                version,
                transport,
                cleanup_timeout,
                cancel_tx,
                ack_tx,
                late_discovery_started: AtomicBool::new(false),
                cleanup: StdMutex::new(CleanupSlot {
                    hook: None,
                    registered: false,
                }),
                cleanup_lock: Mutex::new(()),
            }),
        }
    }

    /// Whether cancellation has been observed for this run lease.
    pub fn is_canceled(&self) -> bool {
        *self.inner.cancel_tx.borrow()
    }

    /// A watch signal that becomes true when cancellation is observed.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.inner.cancel_tx.subscribe()
    }

    /// Wait until cancellation is observed.
    pub async fn cancelled(&self) {
        let mut receiver = self.subscribe();
        if *receiver.borrow() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow() {
                return;
            }
        }
    }

    pub(crate) fn register_cleanup<F, Fut, R>(&self, hook: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: CleanupHookResult + Send + 'static,
    {
        let mut slot = self
            .inner
            .cleanup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.registered {
            return Err(ClientError::CleanupHookAlreadyRegistered {
                id: self.inner.run_id.clone(),
            });
        }
        slot.registered = true;
        slot.hook = Some(Box::new(move || {
            let future = hook();
            Box::pin(async move { future.await.into_cleanup_result() })
        }));
        Ok(())
    }

    pub(crate) fn observe_from_notice(&self, notice: &CancellationNotice) {
        let Some(lease) = notice.lease.as_ref() else {
            return;
        };
        if lease.pid == self.inner.pid && lease.version == self.inner.version {
            self.observe();
        }
    }

    pub(crate) fn observe(&self) {
        if self.inner.cancel_tx.send_replace(true) {
            return;
        }
        let cancellation = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                cancellation.run_cleanup_and_ack().await;
            });
        } else {
            self.inner.ack_tx.send_replace(true);
        }
    }

    pub(crate) async fn discover_late(&self) {
        if self.is_canceled()
            || self
                .inner
                .late_discovery_started
                .swap(true, Ordering::SeqCst)
        {
            return;
        }
        let client = CancellationClient::new(self.inner.transport.clone());
        match client.get(&self.inner.run_id).await {
            Ok(status) => {
                let record = status.cancellation;
                let matching_lease = record.lease.as_ref().is_some_and(|lease| {
                    lease.pid == self.inner.pid && lease.version == self.inner.version
                });
                if record.winner == CancellationWinner::Canceled && matching_lease {
                    self.observe();
                }
            }
            Err(ClientError::CancelNotFound { .. }) => {}
            Err(error) => {
                tracing::debug!(run_id = %self.inner.run_id, %error, "late cancellation read failed");
            }
        }
    }

    pub(crate) async fn wait_for_ack(&self) {
        if !self.is_canceled() {
            return;
        }
        let mut receiver = self.inner.ack_tx.subscribe();
        if *receiver.borrow() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow() {
                return;
            }
        }
    }

    async fn run_cleanup_and_ack(&self) {
        let _guard = self.inner.cleanup_lock.lock().await;
        let (outcome, effect) = self.run_hook().await;
        let effect = effect.unwrap_or_else(|| CancelEffect {
            certainty: EffectCertainty::Unknown,
            evidence: Some(UNKNOWN_EFFECT_EVIDENCE.to_owned()),
        });
        let client = CancellationClient::new(self.inner.transport.clone());
        let mut attempt = 0;
        loop {
            match client
                .ack(
                    &self.inner.run_id,
                    &self.inner.pid,
                    self.inner.version,
                    &effect,
                    CancelCleanup { outcome },
                )
                .await
            {
                Ok(_) => break,
                Err(ClientError::AckConflict { .. }) => {
                    tracing::warn!(
                        run_id = %self.inner.run_id,
                        "cancellation acknowledgement conflicts with the retained acknowledgement"
                    );
                    break;
                }
                Err(error)
                    if attempt + 1 < ACK_ATTEMPTS
                        && (error.is_infrastructure() || error.is_ambiguous_reply()) =>
                {
                    attempt += 1;
                    let _timer = crate::__test_resource_counters::sleep();
                    tokio::time::sleep(Duration::from_millis(50 * u64::from(attempt))).await;
                }
                Err(error) => {
                    tracing::warn!(
                        run_id = %self.inner.run_id,
                        %error,
                        "cancellation acknowledgement failed"
                    );
                    break;
                }
            }
        }
        self.inner.ack_tx.send_replace(true);
    }

    async fn run_hook(&self) -> (CleanupOutcome, Option<CancelEffect>) {
        let hook = self
            .inner
            .cleanup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .hook
            .take();
        let Some(hook) = hook else {
            return (CleanupOutcome::Skipped, None);
        };
        let _timer = crate::__test_resource_counters::sleep();
        match tokio::time::timeout(
            self.inner.cleanup_timeout,
            AssertUnwindSafe(hook()).catch_unwind(),
        )
        .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => (CleanupOutcome::Failed, None),
            Err(_) => (CleanupOutcome::TimedOut, None),
        }
    }
}

/// Extract the engine's `data.code` from a Connect error message.
pub(crate) fn connect_error_code<'a>(kind: &str, message: &'a str) -> Option<&'a str> {
    let rest = message.strip_prefix(&format!("{kind} failed: "))?;
    let (code, _) = rest.split_once(": ")?;
    matches!(
        code,
        "not_found"
            | "unsupported_reason_version"
            | "cancel_id_conflict"
            | "not_acquired"
            | "lease_holder_mismatch"
            | "ack_conflict"
            | "reconcile_conflict"
            | "parent_canceled"
    )
    .then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    use async_trait::async_trait;
    use futures::Stream;
    use serde_json::{json, Value as Json};

    use crate::context::{Context, DependencyMap, Race};
    use crate::durable::{ChildIdSequencer, EffectsCache};
    use crate::network::{Network, NetworkConnectionState};
    use crate::promises::PromiseClient;
    use crate::signals::SignalReceiveOptions;
    use crate::wire::{Value, VERSION};
    use crate::worker::{Heartbeat, Registry};

    fn promise(id: &str) -> Json {
        json!({
            "id": id,
            "state": "pending",
            "param": {},
            "value": {},
            "tags": {},
            "timeoutAt": 1,
            "createdAt": 1,
        })
    }

    fn record(id: &str, lease: Option<(&str, i32)>) -> Json {
        json!({
            "id": id,
            "cancelId": "cancel-1",
            "rootId": id,
            "rootCancelId": "cancel-1",
            "stage": "accepted",
            "winner": "canceled",
            "reason": {
                "version": 1,
                "code": "stop",
                "detail": "",
                "requesterAuthenticated": false,
                "requestedAt": 1,
            },
            "lease": lease.map(|(pid, version)| json!({"pid": pid, "version": version})),
            "effect": {"certainty": "none"},
            "children": [],
            "detached": [],
            "childrenTruncated": false,
            "detachedTruncated": false,
            "acceptedAt": 1,
            "rootState": "rejected_canceled",
            "intentDigest": "digest",
        })
    }

    fn response(request: &Json, status: i32, data: Json) -> String {
        json!({
            "kind": request["kind"],
            "head": {
                "corrId": request["head"]["corrId"],
                "status": status,
                "version": VERSION,
            },
            "data": data,
        })
        .to_string()
    }

    fn success(request: &Json, id: &str) -> String {
        response(
            request,
            200,
            json!({
                "cancellation": record(id, None),
                "promise": promise(id),
                "created": true,
            }),
        )
    }

    type TestHandler = Arc<dyn Fn(&Json) -> Result<String> + Send + Sync>;

    struct TestNetwork {
        requests: Arc<StdMutex<Vec<Json>>>,
        handler: TestHandler,
    }

    impl TestNetwork {
        fn new(
            handler: impl Fn(&Json) -> Result<String> + Send + Sync + 'static,
        ) -> (Arc<Self>, Arc<StdMutex<Vec<Json>>>) {
            let requests = Arc::new(StdMutex::new(Vec::new()));
            (
                Arc::new(Self {
                    requests: requests.clone(),
                    handler: Arc::new(handler),
                }),
                requests,
            )
        }

        fn requests_of(requests: &Arc<StdMutex<Vec<Json>>>, kind: &str) -> Vec<Json> {
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["kind"] == kind)
                .cloned()
                .collect()
        }
    }

    #[async_trait]
    impl Network for TestNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: Json = serde_json::from_str(&request_json)?;
            self.requests.lock().unwrap().push(request.clone());
            (self.handler)(&request)
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            Ok(Box::pin(futures::stream::empty()))
        }

        fn new_inbox(&self) -> String {
            "_INBOX.test".to_owned()
        }

        fn connection_state(&self) -> NetworkConnectionState {
            NetworkConnectionState::Connected
        }
    }

    fn test_context(transport: Arc<Transport>) -> Context {
        Context::new(
            "run",
            1,
            0,
            Arc::new(EffectsCache::new()),
            Arc::new(ChildIdSequencer::new()),
            Arc::new(Registry::new()),
            transport,
            Arc::new(DependencyMap::new()),
        )
    }

    fn mark_canceled(cancellation: &RunCancellation) {
        cancellation.inner.cancel_tx.send_replace(true);
    }

    fn assert_run_canceled<T>(result: Result<T>) {
        match result {
            Err(ClientError::RunCanceled { id, version }) => {
                assert_eq!(id, "run");
                assert_eq!(version, 1);
            }
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("operation unexpectedly succeeded"),
        }
    }

    #[tokio::test]
    async fn cancel_generates_one_cancel_id_and_reuses_it_for_every_retry() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_handler = attempts.clone();
        let (network, requests) = TestNetwork::new(move |request| {
            let attempt = attempts_in_handler.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                return Err(ClientError::NetworkError(anyhow::anyhow!(
                    "lost before reply"
                )));
            }
            Ok(success(request, "run"))
        });
        let client = crate::client::Client::with_network(
            crate::client::ClientConfig::new("nats://unused", "http://unused"),
            network,
        );

        let result = client
            .cancellations()
            .cancel(
                "run",
                CancelOptions::new("stop")
                    .detail("operator request")
                    .requester("alice"),
            )
            .await
            .expect("cancel");
        assert!(result.created);

        let requests = TestNetwork::requests_of(&requests, "cancel.request");
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["data"], requests[1]["data"]);
        assert_eq!(requests[0]["data"]["reason"]["version"], 1);
        assert_eq!(requests[0]["data"]["reason"]["code"], "stop");
        assert_eq!(requests[0]["data"]["requester"], "alice");
        let cancel_id = requests[0]["data"]["cancelId"].as_str().unwrap();
        assert!(!cancel_id.is_empty());
        assert!(cancel_id.len() <= 256);
    }

    #[tokio::test]
    async fn cancellation_client_uses_the_documented_operations_and_bodies() {
        let (network, requests) = TestNetwork::new(|request| Ok(success(request, "run")));
        let transport = Arc::new(Transport::new(network, "test"));
        let client = CancellationClient::new(transport);
        client
            .cancel("run", CancelOptions::new("stop").cancel_id("cancel-1"))
            .await
            .expect("cancel");
        client.get("run").await.expect("get");
        client
            .reconcile(
                "run",
                ReconcileOptions::new(ReconcileOutcome::EffectKept, "receipt"),
            )
            .await
            .expect("reconcile");
        client
            .ack(
                "run",
                "pid",
                1,
                &CancelEffect::new(EffectCertainty::Completed, "receipt"),
                CancelCleanup {
                    outcome: CleanupOutcome::Completed,
                },
            )
            .await
            .expect("ack");

        let requests = requests.lock().unwrap();
        assert_eq!(requests[0]["kind"], "cancel.request");
        assert_eq!(requests[0]["data"]["cancelId"], "cancel-1");
        assert_eq!(requests[1]["kind"], "cancel.get");
        assert_eq!(requests[1]["data"], json!({"id": "run"}));
        assert_eq!(requests[2]["kind"], "cancel.reconcile");
        assert_eq!(requests[2]["data"]["outcome"], "effect_kept");
        assert_eq!(requests[2]["data"]["evidence"], "receipt");
        assert_eq!(requests[3]["kind"], "cancel.ack");
        assert_eq!(requests[3]["data"]["pid"], "pid");
        assert_eq!(requests[3]["data"]["version"], 1);
        assert_eq!(requests[3]["data"]["cleanup"]["outcome"], "completed");
    }

    #[tokio::test]
    async fn cancel_retries_are_bounded_and_keep_the_same_body() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let (network, _) = TestNetwork::new(move |_request| {
            let attempt = seen.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt > CANCEL_REQUEST_ATTEMPTS as usize {
                panic!("cancel retry bound was not enforced");
            }
            Err(ClientError::NetworkError(anyhow::anyhow!("transport down")))
        });
        let client = CancellationClient::new(Arc::new(Transport::new(network, "test")));
        let error = client
            .cancel("run", CancelOptions::new("stop"))
            .await
            .expect_err("transport failure");
        assert!(matches!(error, ClientError::NetworkError(_)));
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            CANCEL_REQUEST_ATTEMPTS as usize
        );
    }

    #[tokio::test]
    async fn cancel_refusals_are_not_retried() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let (network, _) = TestNetwork::new(move |request| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(response(
                request,
                409,
                json!({
                    "code": "cancel_id_conflict",
                    "message": "conflict",
                    "cancellation": record("run", Some(("pid", 1))),
                }),
            ))
        });
        let client = CancellationClient::new(Arc::new(Transport::new(network, "test")));
        let error = client
            .cancel("run", CancelOptions::new("stop"))
            .await
            .expect_err("typed conflict");
        assert!(matches!(error, ClientError::CancelIdConflict { .. }));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancel_refusals_map_to_typed_errors_with_retained_records() {
        let cases = [
            ("cancel.request", "not_found", 404),
            ("cancel.request", "unsupported_reason_version", 400),
            ("cancel.request", "cancel_id_conflict", 409),
            ("cancel.get", "not_found", 404),
            ("cancel.ack", "not_acquired", 409),
            ("cancel.ack", "lease_holder_mismatch", 409),
            ("cancel.ack", "ack_conflict", 409),
            ("cancel.reconcile", "reconcile_conflict", 409),
            ("promise.create", "parent_canceled", 409),
            ("task.create", "parent_canceled", 409),
        ];
        for (kind, code, status) in cases {
            let (network, _) = TestNetwork::new(move |request| {
                let mut data = json!({"code": code, "message": code});
                if matches!(
                    code,
                    "cancel_id_conflict"
                        | "lease_holder_mismatch"
                        | "ack_conflict"
                        | "reconcile_conflict"
                ) {
                    data["cancellation"] = record("run", Some(("pid", 1)));
                }
                if code == "parent_canceled" {
                    data["parent"] = json!("run");
                }
                Ok(response(request, status, data))
            });
            let transport = Arc::new(Transport::new(network, "test"));
            let request = match kind {
                "cancel.request" => json!({
                    "id": "run",
                    "cancelId": "cancel",
                    "reason": {"version": 1, "code": "stop", "detail": ""},
                }),
                "cancel.get" => json!({"id": "run"}),
                "cancel.ack" => json!({
                    "id": "run",
                    "pid": "pid",
                    "version": 1,
                    "effect": {"certainty": "none"},
                    "cleanup": {"outcome": "completed"},
                }),
                "cancel.reconcile" => {
                    json!({"id": "run", "outcome": "no_effect", "evidence": ""})
                }
                "promise.create" => json!({
                    "id": "run/0",
                    "timeoutAt": 1,
                    "param": {},
                    "tags": {"workflow:parent": "run"},
                }),
                "task.create" => json!({
                    "pid": "pid",
                    "ttl": 1,
                    "action": {
                        "kind": "promise.create",
                        "head": {"corrId": "c", "version": VERSION},
                        "data": {
                            "id": "run/0",
                            "timeoutAt": 1,
                            "param": {},
                            "tags": {"workflow:parent": "run"},
                        },
                    },
                }),
                other => panic!("unexpected kind {other}"),
            };
            let error = transport
                .send(kind, request)
                .await
                .expect_err("typed refusal");
            match code {
                "not_found" => assert!(matches!(error, ClientError::CancelNotFound { .. })),
                "unsupported_reason_version" => assert!(matches!(
                    error,
                    ClientError::UnsupportedReasonVersion { .. }
                )),
                "cancel_id_conflict" => match error {
                    ClientError::CancelIdConflict { record, .. } => {
                        assert_eq!(record.unwrap().cancel_id, "cancel-1")
                    }
                    other => panic!("unexpected error: {other}"),
                },
                "not_acquired" => assert!(matches!(error, ClientError::NotAcquired { .. })),
                "lease_holder_mismatch" => match error {
                    ClientError::LeaseHolderMismatch { record, .. } => {
                        assert!(record.is_some())
                    }
                    other => panic!("unexpected error: {other}"),
                },
                "ack_conflict" => assert!(matches!(error, ClientError::AckConflict { .. })),
                "reconcile_conflict" => {
                    assert!(matches!(error, ClientError::ReconcileConflict { .. }))
                }
                "parent_canceled" => match error {
                    ClientError::ParentCanceled { parent_id } => assert_eq!(parent_id, "run"),
                    other => panic!("unexpected error: {other}"),
                },
                other => panic!("unexpected code {other}"),
            }
        }
    }

    #[tokio::test]
    async fn local_cancel_is_a_typed_unsupported_operation() {
        let client = crate::client::Client::local();
        let error = client
            .cancellations()
            .cancel("run", CancelOptions::new("stop"))
            .await
            .expect_err("local backend has no cancellation");
        match error {
            ClientError::LocalUnsupportedOperation(error) => {
                assert_eq!(error.operation, "cancel.request")
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[tokio::test]
    async fn cancellation_flag_signal_and_every_context_operation_are_gated() {
        let (network, _) = TestNetwork::new(|request| Ok(success(request, "run")));
        let transport = Arc::new(Transport::new(network, "test"));
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            transport.clone(),
            Duration::from_millis(10),
        );
        let context = test_context(transport).with_cancellation(cancellation.clone());
        mark_canceled(&cancellation);

        assert!(cancellation.is_canceled());
        assert!(context.is_canceled());
        assert!(*cancellation.subscribe().borrow());
        cancellation.cancelled().await;

        assert_run_canceled(context.step("child", vec![]).await);
        assert_run_canceled(context.rpc("child", vec![]).await);
        assert_run_canceled(context.sleep(Duration::from_millis(1)).await);
        assert_run_canceled(context.flush(&crate::durable::ParamHeaders::new()).await);
        assert_run_canceled(context.detached("child", vec![]).await);
        assert_run_canceled(context.external("approval").await);
        assert_run_canceled(context.await_handle("approval").await);
        assert_run_canceled(context.signal_bind("inbox", 1).await);
        assert_run_canceled(
            context
                .signal_receive(SignalReceiveOptions::new("inbox", "signal"))
                .await,
        );
        assert_run_canceled(context.race(Race::new()).await);
        assert_run_canceled(context.timed_wait("approval", Duration::from_secs(1)).await);
        assert_run_canceled(context.version("change", 1).await);
        assert_run_canceled(context.now().await);
        assert_run_canceled(context.random().await);
        assert_run_canceled(context.uuid().await);
    }

    #[tokio::test]
    async fn second_cleanup_hook_is_refused_for_one_execution() {
        let (network, _) = TestNetwork::new(|request| Ok(success(request, "run")));
        let transport = Arc::new(Transport::new(network, "test"));
        let context = test_context(transport);
        context
            .on_cleanup(|| async { Ok::<_, String>(()) })
            .expect("first hook");
        let error = context
            .on_cleanup(|| async { Ok::<_, String>(()) })
            .expect_err("second hook");
        assert!(matches!(
            error,
            ClientError::CleanupHookAlreadyRegistered { .. }
        ));
    }

    async fn ack_after_observe(
        cancellation: &RunCancellation,
        requests: &Arc<StdMutex<Vec<Json>>>,
    ) -> Json {
        cancellation.observe();
        cancellation.wait_for_ack().await;
        let acks = TestNetwork::requests_of(requests, "cancel.ack");
        assert_eq!(acks.len(), 1);
        acks[0]["data"].clone()
    }

    #[tokio::test]
    async fn cleanup_hook_outcomes_and_effect_evidence_are_acknowledged() {
        let (network, requests) = TestNetwork::new(|request| Ok(success(request, "run")));
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        let skipped = ack_after_observe(&cancellation, &requests).await;
        assert_eq!(skipped["cleanup"]["outcome"], "skipped");
        assert_eq!(skipped["effect"]["certainty"], "unknown");
        assert!(skipped["effect"]["evidence"]
            .as_str()
            .unwrap()
            .contains("could not determine"));

        let hook_calls = Arc::new(AtomicUsize::new(0));
        let calls = hook_calls.clone();
        let (network, requests) = TestNetwork::new(|request| Ok(success(request, "run")));
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation
            .register_cleanup(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok::<_, String>(CancelEffect::new(EffectCertainty::Completed, "receipt-7"))
                }
            })
            .expect("register completed hook");
        let completed = ack_after_observe(&cancellation, &requests).await;
        assert_eq!(completed["cleanup"]["outcome"], "completed");
        assert_eq!(completed["effect"]["certainty"], "completed");
        assert_eq!(completed["effect"]["evidence"], "receipt-7");
        assert_eq!(hook_calls.load(Ordering::SeqCst), 1);

        let (network, requests) = TestNetwork::new(|request| Ok(success(request, "run")));
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation
            .register_cleanup(|| async { Err::<(), _>("cleanup failed") })
            .expect("register failing hook");
        let failed = ack_after_observe(&cancellation, &requests).await;
        assert_eq!(failed["cleanup"]["outcome"], "failed");
        assert_eq!(failed["effect"]["certainty"], "unknown");

        let (network, requests) = TestNetwork::new(|request| Ok(success(request, "run")));
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation
            .register_cleanup(|| async {
                if true {
                    panic!("cleanup panic");
                }
                Ok::<_, String>(())
            })
            .expect("register panicking hook");
        let panicked = ack_after_observe(&cancellation, &requests).await;
        assert_eq!(panicked["cleanup"]["outcome"], "failed");

        let (network, requests) = TestNetwork::new(|request| Ok(success(request, "run")));
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_millis(5),
        );
        cancellation
            .register_cleanup(|| async {
                tokio::time::sleep(Duration::from_millis(50)).await;
            })
            .expect("register slow hook");
        let timed_out = ack_after_observe(&cancellation, &requests).await;
        assert_eq!(timed_out["cleanup"]["outcome"], "timed_out");
    }

    #[tokio::test]
    async fn ack_retries_the_identical_body_and_runs_cleanup_once() {
        let ack_attempts = Arc::new(AtomicUsize::new(0));
        let attempts = ack_attempts.clone();
        let hook_calls = Arc::new(AtomicUsize::new(0));
        let calls = hook_calls.clone();
        let (network, requests) = TestNetwork::new(move |request| {
            if request["kind"] != "cancel.ack" {
                return Ok(success(request, "run"));
            }
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            if attempt < 2 {
                return Err(ClientError::NetworkError(anyhow::anyhow!(
                    "ack transport lost"
                )));
            }
            Ok(success(request, "run"))
        });
        let transport = Arc::new(Transport::new(network, "test"));
        let cancellation = RunCancellation::new("run", "pid", 1, transport, Duration::from_secs(1));
        cancellation
            .register_cleanup(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok::<_, String>(CancelEffect::without_evidence(EffectCertainty::None)) }
            })
            .expect("register hook");

        cancellation.observe();
        cancellation.observe();
        cancellation.wait_for_ack().await;

        let acks = TestNetwork::requests_of(&requests, "cancel.ack");
        assert_eq!(acks.len(), 3);
        assert_eq!(acks[0]["data"], acks[1]["data"]);
        assert_eq!(acks[1]["data"], acks[2]["data"]);
        assert_eq!(ack_attempts.load(Ordering::SeqCst), 3);
        assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn ack_retries_are_bounded() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let (network, _) = TestNetwork::new(move |_request| {
            let attempt = seen.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt > ACK_ATTEMPTS as usize {
                panic!("ack retry bound was not enforced");
            }
            Err(ClientError::NetworkError(anyhow::anyhow!("transport down")))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.observe();
        cancellation.wait_for_ack().await;
        assert_eq!(attempts.load(Ordering::SeqCst), ACK_ATTEMPTS as usize);
    }

    #[tokio::test]
    async fn ack_conflicts_are_not_retried() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let (network, _) = TestNetwork::new(move |request| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(response(
                request,
                409,
                json!({
                    "code": "ack_conflict",
                    "message": "conflict",
                    "cancellation": record("run", Some(("pid", 1))),
                }),
            ))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.observe();
        cancellation.wait_for_ack().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn ack_non_transport_refusals_are_not_retried() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let (network, _) = TestNetwork::new(move |request| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(response(
                request,
                409,
                json!({"code": "not_acquired", "message": "not acquired"}),
            ))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.observe();
        cancellation.wait_for_ack().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn late_discovery_requires_a_matching_lease_and_runs_once() {
        let get_calls = Arc::new(AtomicUsize::new(0));
        let calls = get_calls.clone();
        let (network, _) = TestNetwork::new(move |request| match request["kind"].as_str() {
            Some("cancel.get") => {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(response(
                    request,
                    200,
                    json!({
                        "cancellation": record("run", Some(("pid", 1))),
                        "promise": promise("run"),
                    }),
                ))
            }
            _ => Ok(success(request, "run")),
        });
        let transport = Arc::new(Transport::new(network, "test"));
        let cancellation = RunCancellation::new("run", "pid", 1, transport, Duration::from_secs(1));
        cancellation.discover_late().await;
        cancellation.discover_late().await;
        cancellation.wait_for_ack().await;
        assert!(cancellation.is_canceled());
        assert_eq!(get_calls.load(Ordering::SeqCst), 1);

        let (network, _) = TestNetwork::new(|request| {
            Ok(response(
                request,
                200,
                json!({
                    "cancellation": record("run", Some(("other", 1))),
                    "promise": promise("run"),
                }),
            ))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.discover_late().await;
        assert!(!cancellation.is_canceled());

        let (network, _) = TestNetwork::new(|request| {
            Ok(response(
                request,
                200,
                json!({
                    "cancellation": record("run", Some(("pid", 2))),
                    "promise": promise("run"),
                }),
            ))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.discover_late().await;
        assert!(!cancellation.is_canceled());

        let (network, _) = TestNetwork::new(|request| {
            Ok(response(
                request,
                404,
                json!({"code": "not_found", "message": "missing"}),
            ))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.discover_late().await;
        assert!(!cancellation.is_canceled());
    }

    #[tokio::test]
    async fn heartbeat_notice_requires_matching_pid_and_version() {
        async fn run_notice(pid: &str, version: i32) -> RunCancellation {
            let pid = pid.to_owned();
            let (network, _) = TestNetwork::new(move |request| {
                if request["kind"] == "task.heartbeat" {
                    return Ok(response(
                        request,
                        200,
                        json!({"cancellations": [{
                            "id": "run",
                            "cancelId": "cancel-1",
                            "stage": "worker_observed",
                            "reason": {
                                "version": 1,
                                "code": "stop",
                                "detail": "",
                                "requesterAuthenticated": false,
                                "requestedAt": 1,
                            },
                            "lease": {"pid": pid.clone(), "version": version},
                            "effect": {"certainty": "unknown"},
                            "acceptedAt": 1,
                        }]}),
                    ));
                }
                Ok(success(request, "run"))
            });
            let transport = Arc::new(Transport::new(network, "test"));
            let cancellation =
                RunCancellation::new("run", "pid", 1, transport.clone(), Duration::from_secs(1));
            let heartbeat = Heartbeat::new("pid".to_owned(), 500, transport);
            heartbeat
                .start_with_cancellation(
                    "run".to_owned(),
                    1,
                    Arc::new(ChildIdSequencer::new()),
                    cancellation.clone(),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(700)).await;
            heartbeat.stop_all().await;
            cancellation
        }

        let matching = run_notice("pid", 1).await;
        assert!(matching.is_canceled());
        matching.wait_for_ack().await;

        assert!(!run_notice("other", 1).await.is_canceled());
        assert!(!run_notice("pid", 2).await.is_canceled());
    }

    #[tokio::test]
    async fn completed_before_cancel_does_not_trigger_late_discovery() {
        let (network, _) = TestNetwork::new(|request| {
            let mut record = record("run", Some(("pid", 1)));
            record["winner"] = json!("completed_before_cancel");
            record["rootState"] = json!("resolved");
            Ok(response(
                request,
                200,
                json!({"cancellation": record, "promise": promise("run")}),
            ))
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.discover_late().await;
        assert!(!cancellation.is_canceled());
    }

    #[tokio::test]
    async fn late_discovery_is_attempted_once_when_the_first_read_does_not_prove_cancellation() {
        let get_calls = Arc::new(AtomicUsize::new(0));
        let calls = get_calls.clone();
        let (network, _) = TestNetwork::new(move |request| match request["kind"].as_str() {
            Some("cancel.get") => {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(response(
                    request,
                    404,
                    json!({"code": "not_found", "message": "missing"}),
                ))
            }
            _ => Ok(success(request, "run")),
        });
        let cancellation = RunCancellation::new(
            "run",
            "pid",
            1,
            Arc::new(Transport::new(network, "test")),
            Duration::from_secs(1),
        );
        cancellation.discover_late().await;
        cancellation.discover_late().await;
        assert!(!cancellation.is_canceled());
        assert_eq!(get_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn suspension_lease_loss_discovers_matching_cancellation() {
        let (network, _) = TestNetwork::new(|request| match request["kind"].as_str() {
            Some("promise.create") => Ok(success(request, "run/0")),
            Some("task.suspend") => Ok(response(request, 409, json!({"message": "lease gone"}))),
            Some("cancel.get") => Ok(response(
                request,
                200,
                json!({
                    "cancellation": record("run", Some(("pid", 1))),
                    "promise": promise("run"),
                }),
            )),
            _ => Ok(success(request, "run")),
        });
        let transport = Arc::new(Transport::new(network, "test"));
        let cancellation =
            RunCancellation::new("run", "pid", 1, transport.clone(), Duration::from_secs(1));
        let context = test_context(transport).with_cancellation(cancellation.clone());
        let error = context
            .sleep(Duration::from_secs(1))
            .await
            .expect_err("lease lost");
        assert!(matches!(error, ClientError::LeaseLost(_)));
        assert!(cancellation.is_canceled());
        cancellation.wait_for_ack().await;
    }

    #[tokio::test]
    async fn parent_canceled_child_create_observes_cancellation_for_the_next_operation() {
        let (network, _) = TestNetwork::new(|request| match request["kind"].as_str() {
            Some("promise.create") => Ok(response(
                request,
                409,
                json!({"code": "parent_canceled", "parent": "run"}),
            )),
            _ => Ok(success(request, "run")),
        });
        let transport = Arc::new(Transport::new(network, "test"));
        let cancellation =
            RunCancellation::new("run", "pid", 1, transport.clone(), Duration::from_secs(1));
        let context = test_context(transport).with_cancellation(cancellation.clone());
        let error = context
            .step("child", vec![])
            .await
            .expect_err("parent canceled");
        assert!(matches!(error, ClientError::ParentCanceled { .. }));
        assert!(cancellation.is_canceled());
        assert!(matches!(
            context.now().await,
            Err(ClientError::RunCanceled { .. })
        ));
        cancellation.wait_for_ack().await;
    }

    #[tokio::test]
    async fn normal_child_tags_name_the_parent_and_detached_children_are_global() {
        let transport = Arc::new(Transport::new(
            Arc::new(crate::local_network::LocalNetwork::new()),
            "local",
        ));
        let engine = crate::durable::DurableEngine::new(transport.clone());
        let args = crate::durable::ArgsDigest::of(&[]).expect("digest");
        let child = engine
            .create_child_promise("root/0", "root", "child", Value::default(), &args, None)
            .await
            .expect("normal child");
        assert_eq!(
            child.tags.get("workflow:parent").map(String::as_str),
            Some("root")
        );

        let detached_transport = Arc::new(Transport::new(
            Arc::new(crate::local_network::LocalNetwork::new()),
            "local",
        ));
        let context = Context::new(
            "root",
            1,
            0,
            Arc::new(EffectsCache::new()),
            Arc::new(ChildIdSequencer::new()),
            Arc::new(Registry::new()),
            detached_transport.clone(),
            Arc::new(DependencyMap::new()),
        );
        let detached = context.detached("child", vec![]).await.expect("detached");
        let detached = PromiseClient::new(detached_transport)
            .get(&detached)
            .await
            .expect("detached record");
        assert_eq!(
            detached.tags.get("workflow:scope").map(String::as_str),
            Some("global")
        );
        assert!(!detached.tags.contains_key("workflow:parent"));
    }

    fn local_context() -> (Context, Arc<Transport>) {
        let transport = Arc::new(Transport::new(
            Arc::new(crate::local_network::LocalNetwork::new()),
            "local",
        ));
        let context = Context::new(
            "root",
            1,
            0,
            Arc::new(EffectsCache::new()),
            Arc::new(ChildIdSequencer::new()),
            Arc::new(Registry::new()),
            transport.clone(),
            Arc::new(DependencyMap::new()),
        );
        (context, transport)
    }

    async fn child_tags(
        transport: Arc<Transport>,
        id: &str,
    ) -> std::collections::HashMap<String, String> {
        PromiseClient::new(transport)
            .get(id)
            .await
            .expect("child record")
            .tags
    }

    #[tokio::test]
    async fn every_normal_context_child_path_carries_the_parent_tag() {
        let (context, transport) = local_context();
        let _ = context.step("child", vec![]).await;
        assert_eq!(
            child_tags(transport, "root/0")
                .await
                .get("workflow:parent")
                .map(String::as_str),
            Some("root")
        );

        let (context, transport) = local_context();
        let _ = context.sleep(Duration::from_secs(1)).await;
        assert_eq!(
            child_tags(transport, "root/0")
                .await
                .get("workflow:parent")
                .map(String::as_str),
            Some("root")
        );

        let (context, transport) = local_context();
        context
            .flush(&crate::durable::ParamHeaders::new())
            .await
            .expect("flush");
        assert_eq!(
            child_tags(transport, "root/0")
                .await
                .get("workflow:parent")
                .map(String::as_str),
            Some("root")
        );

        for call in 0..3 {
            let (context, transport) = local_context();
            match call {
                0 => context.now().await.map(|_| ()).expect("now"),
                1 => context.random().await.map(|_| ()).expect("random"),
                _ => context.uuid().await.map(|_| ()).expect("uuid"),
            }
            assert_eq!(
                child_tags(transport, "root/0")
                    .await
                    .get("workflow:parent")
                    .map(String::as_str),
                Some("root")
            );
        }

        let (context, transport) = local_context();
        let _ = context
            .race(
                Race::new()
                    .step("child", vec![])
                    .timeout(Duration::from_secs(1)),
            )
            .await;
        for id in ["root/0", "root/1"] {
            assert_eq!(
                child_tags(transport.clone(), id)
                    .await
                    .get("workflow:parent")
                    .map(String::as_str),
                Some("root"),
                "{id}"
            );
        }

        let (context, transport) = local_context();
        let _ = context.timed_wait("approval", Duration::from_secs(1)).await;
        for id in ["root/0", "root/1"] {
            assert_eq!(
                child_tags(transport.clone(), id)
                    .await
                    .get("workflow:parent")
                    .map(String::as_str),
                Some("root"),
                "{id}"
            );
        }

        let (context, transport) = local_context();
        let _ = context.version("change", 1).await;
        assert!(!child_tags(transport, "root/version/change")
            .await
            .contains_key("workflow:parent"));

        let (context, transport) = local_context();
        let _ = context.external("approval").await;
        assert!(!child_tags(transport, "approval")
            .await
            .contains_key("workflow:parent"));
    }

    #[tokio::test]
    async fn cancel_wire_vectors_match_the_sdk_request_encoding() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../conformance/wire_vectors.json");
        let fixture: Json =
            serde_json::from_slice(&std::fs::read(path).expect("wire vectors")).expect("json");
        let vectors = fixture["cancelVectors"].as_array().expect("cancel vectors");
        assert!(!vectors.is_empty());

        for vector in vectors {
            for step in vector["steps"].as_array().expect("steps") {
                let kind = step["kind"].as_str().expect("kind");
                if !kind.starts_with("cancel.") {
                    continue;
                }
                let expected_status = step["expect"]["status"].as_i64().unwrap_or(200) as i32;
                let expected_code = step["expect"]["code"]
                    .as_str()
                    .unwrap_or("request_failed")
                    .to_owned();
                let (network, requests) = TestNetwork::new(move |request| {
                    if expected_status == 200 {
                        Ok(success(request, "run"))
                    } else {
                        Ok(response(
                            request,
                            expected_status,
                            json!({"code": expected_code, "message": expected_code}),
                        ))
                    }
                });
                let transport = Arc::new(Transport::new(network, "test"));
                let result = transport.send(kind, step["data"].clone()).await;
                if expected_status == 200 {
                    assert!(result.is_ok(), "{} {kind}: {result:?}", vector["id"]);
                } else {
                    assert!(
                        result.is_err(),
                        "{} {kind} unexpectedly succeeded",
                        vector["id"]
                    );
                }
                let requests = TestNetwork::requests_of(&requests, kind);
                assert_eq!(requests.len(), 1, "{} {kind}", vector["id"]);
                assert_eq!(requests[0]["data"], step["data"], "{} {kind}", vector["id"]);
            }
        }
    }

    #[test]
    fn reason_version_is_always_one_on_the_wire() {
        let data = CancelRequestData {
            id: "run",
            cancel_id: "cancel",
            reason: CancelReasonInput {
                version: 1,
                code: "stop",
                detail: "",
            },
            requester: None,
        };
        let value = serde_json::to_value(data).expect("serialize");
        assert_eq!(value["reason"]["version"], 1);
    }

    #[test]
    fn cleanup_result_maps_success_and_failure() {
        assert_eq!(
            Ok::<_, String>(CancelEffect::without_evidence(EffectCertainty::Completed))
                .into_cleanup_result(),
            (
                CleanupOutcome::Completed,
                Some(CancelEffect::without_evidence(EffectCertainty::Completed))
            )
        );
        assert_eq!(
            Err::<(), _>("nope").into_cleanup_result(),
            (CleanupOutcome::Failed, None)
        );
    }

    #[test]
    fn cleanup_timeout_defaults_to_ten_seconds() {
        assert_eq!(DEFAULT_CLEANUP_TIMEOUT, Duration::from_secs(10));
        assert_eq!(
            crate::worker::WorkerConfig::default().cleanup_timeout,
            Duration::from_secs(10)
        );
    }
}
