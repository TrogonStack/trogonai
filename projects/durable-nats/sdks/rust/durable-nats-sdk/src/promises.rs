//! Promise client operations.

use std::collections::HashMap;

use futures::StreamExt;

use crate::__test_resource_counters as counters;
use crate::error::{malformed_reply, ClientError, Result};
use crate::network::Transport;
#[cfg(feature = "payload-protection")]
use crate::protection::{is_lifecycle_settlement, Field, Outcome};
use crate::retry::{jitter_full_to_double, jitter_half_to_full, seeded_rng};
use crate::wire::{
    DurablePromise, PromiseCreateData, PromiseGetData, PromiseRegisterListenerData,
    PromiseSearchData, PromiseSettleData, SubEnvelope, Tags, Value, WorkerFunction,
};

pub(crate) const JOURNAL_LIMIT: usize = 32;

#[derive(serde::Deserialize)]
struct JournalPage {
    promise: DurablePromise,
    #[serde(default, rename = "journalTail")]
    tail: Vec<DurablePromise>,
}

/// Options for creating a promise.
pub struct CreateOptions {
    pub id: String,
    pub timeout_at: i64,
    pub param: Value,
    pub tags: Tags,
}

impl CreateOptions {
    pub fn new(id: impl Into<String>, timeout_at: i64) -> Self {
        Self {
            id: id.into(),
            timeout_at,
            param: Value::default(),
            tags: Tags::default(),
        }
    }

    pub fn param(mut self, param: Value) -> Self {
        self.param = param;
        self
    }

    pub fn tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.0.insert(key.into(), value.into());
        self
    }

    pub fn tags(mut self, tags: HashMap<String, String>) -> Self {
        self.tags = Tags(tags);
        self
    }
}

/// A filter and page position for `promise.search`.
#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub state: Option<String>,
    pub tags: HashMap<String, String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub inventory_token: Option<String>,
}

/// One page of `promise.search` results, in ascending ID order. `cursor` is
/// present while more results remain.
#[derive(Debug, Clone)]
pub struct SearchPage {
    pub promises: Vec<DurablePromise>,
    pub cursor: Option<String>,
    pub inventory_token: Option<String>,
    pub inventory_revision: Option<u64>,
    pub inventory_count: Option<usize>,
    pub inventory_complete: Option<bool>,
}

/// Extract a `DurablePromise` from a server response data value.
///
/// The server wraps every promise in `{ "promise": { ... } }`. This helper
/// peels that wrapper off.
fn extract_promise(data: serde_json::Value) -> Result<DurablePromise> {
    let inner = data.get("promise").cloned().ok_or_else(|| {
        malformed_reply(format!("server response missing 'promise' field: {data}"))
    })?;
    serde_json::from_value(inner).map_err(ClientError::MalformedReply)
}

fn extract_u64(data: &serde_json::Value, key: &str) -> Option<u64> {
    data.get(key).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|raw| raw.parse().ok()))
    })
}

/// Sub-client for promise operations.
#[derive(Clone)]
pub struct PromiseClient {
    transport: std::sync::Arc<Transport>,
}

impl PromiseClient {
    pub fn new(transport: std::sync::Arc<Transport>) -> Self {
        Self { transport }
    }

    /// Create a promise. Returns the created (or idempotently fetched) promise
    /// and a `Handle` that resolves when the promise settles.
    pub async fn create(&self, opts: CreateOptions) -> Result<(DurablePromise, Handle)> {
        #[cfg(feature = "payload-protection")]
        let param = self
            .transport
            .codec()
            .prepare_param(&opts.param, &opts.id)?;
        #[cfg(not(feature = "payload-protection"))]
        let param = opts.param;
        #[cfg(feature = "payload-protection")]
        self.transport.codec().validate_tags(&opts.tags)?;
        let data = PromiseCreateData {
            id: opts.id.clone(),
            timeout_at: opts.timeout_at,
            param,
            tags: opts.tags,
        };
        let resp = self.transport.send("promise.create", &data).await?;
        let promise = extract_promise(resp.data)?;
        let handle = Handle {
            promise_id: promise.id.clone(),
            transport: self.transport.clone(),
        };
        Ok((promise, handle))
    }

    /// Create a promise from a logical param value, including an explicit
    /// application null in a protected origin.
    #[cfg(feature = "payload-protection")]
    pub async fn create_logical(
        &self,
        opts: CreateOptions,
        param: &serde_json::Value,
    ) -> Result<(DurablePromise, Handle)> {
        let param = self
            .transport
            .codec()
            .prepare_logical_param(param, &opts.id)?;
        self.transport.codec().validate_tags(&opts.tags)?;
        let data = PromiseCreateData {
            id: opts.id.clone(),
            timeout_at: opts.timeout_at,
            param,
            tags: opts.tags,
        };
        let resp = self.transport.send("promise.create", &data).await?;
        let promise = extract_promise(resp.data)?;
        let handle = Handle {
            promise_id: promise.id.clone(),
            transport: self.transport.clone(),
        };
        Ok((promise, handle))
    }

    /// Get a promise by ID.
    pub async fn get(&self, id: &str) -> Result<DurablePromise> {
        let data = PromiseGetData { id: id.to_owned() };
        let resp = self.transport.send("promise.get", &data).await?;
        let promise = extract_promise(resp.data)?;
        #[cfg(feature = "payload-protection")]
        self.transport.codec().validate_tags(&promise.tags)?;
        Ok(promise)
    }

    pub(crate) async fn journal_page(&self, id: &str, batch: bool) -> Result<Vec<DurablePromise>> {
        if !batch {
            return self.get(id).await.map(|promise| vec![promise]);
        }
        let data = serde_json::json!({"id": id, "journalLimit": JOURNAL_LIMIT});
        let response = self.transport.send("promise.get", data).await?;
        let page: JournalPage =
            serde_json::from_value(response.data).map_err(ClientError::MalformedReply)?;
        if page.tail.len() >= JOURNAL_LIMIT {
            return Err(malformed_reply("journal response exceeds requested limit"));
        }
        let promises: Vec<_> = std::iter::once(page.promise).chain(page.tail).collect();
        #[cfg(feature = "payload-protection")]
        for promise in &promises {
            self.transport.codec().validate_tags(&promise.tags)?;
        }
        Ok(promises)
    }

    /// Search promises by state and a subset of tags. Read-only.
    pub async fn search(&self, opts: SearchOptions) -> Result<SearchPage> {
        let data = PromiseSearchData {
            state: opts.state,
            tags: opts.tags,
            limit: opts.limit,
            cursor: opts.cursor,
            inventory_token: opts.inventory_token,
        };
        let resp = self.transport.send("promise.search", &data).await?;
        let promises = match resp.data.get("promises") {
            Some(list) if !list.is_null() => {
                serde_json::from_value(list.clone()).map_err(ClientError::MalformedReply)?
            }
            _ => Vec::new(),
        };
        let cursor = resp
            .data
            .get("cursor")
            .and_then(|c| c.as_str())
            .filter(|c| !c.is_empty())
            .map(str::to_owned);
        let inventory_token = resp
            .data
            .get("inventoryToken")
            .and_then(|token| token.as_str())
            .filter(|token| !token.is_empty())
            .map(str::to_owned);
        let inventory_revision = extract_u64(&resp.data, "inventoryRevision");
        let inventory_count = extract_u64(&resp.data, "inventoryCount").map(|value| value as usize);
        let inventory_complete = resp
            .data
            .get("inventoryComplete")
            .and_then(|value| value.as_bool());
        Ok(SearchPage {
            promises,
            cursor,
            inventory_token,
            inventory_revision,
            inventory_count,
            inventory_complete,
        })
    }

    /// Resolve a promise with a value.
    pub async fn resolve(&self, id: &str, value: Value) -> Result<DurablePromise> {
        self.settle(id, "resolved", value).await
    }

    /// Reject a promise with a value.
    pub async fn reject(&self, id: &str, value: Value) -> Result<DurablePromise> {
        self.settle(id, "rejected", value).await
    }

    /// Resolve with the protocol's empty Value, meaning no application value.
    pub async fn resolve_empty(&self, id: &str) -> Result<DurablePromise> {
        self.settle_raw(id, "resolved", Value::default()).await
    }

    async fn settle_raw(&self, id: &str, state: &str, value: Value) -> Result<DurablePromise> {
        let data = PromiseSettleData {
            id: id.to_owned(),
            state: state.to_owned(),
            value,
        };
        let resp = self.transport.send("promise.settle", &data).await?;
        extract_promise(resp.data)
    }

    async fn settle(&self, id: &str, state: &str, value: Value) -> Result<DurablePromise> {
        #[cfg(feature = "payload-protection")]
        let value = self
            .transport
            .codec()
            .prepare_settlement(id, state, &value)?;
        let data = PromiseSettleData {
            id: id.to_owned(),
            state: state.to_owned(),
            value,
        };
        let resp = self.transport.send("promise.settle", &data).await?;
        extract_promise(resp.data)
    }
}

// ─── Handle ───────────────────────────────────────────────────────────────────────────────

/// A future-like handle that polls until the underlying promise settles.
pub struct Handle {
    promise_id: String,
    transport: std::sync::Arc<Transport>,
}

impl Handle {
    /// Wait for the promise to settle and return its value.
    ///
    /// The polling backstop runs concurrently with best-effort listener setup
    /// and delivery. The five-minute wait budget covers both paths, including
    /// in-flight reads. An already committed listener registration can outlive
    /// the local wait and is cleared when the promise settles.
    /// An interrupted effect carries the promise ID. An expired workflow
    /// returns [`ClientError::PromiseTimedOut`] separately from the wait budget.
    pub async fn await_result(self) -> Result<Value> {
        let client = PromiseClient::new(self.transport.clone());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
        let wait = async {
            tokio::select! {
                result = self.poll_result(&client) => result,
                Some(result) = self.listen_result(&client) => result,
            }
        };
        let _timer = counters::timeout();
        tokio::time::timeout_at(deadline, wait)
            .await
            .map_err(|_| ClientError::AwaitTimeout)?
    }

    async fn listen_result(&self, client: &PromiseClient) -> Option<Result<Value>> {
        let inbox = self.transport.listener_inbox(&self.promise_id);
        let mut stream = self.transport.subscribe(&inbox).await.ok()?;
        let registration = PromiseRegisterListenerData {
            awaited: self.promise_id.clone(),
            address: inbox,
        };
        let response = self
            .transport
            .send("promise.register_listener", &registration)
            .await
            .ok()?;
        if let Ok(promise) = extract_promise(response.data) {
            if let Some(result) = settled_result(&self.transport, promise) {
                return Some(result);
            }
        }

        while let Some(payload) = stream.next().await {
            let Ok(unblock) = serde_json::from_slice::<crate::wire::UnblockMsg>(&payload) else {
                continue;
            };
            if !unblock
                .data
                .promise
                .is_some_and(|promise| promise.is_settled())
            {
                continue;
            }
            match client.get(&self.promise_id).await {
                Ok(promise) => {
                    if let Some(result) = settled_result(&self.transport, promise) {
                        return Some(result);
                    }
                }
                Err(error) => return Some(Err(error)),
            }
        }
        None
    }

    async fn poll_result(&self, client: &PromiseClient) -> Result<Value> {
        let mut delay_ms = 100u64;
        let mut rng = seeded_rng();
        loop {
            let _timer = counters::sleep();
            tokio::time::sleep(jitter_half_to_full(
                std::time::Duration::from_millis(delay_ms),
                &mut rng,
            ))
            .await;
            let promise = match client.get(&self.promise_id).await {
                Ok(promise) => promise,
                Err(error) if is_retryable_wait_error(&error) => {
                    delay_ms = (delay_ms * 2).min(5_000);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if let Some(result) = settled_result(&self.transport, promise) {
                return result;
            }
            delay_ms = (delay_ms * 2).min(5_000);
        }
    }
}

fn settled_result(_transport: &Transport, promise: DurablePromise) -> Option<Result<Value>> {
    let result = match promise.state.as_str() {
        "resolved" => {
            #[cfg(feature = "payload-protection")]
            {
                _transport.codec().decode_to_clear(
                    &promise.value,
                    &promise.id,
                    Field::Value,
                    Some(Outcome::Resolved),
                    None,
                )
            }
            #[cfg(not(feature = "payload-protection"))]
            {
                Ok(promise.value)
            }
        }
        "rejected_timedout" => {
            #[cfg(feature = "payload-protection")]
            if _transport.codec().is_protected()
                && !is_lifecycle_settlement(&promise.state, &promise.value)
            {
                return Some(Err(_transport
                    .codec()
                    .decode_rejection_error(&promise.value, &promise.id)
                    .unwrap_or_else(|error| error)));
            }
            Err(ClientError::PromiseTimedOut { id: promise.id })
        }
        "rejected" | "rejected_canceled" => {
            #[cfg(feature = "payload-protection")]
            {
                if _transport.codec().is_protected() {
                    if is_lifecycle_settlement(&promise.state, &promise.value) {
                        return Some(Err(ClientError::Rejected(
                            "promise rejected: None".to_owned(),
                        )));
                    }
                    return Some(Err(_transport
                        .codec()
                        .decode_rejection_error(&promise.value, &promise.id)
                        .unwrap_or_else(|error| error)));
                }
            }
            if crate::durable::is_interrupted(&promise.value) {
                return Some(Err(ClientError::Interrupted {
                    child_id: promise.id,
                }));
            }
            match crate::error::payload_too_large_from_value(&promise.value) {
                Some(error) => Err(error),
                None => Err(ClientError::Rejected(
                    promise.value.data.unwrap_or_else(|| "rejected".to_owned()),
                )),
            }
        }
        _ => return None,
    };
    Some(result)
}

fn is_retryable_wait_error(error: &ClientError) -> bool {
    error.is_infrastructure() && !error.is_ambiguous_reply()
}

// ─── Task acquire / fulfill helpers ──────────────────────────────────────────

/// Acquire a task for the given worker PID and version.
pub async fn task_acquire(
    transport: &Transport,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
) -> Result<(crate::wire::Task, DurablePromise)> {
    task_acquire_with_declaration(transport, task_id, version, pid, ttl, &[]).await
}

/// Acquire a task while declaring the function versions this worker serves.
pub async fn task_acquire_with_declaration(
    transport: &Transport,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
    declaration: &[WorkerFunction],
) -> Result<(crate::wire::Task, DurablePromise)> {
    use crate::wire::TaskAcquireData;
    let data = TaskAcquireData {
        id: task_id.to_owned(),
        version,
        pid: pid.to_owned(),
        ttl,
        declaration: declaration.to_vec(),
    };
    let resp = transport.send("task.acquire", &data).await?;
    let task: crate::wire::Task = serde_json::from_value(
        resp.data
            .get("task")
            .cloned()
            .ok_or_else(|| malformed_reply("missing task field in task.acquire response"))?,
    )
    .map_err(ClientError::MalformedReply)?;
    let promise: DurablePromise = serde_json::from_value(
        resp.data
            .get("promise")
            .cloned()
            .ok_or_else(|| malformed_reply("missing promise field in task.acquire response"))?,
    )
    .map_err(ClientError::MalformedReply)?;
    Ok((task, promise))
}

/// The lease a worker holds on a task: the task and the version it acquired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLease {
    pub task_id: String,
    pub version: i32,
}

impl TaskLease {
    pub fn new(task_id: impl Into<String>, version: i32) -> Self {
        Self {
            task_id: task_id.into(),
            version,
        }
    }

    /// Read a refused task-scoped call as this lease being lost.
    ///
    /// The server answers 409 to a task-scoped call only when the task is no
    /// longer acquired at this version or its promise is no longer pending.
    pub fn classify(&self, error: ClientError) -> ClientError {
        match error {
            ClientError::ServerError { code: 409, .. } => ClientError::LeaseLost(self.clone()),
            other => other,
        }
    }
}

impl std::fmt::Display for TaskLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "task {} at version {}", self.task_id, self.version)
    }
}

/// Release a task back to `pending` so the server re-enqueues it for retry.
pub async fn task_release(
    transport: &Transport,
    task_id: &str,
    version: i32,
) -> crate::error::Result<()> {
    task_release_with_retry(transport, task_id, version, None).await
}

/// Release a task, optionally committing one application retry decision.
///
/// A decision is encoded on the wire only when the engine advertised
/// `task.retry_accounting.v1`; the caller owns that capability decision.
pub async fn task_release_with_retry(
    transport: &Transport,
    task_id: &str,
    version: i32,
    retry: Option<crate::wire::TaskRetryDecision>,
) -> crate::error::Result<()> {
    use crate::wire::TaskReleaseData;
    let data = TaskReleaseData {
        id: task_id.to_owned(),
        version,
        retry,
    };
    transport
        .send("task.release", &data)
        .await
        .map_err(|e| TaskLease::new(task_id, version).classify(e))
        .and_then(|resp| {
            if resp.data.is_object() {
                Ok(())
            } else {
                Err(malformed_reply("task.release reply data is not an object"))
            }
        })?;
    Ok(())
}

/// Send a batch heartbeat to renew leases for multiple in-flight tasks.
pub async fn task_heartbeat(
    transport: &Transport,
    pid: &str,
    tasks: Vec<crate::wire::HeartbeatItem>,
) -> crate::error::Result<()> {
    task_heartbeat_with_cancellations(transport, pid, tasks)
        .await
        .map(|_| ())
}

/// Send a batch heartbeat and return any cancellation notices for the leases
/// this worker holds.
pub async fn task_heartbeat_with_cancellations(
    transport: &Transport,
    pid: &str,
    tasks: Vec<crate::wire::HeartbeatItem>,
) -> crate::error::Result<Vec<crate::cancellation::CancellationNotice>> {
    use crate::wire::TaskHeartbeatData;
    let data = TaskHeartbeatData {
        pid: pid.to_owned(),
        tasks,
    };
    let resp = transport.send("task.heartbeat", &data).await?;
    if !resp.data.is_object() {
        return Err(malformed_reply(
            "task.heartbeat reply data is not an object",
        ));
    }
    let notices = resp
        .data
        .get("cancellations")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    serde_json::from_value(notices).map_err(ClientError::MalformedReply)
}

/// Fulfill a task by settling its root promise.
pub async fn task_fulfill(
    transport: &Transport,
    task_id: &str,
    version: i32,
    state: &str,
    value: Value,
) -> Result<DurablePromise> {
    use crate::wire::TaskFulfillData;
    #[cfg(feature = "payload-protection")]
    let value = transport
        .codec()
        .prepare_settlement(task_id, state, &value)?;
    let settle = PromiseSettleData {
        id: task_id.to_owned(),
        state: state.to_owned(),
        value,
    };
    let action = SubEnvelope {
        kind: "promise.settle",
        head: transport.make_head(),
        data: settle,
    };
    let data = TaskFulfillData {
        id: task_id,
        version,
        action,
    };
    let mut attempt = 0u32;
    let mut rng = seeded_rng();
    let resp = loop {
        match transport.send("task.fulfill", &data).await {
            Err(ClientError::ServerError { code: 503, .. })
                if attempt < FULFILL_UNAVAILABLE_RETRIES =>
            {
                attempt += 1;
                let _timer = counters::sleep();
                tokio::time::sleep(jitter_full_to_double(
                    std::time::Duration::from_millis(50 << attempt),
                    &mut rng,
                ))
                .await;
            }
            other => break other.map_err(|e| TaskLease::new(task_id, version).classify(e))?,
        }
    };
    extract_promise(resp.data)
}

/// The server answers 503 when concurrent writers exhaust its state retries;
/// nothing was persisted, so settling again is safe.
const FULFILL_UNAVAILABLE_RETRIES: u32 = 5;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_retries_only_unambiguous_infrastructure_errors() {
        assert!(is_retryable_wait_error(&ClientError::NetworkError(
            anyhow::anyhow!("connection closed")
        )));
        assert!(is_retryable_wait_error(&ClientError::ServerError {
            code: 503,
            message: "unavailable".to_owned()
        }));
        assert!(!is_retryable_wait_error(&ClientError::ServerError {
            code: 404,
            message: "missing".to_owned()
        }));
        assert!(!is_retryable_wait_error(&ClientError::MalformedReply(
            serde_json::from_str::<serde_json::Value>("{{").unwrap_err()
        )));
    }
}
