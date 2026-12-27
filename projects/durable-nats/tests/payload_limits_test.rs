//! Request-side payload limits for the NATS and Connect-RPC transports.
//!
//! The offline tests pin the deterministic envelope overhead and the
//! broker-derived state budget. Ignored live tests bisect the actual
//! transport and persistence boundaries against disposable NATS brokers.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::HeaderMap;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{execute_request_with_io, ExecuteError, ExecuteOptions, PipelineIo};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::state_blob::{
    check_state_budget, parse_manifest, save_at_key, save_origin, BlobEntry, BlobKv, NatsBlobKv,
};
use durable_nats::store::{
    Cache, CacheEntry, OriginState, PayloadLimit, StoreError, StoredPromise,
};
use futures::{FutureExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, Mount, WaitFor},
    ContainerAsync, GenericImage, ImageExt,
};
use tokio::process::{Child, Command};
use trogon_nats::test_support::{published_port, start_tied};

const DEFAULT_MAX_PAYLOAD: usize = 1024 * 1024;
const SMALL_MAX_PAYLOAD: usize = 32 * 1024;
const CONNECT_BODY_LIMIT: usize = 4 * 1024 * 1024;
const STATE_WRITE_OVERHEAD: usize = 256;
const NATS_WIRE_OVERHEAD: usize = 65;
const SAMPLE_RAW_BYTES: usize = 1024;
const SAMPLE_ORIGIN: &str = "payload-limits-sample-origin";
const SAMPLE_ID: &str = "payload-limits-sample-id";
const FAR_TIMEOUT_AT: i64 = 4_000_000_000_000;
const FIXED_NOW: i64 = 1_700_000_000_000;
const TARGET_TAG: &str = "nats://workers/payload-limits";
const CORR_ID: &str = "0123456789abcdef0123456789abcdef";
const FIXTURE_PATH: &str = "tests/fixtures/payload-limits/measurements.json";
/// The random outbox lease owner is a decimal `u64` stored on every outbox
/// entry. A near-limit `task.fence` has three outbox entries, so its serialized
/// state size, and therefore the raw boundary, can move by a few bytes between
/// probes.
const STATE_BOUNDARY_TOLERANCE: usize = 64;
/// Live payload probes create many pending targeted tasks and never run a
/// worker to acquire them. A short retry TTL makes every accepted ~1 MiB origin
/// re-arm a task timeout and rewrite its state continuously, flooding the
/// single partition consumer and delaying later replies. Keep those timers
/// dormant for the test.
const LIVE_RETRY_TTL_MS: &str = "3600000";
/// Generous so a loaded host can deliver a slow engine reply without the test
/// mistaking it for a refusal. A real timeout fails as a timeout.
const NATS_REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const HTTP_REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const NATS_RECONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// After a flush error, give the async event callback time to record the server
/// error or disconnect before calling the failure indeterminate.
const NATS_FLUSH_FAILURE_GRACE: Duration = Duration::from_secs(5);

static NEXT_PROBE: AtomicUsize = AtomicUsize::new(1);
static FIXTURE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Door {
    Nats,
    Http,
}

impl Door {
    fn as_str(self) -> &'static str {
        match self {
            Door::Nats => "nats",
            Door::Http => "http",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mutation {
    PromiseCreate,
    PromiseSettleResolved,
    PromiseSettleRejected,
    TaskCreate,
    TaskFulfillResolved,
    TaskFulfillRejected,
    TaskFenceCreate,
    TaskFenceSettleResolved,
    TaskFenceSettleRejected,
    ScheduleCreate,
}

impl Mutation {
    const ALL: [Mutation; 10] = [
        Mutation::PromiseCreate,
        Mutation::PromiseSettleResolved,
        Mutation::PromiseSettleRejected,
        Mutation::TaskCreate,
        Mutation::TaskFulfillResolved,
        Mutation::TaskFulfillRejected,
        Mutation::TaskFenceCreate,
        Mutation::TaskFenceSettleResolved,
        Mutation::TaskFenceSettleRejected,
        Mutation::ScheduleCreate,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Mutation::PromiseCreate => "promise.create param",
            Mutation::PromiseSettleResolved => "promise.settle resolved value",
            Mutation::PromiseSettleRejected => "promise.settle rejected value",
            Mutation::TaskCreate => "task.create child param",
            Mutation::TaskFulfillResolved => "task.fulfill resolved value",
            Mutation::TaskFulfillRejected => "task.fulfill rejected value",
            Mutation::TaskFenceCreate => "task.fence promise.create param",
            Mutation::TaskFenceSettleResolved => "task.fence promise.settle resolved value",
            Mutation::TaskFenceSettleRejected => "task.fence promise.settle rejected value",
            Mutation::ScheduleCreate => "schedule.create promiseParam",
        }
    }

    fn target(self) -> Target {
        match self {
            Mutation::PromiseCreate
            | Mutation::PromiseSettleResolved
            | Mutation::PromiseSettleRejected => Target::Promise {
                id: TargetId::Main,
                field: PromiseField::ParamOrValue,
            },
            Mutation::TaskCreate
            | Mutation::TaskFulfillResolved
            | Mutation::TaskFulfillRejected => Target::Promise {
                id: TargetId::Main,
                field: PromiseField::ParamOrValue,
            },
            Mutation::TaskFenceCreate
            | Mutation::TaskFenceSettleResolved
            | Mutation::TaskFenceSettleRejected => Target::Promise {
                id: TargetId::Child,
                field: PromiseField::ParamOrValue,
            },
            Mutation::ScheduleCreate => Target::Schedule,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetId {
    Main,
    Child,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromiseField {
    ParamOrValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Promise { id: TargetId, field: PromiseField },
    Schedule,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Fixture {
    version: u32,
    sample_raw_bytes: usize,
    sample_origin: String,
    sample_id: String,
    state_write_overhead: usize,
    connect_body_limit: usize,
    brokers: Vec<BrokerFixture>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BrokerFixture {
    name: String,
    max_payload: usize,
    state_limit: usize,
    transport: TransportFixture,
    mutations: Vec<MutationFixture>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TransportFixture {
    nats_wire_overhead: usize,
    nats_max_engine_visible_raw_bytes: usize,
    nats_max_engine_visible_encoded_bytes: usize,
    nats_min_transport_refused_raw_bytes: usize,
    nats_min_transport_refused_encoded_bytes: usize,
    nats_refusal: String,
    http_max_engine_visible_raw_bytes: usize,
    http_max_engine_visible_encoded_bytes: usize,
    http_min_transport_refused_raw_bytes: usize,
    http_min_transport_refused_encoded_bytes: usize,
    http_refusal: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MutationFixture {
    mutation: String,
    nats: LimitFixture,
    http: LimitFixture,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LimitFixture {
    sample_encoded_bytes: usize,
    largest_accepted_raw_bytes: usize,
    largest_accepted_encoded_bytes: usize,
    smallest_refused_raw_bytes: usize,
    smallest_refused_encoded_bytes: usize,
    refusal: String,
    state_changed_on_refusal: bool,
    read_same_transport: bool,
    read_other_transport: bool,
    natural_chunked: bool,
    read_after_host_metadata_chunk: bool,
}

#[derive(Debug, Clone)]
struct AcceptedRecord {
    mutation: Mutation,
    origin: String,
    id: String,
    child_id: String,
}

#[derive(Debug, Clone)]
struct AcceptedCase {
    raw_len: usize,
    origin: String,
    id: String,
    child_id: String,
    raw: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Observed {
    accepted: bool,
    transport_visible: bool,
    status: Option<i64>,
    kind: String,
    message: String,
}

impl Observed {
    fn refused_kind(&self) -> String {
        if !self.transport_visible {
            return "transport".to_owned();
        }
        if self.kind.is_empty() {
            format!("status_{}", self.status.unwrap_or_default())
        } else {
            self.kind.clone()
        }
    }
}

#[derive(Clone)]
struct BrokerEvents {
    inner: Arc<BrokerEventsInner>,
}

struct BrokerEventsInner {
    events: Mutex<Vec<async_nats::Event>>,
    version: tokio::sync::watch::Sender<u64>,
}

impl BrokerEvents {
    fn new() -> Self {
        let (version, _) = tokio::sync::watch::channel(0);
        Self {
            inner: Arc::new(BrokerEventsInner {
                events: Mutex::new(Vec::new()),
                version,
            }),
        }
    }

    fn record(&self, event: async_nats::Event) {
        self.inner.events.lock().unwrap().push(event);
        let next = *self.inner.version.borrow() + 1;
        self.inner.version.send_replace(next);
    }

    fn mark(&self) -> usize {
        self.inner.events.lock().unwrap().len()
    }

    fn snapshot_since(&self, mark: usize) -> (Vec<async_nats::Event>, usize) {
        let events = self.inner.events.lock().unwrap();
        (events[mark..].to_vec(), events.len())
    }

    async fn wait_past(&self, seen: usize) {
        let mut version = self.inner.version.subscribe();
        loop {
            if self.inner.events.lock().unwrap().len() > seen {
                return;
            }
            if version.changed().await.is_err() {
                return;
            }
        }
    }

    async fn wait_reconnected_after(&self, mark: usize) {
        let mut version = self.inner.version.subscribe();
        loop {
            {
                let events = self.inner.events.lock().unwrap();
                let tail = &events[mark..];
                let reconnected = tail
                    .iter()
                    .rposition(|event| {
                        matches!(
                            event,
                            async_nats::Event::Disconnected | async_nats::Event::Closed
                        )
                    })
                    .is_some_and(|index| {
                        tail[index + 1..]
                            .iter()
                            .any(|event| matches!(event, async_nats::Event::Connected))
                    });
                if reconnected {
                    return;
                }
            }
            if version.changed().await.is_err() {
                return;
            }
        }
    }
}

#[derive(Clone)]
struct NatsProbe {
    client: async_nats::Client,
    events: BrokerEvents,
}

impl Deref for NatsProbe {
    type Target = async_nats::Client;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NatsProbeDisposition {
    Pending,
    ReplyReady,
    BrokerRefused,
    TransportLost,
}

/// Classify the events seen since a NATS publish started. A disconnect alone is
/// not payload evidence: an in-limit publish lost to a transient network drop or
/// broker restart is an indeterminate transport loss, not a measured limit.
/// Only an explicit maximum-payload server error or an independently measured
/// HPUB body (headers plus payload) above the broker's negotiated limit counts
/// as a payload refusal. A buffered reply always wins over transport events.
fn nats_probe_disposition(
    events: &[async_nats::Event],
    observed_hpub_bytes: usize,
    max_payload: usize,
    reply_ready: bool,
) -> NatsProbeDisposition {
    if reply_ready {
        return NatsProbeDisposition::ReplyReady;
    }
    for event in events {
        match event {
            async_nats::Event::ServerError(async_nats::ServerError::Other(message))
                if message.to_ascii_lowercase().contains("maximum payload") =>
            {
                return NatsProbeDisposition::BrokerRefused;
            }
            async_nats::Event::ServerError(_) | async_nats::Event::ClientError(_) => {
                return NatsProbeDisposition::TransportLost;
            }
            _ => {}
        }
    }
    let disconnected = events.iter().any(|event| {
        matches!(
            event,
            async_nats::Event::Disconnected | async_nats::Event::Closed
        )
    });
    if !disconnected {
        return NatsProbeDisposition::Pending;
    }
    if max_payload > 0 && observed_hpub_bytes > max_payload {
        NatsProbeDisposition::BrokerRefused
    } else {
        NatsProbeDisposition::TransportLost
    }
}

/// Broker-visible HPUB body size: serialized header block plus payload.
fn nats_headers_size(headers: &HeaderMap) -> usize {
    let mut size = "NATS/1.0\r\n".len();
    for (name, values) in headers.iter() {
        for value in values {
            let name: &str = name.as_ref();
            size += name.len() + ": ".len() + value.as_str().len() + "\r\n".len();
        }
    }
    size + "\r\n".len()
}

fn nats_reply_observed(message: &async_nats::Message) -> Observed {
    let body: Value = serde_json::from_slice(&message.payload).unwrap_or(Value::Null);
    let status = status_of(&body);
    Observed {
        accepted: status == Some(200),
        transport_visible: true,
        status,
        kind: body["code"].as_str().unwrap_or("").to_owned(),
        message: message_of(&body),
    }
}

async fn wait_after_broker_refusal(
    nc: &NatsProbe,
    mark: usize,
    encoded_bytes: usize,
    origin: &str,
) {
    if tokio::time::timeout(
        NATS_RECONNECT_TIMEOUT,
        nc.events.wait_reconnected_after(mark),
    )
    .await
    .is_err()
    {
        panic!(
            "NATS client did not reconnect after broker refusal for {encoded_bytes} encoded request bytes (origin {origin})"
        );
    }
}

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH)
}

fn load_fixture() -> Fixture {
    let bytes = std::fs::read(fixture_path()).expect("read payload-limits fixture");
    serde_json::from_slice(&bytes).expect("parse payload-limits fixture")
}

fn value_data(raw: &[u8]) -> String {
    STANDARD.encode(raw)
}

fn envelope(kind: &str, origin: &str, data: Value) -> Value {
    json!({
        "kind": kind,
        "head": {
            "corrId": CORR_ID,
            "version": VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    })
}

fn action_envelope(kind: &str, origin: &str, data: Value) -> Value {
    json!({
        "kind": kind,
        "head": {
            "corrId": CORR_ID,
            "version": VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    })
}

fn promise_create_data(id: &str, raw: &[u8]) -> Value {
    json!({
        "id": id,
        "timeoutAt": FAR_TIMEOUT_AT,
        "param": {"data": value_data(raw)},
        "tags": {},
    })
}

fn child_create_action(origin: &str, id: &str, raw: &[u8]) -> Value {
    action_envelope(
        "promise.create",
        origin,
        json!({
            "id": id,
            "timeoutAt": FAR_TIMEOUT_AT,
            "param": {"data": value_data(raw)},
            "tags": {"workflow:target": TARGET_TAG},
        }),
    )
}

fn nats_request(mutation: Mutation, origin: &str, id: &str, child_id: &str, raw: &[u8]) -> Vec<u8> {
    let request = match mutation {
        Mutation::PromiseCreate => envelope("promise.create", origin, promise_create_data(id, raw)),
        Mutation::PromiseSettleResolved | Mutation::PromiseSettleRejected => {
            let state = if mutation == Mutation::PromiseSettleRejected {
                "rejected"
            } else {
                "resolved"
            };
            envelope(
                "promise.settle",
                origin,
                json!({"id": id, "state": state, "value": {"data": value_data(raw)}}),
            )
        }
        Mutation::TaskCreate => envelope(
            "task.create",
            origin,
            json!({
                "pid": "payload-worker",
                "ttl": 60_000,
                "action": child_create_action(origin, id, raw),
            }),
        ),
        Mutation::TaskFulfillResolved | Mutation::TaskFulfillRejected => {
            let state = if mutation == Mutation::TaskFulfillRejected {
                "rejected"
            } else {
                "resolved"
            };
            envelope(
                "task.fulfill",
                origin,
                json!({
                    "id": id,
                    "version": 1,
                    "action": action_envelope(
                        "promise.settle",
                        origin,
                        json!({"id": id, "state": state, "value": {"data": value_data(raw)}}),
                    ),
                }),
            )
        }
        Mutation::TaskFenceCreate => envelope(
            "task.fence",
            origin,
            json!({
                "id": id,
                "version": 1,
                "action": child_create_action(origin, child_id, raw),
            }),
        ),
        Mutation::TaskFenceSettleResolved | Mutation::TaskFenceSettleRejected => {
            let state = if mutation == Mutation::TaskFenceSettleRejected {
                "rejected"
            } else {
                "resolved"
            };
            envelope(
                "task.fence",
                origin,
                json!({
                    "id": id,
                    "version": 1,
                    "action": action_envelope(
                        "promise.settle",
                        origin,
                        json!({"id": child_id, "state": state, "value": {"data": value_data(raw)}}),
                    ),
                }),
            )
        }
        Mutation::ScheduleCreate => envelope(
            "schedule.create",
            origin,
            json!({
                "id": id,
                "cron": "0 * * * *",
                "promiseId": "scheduled-run",
                "promiseTimeout": 60_000,
                "promiseParam": {"data": value_data(raw)},
                "promiseTags": {},
            }),
        ),
    };
    serde_json::to_vec(&request).expect("serialize NATS request")
}

fn http_request(mutation: Mutation, origin: &str, id: &str, child_id: &str, raw: &[u8]) -> Vec<u8> {
    let body = match mutation {
        Mutation::PromiseCreate => json!({
            "origin": origin,
            "id": id,
            "timeoutAt": FAR_TIMEOUT_AT,
            "param": {"data": value_data(raw)},
            "tags": {},
        }),
        Mutation::PromiseSettleResolved | Mutation::PromiseSettleRejected => {
            let state = if mutation == Mutation::PromiseSettleRejected {
                "rejected"
            } else {
                "resolved"
            };
            json!({
                "origin": origin,
                "id": id,
                "state": state,
                "value": {"data": value_data(raw)},
            })
        }
        Mutation::TaskCreate => json!({
            "origin": origin,
            "pid": "payload-worker",
            "ttl": 60_000,
            "action": {
                "promiseId": id,
                "promiseTimeoutAt": FAR_TIMEOUT_AT,
                "promiseParam": {"data": value_data(raw)},
                "promiseTags": {"workflow:target": TARGET_TAG},
            },
        }),
        Mutation::TaskFulfillResolved | Mutation::TaskFulfillRejected => {
            let state = if mutation == Mutation::TaskFulfillRejected {
                "rejected"
            } else {
                "resolved"
            };
            json!({
                "origin": origin,
                "id": id,
                "version": 1,
                "action": {"promiseState": state, "promiseValue": {"data": value_data(raw)}},
            })
        }
        Mutation::TaskFenceCreate => json!({
            "origin": origin,
            "id": id,
            "version": 1,
            "action": {
                "kind": "TASK_FENCE_KIND_PROMISE_CREATE",
                "promiseId": child_id,
                "promiseTimeoutAt": FAR_TIMEOUT_AT,
                "promiseParam": {"data": value_data(raw)},
                "promiseTags": {"workflow:target": TARGET_TAG},
            },
        }),
        Mutation::TaskFenceSettleResolved | Mutation::TaskFenceSettleRejected => {
            let state = if mutation == Mutation::TaskFenceSettleRejected {
                "rejected"
            } else {
                "resolved"
            };
            json!({
                "origin": origin,
                "id": id,
                "version": 1,
                "action": {
                    "kind": "TASK_FENCE_KIND_PROMISE_SETTLE",
                    "promiseId": child_id,
                    "promiseState": state,
                    "promiseValue": {"data": value_data(raw)},
                },
            })
        }
        Mutation::ScheduleCreate => json!({
            "origin": origin,
            "id": id,
            "cron": "0 * * * *",
            "promiseId": "scheduled-run",
            "promiseTimeout": 60_000,
            "promiseParam": {"data": value_data(raw)},
            "promiseTags": {},
        }),
    };
    serde_json::to_vec(&body).expect("serialize HTTP request")
}

fn encoded_request(
    door: Door,
    mutation: Mutation,
    origin: &str,
    id: &str,
    child_id: &str,
    raw: &[u8],
) -> Vec<u8> {
    match door {
        Door::Nats => nats_request(mutation, origin, id, child_id, raw),
        Door::Http => http_request(mutation, origin, id, child_id, raw),
    }
}

fn probe_names(mutation: Mutation, door: Door) -> (String, String, String) {
    let sequence = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
    let case = format!("{:?}-{}", mutation, door.as_str());
    (
        format!("pl-{case}-{sequence:08}"),
        format!("p-{sequence:08}"),
        format!("c-{sequence:08}"),
    )
}

fn status_of(body: &Value) -> Option<i64> {
    body["head"]["status"].as_i64()
}

fn message_of(body: &Value) -> String {
    body["data"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| body["message"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

async fn nats_request_once(
    nc: &NatsProbe,
    origin: &str,
    bytes: Vec<u8>,
    reply_timeout: Duration,
) -> Observed {
    let subject = durable_nats::stream::publish_subject(origin);
    let inbox = nc.new_inbox();
    let mut replies = nc.subscribe(inbox.clone()).await.expect("subscribe inbox");
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let encoded_bytes = bytes.len();
    let observed_hpub_bytes = encoded_bytes + nats_headers_size(&headers);
    let max_payload = nc.server_info().max_payload;
    let mark = nc.events.mark();
    if let Err(error) = nc
        .publish_with_headers(subject, headers, bytes.into())
        .await
    {
        panic!("NATS publish failed for {encoded_bytes} encoded request bytes (origin {origin}): {error}");
    }
    let broker_refusal = Observed {
        accepted: false,
        transport_visible: false,
        status: None,
        kind: "broker_refusal".to_owned(),
        message: format!("no engine reply for {encoded_bytes} encoded request bytes"),
    };
    let flush_error = nc.flush().await.err().map(|error| error.to_string());
    let deadline = tokio::time::Instant::now() + reply_timeout;
    let flush_deadline = flush_error
        .as_ref()
        .map(|_| tokio::time::Instant::now() + NATS_FLUSH_FAILURE_GRACE);
    loop {
        match replies.next().now_or_never() {
            Some(Some(message)) => return nats_reply_observed(&message),
            Some(None) => panic!(
                "NATS reply subscription closed before a reply for {encoded_bytes} encoded request bytes (origin {origin})"
            ),
            None => {}
        }
        let (events, seen) = nc.events.snapshot_since(mark);
        match nats_probe_disposition(&events, observed_hpub_bytes, max_payload, false) {
            NatsProbeDisposition::Pending => {}
            NatsProbeDisposition::ReplyReady => unreachable!("reply checked above"),
            NatsProbeDisposition::BrokerRefused => {
                wait_after_broker_refusal(nc, mark, encoded_bytes, origin).await;
                return broker_refusal;
            }
            NatsProbeDisposition::TransportLost => {
                let flush = flush_error
                    .as_deref()
                    .map(|error| format!("; flush error: {error}"))
                    .unwrap_or_default();
                panic!(
                    "indeterminate NATS transport loss for {encoded_bytes} encoded request bytes (origin {origin}, HPUB body {observed_hpub_bytes} bytes, broker limit {max_payload}){flush}"
                );
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            panic!(
                "NATS engine reply timed out after {reply_timeout:?} for {encoded_bytes} encoded request bytes (origin {origin})"
            );
        }
        if let (Some(flush_deadline), Some(error)) = (flush_deadline, &flush_error) {
            if now >= flush_deadline {
                panic!("NATS flush failed for {encoded_bytes} encoded request bytes (origin {origin}): {error}");
            }
        }
        let wake_at =
            flush_deadline.map_or(deadline, |flush_deadline| flush_deadline.min(deadline));
        let remaining = wake_at.saturating_duration_since(now);
        tokio::select! {
            biased;
            message = replies.next() => {
                let message = match message {
                    Some(message) => message,
                    None => panic!(
                        "NATS reply subscription closed before a reply for {encoded_bytes} encoded request bytes (origin {origin})"
                    ),
                };
                return nats_reply_observed(&message);
            }
            _ = nc.events.wait_past(seen) => {}
            _ = tokio::time::sleep(remaining) => {}
        }
    }
}

async fn http_request_once(
    client: &reqwest::Client,
    addr: std::net::SocketAddr,
    path: &str,
    bytes: Vec<u8>,
) -> Observed {
    let encoded_bytes = bytes.len();
    let response = client
        .post(format!("http://{addr}/durable_nats.v1.{path}"))
        .header("content-type", "application/json")
        .body(bytes)
        .send()
        .await;
    match response {
        Err(error) => {
            panic!("HTTP request failed for {encoded_bytes} encoded request bytes: {error}")
        }
        Ok(response) => {
            let status = response.status().as_u16() as i64;
            let raw = response.bytes().await.unwrap_or_default();
            let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            let message = message_of(&body);
            let kind = body["code"].as_str().unwrap_or("").to_owned();
            Observed {
                accepted: status == 200 && body.get("code").is_none(),
                transport_visible: true,
                status: Some(status),
                kind,
                message: if message.is_empty() && body.is_null() {
                    format!("non-JSON response to {encoded_bytes} encoded request bytes")
                } else {
                    message
                },
            }
        }
    }
}

fn mutation_path(mutation: Mutation) -> &'static str {
    match mutation {
        Mutation::PromiseCreate => "PromiseService/Create",
        Mutation::PromiseSettleResolved | Mutation::PromiseSettleRejected => {
            "PromiseService/Settle"
        }
        Mutation::TaskCreate => "TaskService/Create",
        Mutation::TaskFulfillResolved | Mutation::TaskFulfillRejected => "TaskService/Fulfill",
        Mutation::TaskFenceCreate
        | Mutation::TaskFenceSettleResolved
        | Mutation::TaskFenceSettleRejected => "TaskService/Fence",
        Mutation::ScheduleCreate => "ScheduleService/Create",
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_mutation(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    mutation: Mutation,
    origin: &str,
    id: &str,
    child_id: &str,
    raw: &[u8],
) -> Observed {
    let bytes = encoded_request(door, mutation, origin, id, child_id, raw);
    match door {
        Door::Nats => nats_request_once(nc, origin, bytes, NATS_REPLY_TIMEOUT).await,
        Door::Http => http_request_once(client, http_addr, mutation_path(mutation), bytes).await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn setup_mutation(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    mutation: Mutation,
    origin: &str,
    id: &str,
    child_id: &str,
) {
    let setup: &[Mutation] = match mutation {
        Mutation::PromiseCreate | Mutation::TaskCreate | Mutation::ScheduleCreate => &[],
        Mutation::PromiseSettleResolved | Mutation::PromiseSettleRejected => {
            &[Mutation::PromiseCreate]
        }
        Mutation::TaskFulfillResolved | Mutation::TaskFulfillRejected => &[Mutation::TaskCreate],
        Mutation::TaskFenceCreate => &[Mutation::TaskCreate],
        Mutation::TaskFenceSettleResolved | Mutation::TaskFenceSettleRejected => {
            &[Mutation::TaskCreate, Mutation::PromiseCreate]
        }
    };
    for step in setup {
        let observed = match step {
            Mutation::PromiseCreate
                if matches!(
                    mutation,
                    Mutation::TaskFenceSettleResolved | Mutation::TaskFenceSettleRejected
                ) =>
            {
                send_mutation(
                    door, nc, client, http_addr, *step, origin, child_id, child_id, b"",
                )
                .await
            }
            _ => {
                send_mutation(
                    door, nc, client, http_addr, *step, origin, id, child_id, b"",
                )
                .await
            }
        };
        assert!(
            observed.accepted,
            "setup {step:?} for {mutation:?} failed on {}: status={:?} kind={} message={}",
            door.as_str(),
            observed.status,
            observed.kind,
            observed.message
        );
    }
}

async fn probe_mutation(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    mutation: Mutation,
    raw_len: usize,
) -> (Observed, String, String, String) {
    let (origin, id, child_id) = probe_names(mutation, door);
    setup_mutation(
        door, nc, client, http_addr, mutation, &origin, &id, &child_id,
    )
    .await;
    let raw = vec![b'x'; raw_len];
    let observed = send_mutation(
        door, nc, client, http_addr, mutation, &origin, &id, &child_id, &raw,
    )
    .await;
    (observed, origin, id, child_id)
}

async fn bisect_mutation(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    mutation: Mutation,
    max_payload: usize,
) -> (usize, usize) {
    let mut low = 0usize;
    let mut high = max_payload;
    let (first, _, _, _) = probe_mutation(door, nc, client, http_addr, mutation, low).await;
    assert!(
        first.accepted,
        "zero-length value must be accepted for {mutation:?} on {}: {}",
        door.as_str(),
        first.message
    );
    let (last, _, _, _) = probe_mutation(door, nc, client, http_addr, mutation, high).await;
    assert!(
        !last.accepted,
        "upper bound must be refused for {mutation:?} on {}",
        door.as_str()
    );
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        let (observed, _, _, _) = probe_mutation(door, nc, client, http_addr, mutation, mid).await;
        if observed.accepted {
            low = mid;
        } else {
            high = mid;
        }
    }
    (low, high)
}

async fn force_host_metadata_chunk(
    kv: &async_nats::jetstream::kv::Store,
    origin: &str,
    max_payload: usize,
) -> anyhow::Result<bool> {
    let entry = kv
        .entry(durable_nats::store::kv_key(origin))
        .await?
        .ok_or_else(|| anyhow::anyhow!("state missing for {origin}"))?;
    let (state, revision) = if parse_manifest(&entry.value)?.is_some() {
        durable_nats::store::load_state_direct(kv, origin)
            .await?
            .ok_or_else(|| anyhow::anyhow!("chunked state missing for {origin}"))?
    } else {
        (serde_json::from_slice(&entry.value)?, entry.revision)
    };
    let mut value = serde_json::to_value(&state)?;
    value["timeout_namespace"] = json!({
        "legacy": {
            "after": {
                "kind": "promise",
                "id": "h".repeat(max_payload),
            }
        }
    });
    let state: OriginState = serde_json::from_value(value)?;
    let io = NatsBlobKv { kv };
    save_origin(
        &io,
        origin,
        &state,
        revision,
        PayloadLimit::from_max_payload(max_payload),
    )
    .await?;
    let root = kv
        .entry(durable_nats::store::kv_key(origin))
        .await?
        .ok_or_else(|| anyhow::anyhow!("chunked root missing for {origin}"))?;
    Ok(parse_manifest(&root.value)?.is_some())
}

async fn root_value(kv: &async_nats::jetstream::kv::Store, origin: &str) -> Option<Vec<u8>> {
    kv.entry(durable_nats::store::kv_key(origin))
        .await
        .ok()
        .flatten()
        .map(|entry| entry.value.to_vec())
}

async fn stable_root_value(kv: &async_nats::jetstream::kv::Store, origin: &str) -> Option<Vec<u8>> {
    let mut previous = root_value(kv, origin).await;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let current = root_value(kv, origin).await;
        if current == previous {
            return current;
        }
        previous = current;
    }
    previous
}

async fn probe_refusal_once(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    kv: &async_nats::jetstream::kv::Store,
    mutation: Mutation,
    raw_len: usize,
) -> (Observed, bool, String, String, String) {
    let (origin, id, child_id) = probe_names(mutation, door);
    setup_mutation(
        door, nc, client, http_addr, mutation, &origin, &id, &child_id,
    )
    .await;
    let before = stable_root_value(kv, &origin).await;
    let raw = vec![b'x'; raw_len];
    let observed = send_mutation(
        door, nc, client, http_addr, mutation, &origin, &id, &child_id, &raw,
    )
    .await;
    let after = stable_root_value(kv, &origin).await;
    let unchanged = before == after;
    (observed, unchanged, origin, id, child_id)
}

async fn materialize_refused(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    kv: &async_nats::jetstream::kv::Store,
    mutation: Mutation,
    mut raw_len: usize,
) -> (usize, Observed) {
    for _ in 0..64 {
        let (observed, unchanged, _, _, _) =
            probe_refusal_once(door, nc, client, http_addr, kv, mutation, raw_len).await;
        if !observed.accepted {
            assert_state_refusal(&observed, door, mutation);
            assert!(
                unchanged,
                "refused {} on {} changed origin state",
                mutation.as_str(),
                door.as_str()
            );
            return (raw_len, observed);
        }
        raw_len += 1;
    }
    panic!(
        "could not materialize refused {} on {}",
        mutation.as_str(),
        door.as_str()
    );
}

async fn materialize_accepted(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    mutation: Mutation,
    mut raw_len: usize,
) -> AcceptedCase {
    for _ in 0..64 {
        let (origin, id, child_id) = probe_names(mutation, door);
        setup_mutation(
            door, nc, client, http_addr, mutation, &origin, &id, &child_id,
        )
        .await;
        let raw = vec![b'x'; raw_len];
        let observed = send_mutation(
            door, nc, client, http_addr, mutation, &origin, &id, &child_id, &raw,
        )
        .await;
        if observed.accepted {
            return AcceptedCase {
                raw_len,
                origin,
                id,
                child_id,
                raw,
            };
        }
        raw_len = raw_len.saturating_sub(1);
    }
    panic!(
        "could not materialize accepted {} on {}",
        mutation.as_str(),
        door.as_str()
    );
}

#[allow(clippy::too_many_arguments)]
async fn close_boundary(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    kv: &async_nats::jetstream::kv::Store,
    mutation: Mutation,
    mut accepted: AcceptedCase,
    mut refused_raw: usize,
    mut refused: Observed,
) -> (AcceptedCase, usize, Observed) {
    let mut trial_len = accepted.raw_len + 1;
    while trial_len < refused_raw {
        let (observed, unchanged, origin, id, child_id) =
            probe_refusal_once(door, nc, client, http_addr, kv, mutation, trial_len).await;
        if observed.accepted {
            accepted = AcceptedCase {
                raw_len: trial_len,
                origin,
                id,
                child_id,
                raw: vec![b'x'; trial_len],
            };
        } else {
            assert_state_refusal(&observed, door, mutation);
            assert!(
                unchanged,
                "refused {} on {} changed origin state",
                mutation.as_str(),
                door.as_str()
            );
            refused_raw = trial_len;
            refused = observed;
            break;
        }
        trial_len += 1;
    }
    (accepted, refused_raw, refused)
}

fn assert_state_refusal(observed: &Observed, door: Door, mutation: Mutation) {
    assert_eq!(
        observed.status,
        Some(400),
        "{} {} refusal status",
        mutation.as_str(),
        door.as_str()
    );
    assert!(
        observed.message.contains("resulting state of")
            && observed.message.contains("byte payload limit"),
        "{} {} refusal is not a typed size error: {}",
        mutation.as_str(),
        door.as_str(),
        observed.message
    );
    if door == Door::Http {
        assert_eq!(observed.kind, "invalid_argument");
    }
}

fn read_promise_field(body: &Value, field: &str) -> Option<String> {
    let promise = body
        .get("promise")
        .or_else(|| body.get("data").and_then(|data| data.get("promise")))?;
    let container = promise.get(field)?;
    if let Some(data) = container.get("data").and_then(Value::as_str) {
        return Some(data.to_owned());
    }
    if container.get("data").is_none() {
        return Some(String::new());
    }
    None
}

fn read_schedule_param(body: &Value) -> Option<String> {
    let schedule = body
        .get("schedule")
        .or_else(|| body.get("data").and_then(|data| data.get("schedule")))?;
    let param = schedule.get("promiseParam")?;
    if let Some(data) = param.get("data").and_then(Value::as_str) {
        return Some(data.to_owned());
    }
    if param.get("data").is_none() {
        return Some(String::new());
    }
    None
}

fn brief(value: &Value) -> String {
    value.to_string().chars().take(240).collect()
}

async fn read_record(
    door: Door,
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    record: &AcceptedRecord,
) -> Result<String, String> {
    match record.mutation.target() {
        Target::Promise { id, .. } => {
            let target_id = match id {
                TargetId::Main => &record.id,
                TargetId::Child => &record.child_id,
            };
            let field = match record.mutation {
                Mutation::PromiseCreate | Mutation::TaskCreate | Mutation::TaskFenceCreate => {
                    "param"
                }
                _ => "value",
            };
            match door {
                Door::Nats => {
                    let request = envelope("promise.get", &record.origin, json!({"id": target_id}));
                    let bytes = serde_json::to_vec(&request).unwrap();
                    let observed =
                        nats_request_once(nc, &record.origin, bytes.clone(), NATS_REPLY_TIMEOUT)
                            .await;
                    if !observed.accepted {
                        return Err(format!(
                            "NATS promise.get status={:?} kind={} message={}",
                            observed.status, observed.kind, observed.message
                        ));
                    }
                    let body: Value =
                        serde_json::from_slice(&nats_raw_reply(nc, &record.origin, bytes).await?)
                            .map_err(|e| e.to_string())?;
                    read_promise_field(&body, field).ok_or_else(|| {
                        format!("NATS promise.get missing {field}: {}", brief(&body))
                    })
                }
                Door::Http => {
                    let body = json!({"origin": record.origin, "id": target_id});
                    let observed = http_request_once(
                        client,
                        http_addr,
                        "PromiseService/Get",
                        serde_json::to_vec(&body).unwrap(),
                    )
                    .await;
                    if !observed.accepted {
                        return Err(format!(
                            "HTTP promise.get status={:?} kind={} message={}",
                            observed.status, observed.kind, observed.message
                        ));
                    }
                    let raw = http_raw_reply(
                        client,
                        http_addr,
                        "PromiseService/Get",
                        serde_json::to_vec(&body).unwrap(),
                    )
                    .await?;
                    let body: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                    read_promise_field(&body, field).ok_or_else(|| {
                        format!("HTTP promise.get missing {field}: {}", brief(&body))
                    })
                }
            }
        }
        Target::Schedule => {
            let body = json!({"origin": record.origin, "id": record.id});
            let observed = match door {
                Door::Nats => {
                    let request =
                        envelope("schedule.get", &record.origin, json!({"id": record.id}));
                    nats_request_once(
                        nc,
                        &record.origin,
                        serde_json::to_vec(&request).unwrap(),
                        NATS_REPLY_TIMEOUT,
                    )
                    .await
                }
                Door::Http => {
                    http_request_once(
                        client,
                        http_addr,
                        "ScheduleService/Get",
                        serde_json::to_vec(&body).unwrap(),
                    )
                    .await
                }
            };
            if !observed.accepted {
                return Err(format!(
                    "{} schedule.get status={:?} kind={} message={}",
                    door.as_str(),
                    observed.status,
                    observed.kind,
                    observed.message
                ));
            }
            let raw = match door {
                Door::Nats => {
                    let request =
                        envelope("schedule.get", &record.origin, json!({"id": record.id}));
                    nats_raw_reply(nc, &record.origin, serde_json::to_vec(&request).unwrap())
                        .await?
                }
                Door::Http => {
                    http_raw_reply(
                        client,
                        http_addr,
                        "ScheduleService/Get",
                        serde_json::to_vec(&body).unwrap(),
                    )
                    .await?
                }
            };
            let body: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            read_schedule_param(&body).ok_or_else(|| {
                format!(
                    "{} schedule.get missing promiseParam: {}",
                    door.as_str(),
                    brief(&body)
                )
            })
        }
    }
}

async fn nats_raw_reply(nc: &NatsProbe, origin: &str, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    let subject = durable_nats::stream::publish_subject(origin);
    let inbox = nc.new_inbox();
    let mut replies = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| e.to_string())?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    nc.publish_with_headers(subject, headers, bytes.into())
        .await
        .map_err(|e| e.to_string())?;
    nc.flush().await.map_err(|e| e.to_string())?;
    let message = tokio::time::timeout(NATS_REPLY_TIMEOUT, replies.next())
        .await
        .map_err(|_| "NATS read timed out".to_owned())?
        .ok_or_else(|| "NATS read subscription closed".to_owned())?;
    Ok(message.payload.to_vec())
}

async fn http_raw_reply(
    client: &reqwest::Client,
    addr: std::net::SocketAddr,
    path: &str,
    bytes: Vec<u8>,
) -> Result<Vec<u8>, String> {
    let response = client
        .post(format!("http://{addr}/durable_nats.v1.{path}"))
        .header("content-type", "application/json")
        .body(bytes)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let raw = response.bytes().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!(
            "HTTP read status {status}: {}",
            String::from_utf8_lossy(&raw)
        ));
    }
    Ok(raw.to_vec())
}

struct LiveHarness {
    _container: ContainerAsync<GenericImage>,
    nc: NatsProbe,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
    nats_url: String,
    http: reqwest::Client,
    http_addr: std::net::SocketAddr,
    engine: Option<EngineProcess>,
}

impl LiveHarness {
    async fn start(name: &str, config: &str) -> anyhow::Result<Self> {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_mount(Mount::bind_mount(
                    format!(
                        "{}/tests/fixtures/payload-limits/{config}",
                        env!("CARGO_MANIFEST_DIR")
                    ),
                    "/nats.conf",
                ))
                .with_cmd(["-c", "/nats.conf"])
                .with_container_name(format!(
                    "durable-payload-{}-{}-{}",
                    name,
                    std::process::id(),
                    NEXT_PROBE.fetch_add(1, Ordering::Relaxed)
                ))
        })
        .await?;
        let port = published_port(&container, 4222).await;
        let nats_url = format!("nats://127.0.0.1:{port}");
        let events = BrokerEvents::new();
        let callback_events = events.clone();
        trogon_nats::test_support::wait_until_nats_ready(&nats_url).await;
        let nc = async_nats::ConnectOptions::new()
            .event_callback(move |event| {
                let events = callback_events.clone();
                async move {
                    events.record(event);
                }
            })
            .connect(&nats_url)
            .await?;
        let js = async_nats::jetstream::new(nc.clone());
        durable_nats::stream::ensure_stream(&js, 1).await?;
        let kv = durable_nats::stream::ensure_kv(&js).await?;
        let http_addr = free_local_addr()?;
        let mut harness = Self {
            _container: container,
            nc: NatsProbe {
                client: nc.clone(),
                events,
            },
            js,
            kv,
            nats_url: nats_url.clone(),
            http: reqwest::Client::builder()
                .timeout(HTTP_REPLY_TIMEOUT)
                .build()?,
            http_addr,
            engine: None,
        };
        harness.start_engine(&nats_url).await?;
        Ok(harness)
    }

    async fn start_engine(&mut self, nats_url: &str) -> anyhow::Result<()> {
        let child = Command::new(engine_binary())
            .args([
                "connect-serve",
                "--nats-url",
                nats_url,
                "--http-addr",
                &self.http_addr.to_string(),
                "--partitions",
                "1",
                "--retry-ttl",
                LIVE_RETRY_TTL_MS,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        self.engine = Some(EngineProcess { child });
        self.wait_ready().await?;
        Ok(())
    }

    async fn stop_engine(&mut self) {
        if let Some(engine) = self.engine.take() {
            engine.stop().await;
        }
    }

    async fn restart_engine(&mut self, nats_url: &str) -> anyhow::Result<()> {
        self.stop_engine().await;
        self.start_engine(nats_url).await
    }

    async fn reset(&mut self) -> anyhow::Result<()> {
        self.stop_engine().await;
        let _ = self
            .js
            .delete_stream(durable_nats::constants::STREAM_NAME)
            .await;
        let _ = self
            .js
            .delete_key_value(durable_nats::constants::KV_BUCKET)
            .await;
        durable_nats::stream::ensure_stream(&self.js, 1).await?;
        self.kv = durable_nats::stream::ensure_kv(&self.js).await?;
        let nats_url = self.nats_url.clone();
        self.start_engine(&nats_url).await
    }

    async fn wait_ready(&self) -> anyhow::Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let response = self
                .http
                .post(format!(
                    "http://{}/durable_nats.v1.EngineService/Info",
                    self.http_addr
                ))
                .header("content-type", "application/json")
                .body("{}")
                .send()
                .await;
            if response.is_ok_and(|response| response.status().is_success()) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("engine did not become ready");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

struct EngineProcess {
    child: Child,
}

impl EngineProcess {
    async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn engine_binary() -> PathBuf {
    std::env::var_os("DURABLE_NATS_ENGINE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_durable-nats")))
}

fn free_local_addr() -> anyhow::Result<std::net::SocketAddr> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

// ---- Offline tests ----

#[test]
fn fixture_pins_deterministic_request_overhead_and_limits() {
    let fixture = load_fixture();
    assert_eq!(fixture.version, 1);
    assert_eq!(fixture.sample_raw_bytes, SAMPLE_RAW_BYTES);
    assert_eq!(fixture.sample_origin, SAMPLE_ORIGIN);
    assert_eq!(fixture.sample_id, SAMPLE_ID);
    assert_eq!(fixture.state_write_overhead, STATE_WRITE_OVERHEAD);
    assert_eq!(fixture.connect_body_limit, CONNECT_BODY_LIMIT);
    assert_eq!(fixture.brokers.len(), 2);

    let raw = vec![b'x'; fixture.sample_raw_bytes];
    for broker in &fixture.brokers {
        assert_eq!(
            broker.state_limit,
            broker.max_payload.saturating_sub(STATE_WRITE_OVERHEAD),
            "{} state limit drifted",
            broker.name
        );
        assert_eq!(
            broker.transport.nats_max_engine_visible_encoded_bytes + NATS_WIRE_OVERHEAD,
            broker.max_payload,
            "{} NATS wire overhead changed",
            broker.name
        );
        assert_eq!(
            broker.transport.nats_wire_overhead, NATS_WIRE_OVERHEAD,
            "{} NATS fixture wire overhead changed",
            broker.name
        );
        assert_eq!(
            broker.transport.nats_min_transport_refused_encoded_bytes + NATS_WIRE_OVERHEAD,
            broker.max_payload + 4,
            "{} NATS refused boundary changed",
            broker.name
        );
        assert!(broker.transport.http_max_engine_visible_encoded_bytes <= CONNECT_BODY_LIMIT);
        assert!(broker.transport.http_min_transport_refused_encoded_bytes > CONNECT_BODY_LIMIT);
        for mutation in &broker.mutations {
            let parsed = Mutation::ALL
                .iter()
                .find(|known| known.as_str() == mutation.mutation)
                .copied()
                .unwrap_or_else(|| panic!("unknown mutation {}", mutation.mutation));
            for (door, measured) in [(Door::Nats, &mutation.nats), (Door::Http, &mutation.http)] {
                let encoded = encoded_request(
                    door,
                    parsed,
                    &fixture.sample_origin,
                    &fixture.sample_id,
                    "payload-limits-sample-child",
                    &raw,
                );
                assert_eq!(
                    measured.sample_encoded_bytes,
                    encoded.len(),
                    "{} {} sample envelope changed",
                    broker.name,
                    parsed.as_str()
                );
                assert!(measured.largest_accepted_raw_bytes < measured.smallest_refused_raw_bytes);
                assert_eq!(
                    measured.smallest_refused_raw_bytes,
                    measured.largest_accepted_raw_bytes + 1,
                    "{} {} measured boundary is not adjacent",
                    broker.name,
                    parsed.as_str()
                );
                let accepted_encoded = encoded_request(
                    door,
                    parsed,
                    &fixture.sample_origin,
                    &fixture.sample_id,
                    "payload-limits-sample-child",
                    &vec![b'x'; measured.largest_accepted_raw_bytes],
                )
                .len();
                assert_eq!(
                    measured.largest_accepted_encoded_bytes,
                    accepted_encoded,
                    "{} {} accepted encoded size changed",
                    broker.name,
                    parsed.as_str()
                );
                assert_eq!(
                    measured.smallest_refused_encoded_bytes,
                    encoded_request(
                        door,
                        parsed,
                        &fixture.sample_origin,
                        &fixture.sample_id,
                        "payload-limits-sample-child",
                        &vec![b'x'; measured.smallest_refused_raw_bytes],
                    )
                    .len(),
                    "{} {} refused encoded size changed",
                    broker.name,
                    parsed.as_str()
                );
                assert!(!measured.state_changed_on_refusal);
                assert!(measured.read_same_transport);
                assert!(measured.read_other_transport);
                assert!(measured.read_after_host_metadata_chunk);
            }
        }
    }
}

#[derive(Default)]
struct MemIo {
    store: std::sync::Mutex<HashMap<String, (OriginState, u64)>>,
    limit: Option<PayloadLimit>,
    messages: std::sync::Mutex<Vec<OutgoingMessage>>,
    timeouts: std::sync::Mutex<Vec<OutgoingTimeout>>,
}

#[derive(Default)]
struct TestBlobKv {
    entries: std::sync::Mutex<std::collections::BTreeMap<String, BlobEntry>>,
    sequence: std::sync::Mutex<u64>,
}

impl BlobKv for TestBlobKv {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.entries.lock().unwrap().get(key).cloned())
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
        self.update(key, value, 0).await
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<u64, StoreError> {
        let mut entries = self.entries.lock().unwrap();
        let current = entries.get(key).map(|entry| entry.revision).unwrap_or(0);
        if current != revision {
            return Err(StoreError::CasConflict);
        }
        let mut sequence = self.sequence.lock().unwrap();
        *sequence += 1;
        entries.insert(
            key.to_owned(),
            BlobEntry {
                value,
                revision: *sequence,
                deleted: false,
            },
        );
        Ok(*sequence)
    }

    async fn purge(&self, key: &str, revision: u64) -> Result<(), StoreError> {
        let mut entries = self.entries.lock().unwrap();
        if entries
            .get(key)
            .is_some_and(|entry| entry.revision <= revision)
        {
            entries.remove(key);
        }
        Ok(())
    }
}

impl PipelineIo for MemIo {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if cache.contains_key(origin) {
            return Ok(());
        }
        let entry = self
            .store
            .lock()
            .unwrap()
            .get(origin)
            .map(|(state, revision)| CacheEntry {
                state: state.clone(),
                revision: *revision,
            })
            .unwrap_or_else(|| CacheEntry {
                state: OriginState::new(origin),
                revision: 0,
            });
        cache.insert(origin.to_owned(), entry);
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        if let Some(limit) = self.limit {
            check_state_budget(state, limit)?;
        }
        let mut store = self.store.lock().unwrap();
        let current = store
            .get(origin)
            .map(|(_, revision)| *revision)
            .unwrap_or(0);
        if current != revision {
            return Err(StoreError::CasConflict);
        }
        let next = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), next));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: next,
            },
        );
        Ok(next)
    }

    async fn publish_messages(&self, messages: &[OutgoingMessage]) -> anyhow::Result<()> {
        self.messages
            .lock()
            .unwrap()
            .extend(messages.iter().cloned());
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.timeouts
            .lock()
            .unwrap()
            .extend(timeouts.iter().cloned());
        Ok(())
    }
}

fn offline_options<'a>(clock: &'a ServerClock, recovery: &'a OutboxRecovery) -> ExecuteOptions<'a> {
    ExecuteOptions {
        now: FIXED_NOW,
        headers: None,
        debug: false,
        publish_outbox: true,
        server_url: "",
        retry_ttl: 500,
        clock,
        recovery,
    }
}

#[tokio::test]
async fn offline_state_refusal_is_typed_and_leaves_no_partial_write() {
    let clock = ServerClock::with_local_source(|| FIXED_NOW);
    let recovery = OutboxRecovery::new();
    let io = MemIo {
        limit: Some(PayloadLimit::from_max_payload(4096)),
        ..MemIo::default()
    };
    let mut cache = Cache::new();
    let origin = "offline-payload-limits";
    let raw = vec![b'x'; 4096];
    let request = RawRequest {
        kind: "promise.create".to_owned(),
        head: RequestHead {
            corr_id: CORR_ID.to_owned(),
            version: VERSION.to_owned(),
            origin: origin.to_owned(),
            debug_time: Some(FIXED_NOW),
        },
        data: serde_json::value::RawValue::from_string(promise_create_data("p", &raw).to_string())
            .unwrap(),
    };
    let error = execute_request_with_io(
        &io,
        None,
        &mut cache,
        origin,
        &request,
        offline_options(&clock, &recovery),
    )
    .await
    .unwrap_err();
    let ExecuteError::StateTooLarge { size, limit } = error else {
        panic!("expected StateTooLarge, got {error:?}");
    };
    assert_eq!(limit, 4096 - STATE_WRITE_OVERHEAD);
    assert!(size > limit);
    let message = ExecuteError::StateTooLarge { size, limit }.to_string();
    assert!(message.contains("resulting state of"));
    assert!(message.contains("byte payload limit"));
    assert!(message.contains(&size.to_string()));
    assert!(message.contains(&limit.to_string()));
    assert!(!message.contains(&"x".repeat(64)));
    assert!(io.store.lock().unwrap().is_empty());
    assert!(!cache.contains_key(origin));
}

#[tokio::test]
async fn offline_chunk_writer_leaves_no_partial_generation_on_refusal() {
    let io = TestBlobKv::default();
    let origin = "offline-partial-write";
    let mut state = OriginState::new(origin);
    state.promises.insert(
        "p".to_owned(),
        StoredPromise {
            id: "p".to_owned(),
            state: "pending".to_owned(),
            param: durable_nats::protocol::Value {
                headers: None,
                data: Some("x".repeat(8192)),
            },
            value: durable_nats::protocol::Value::default(),
            tags: std::collections::HashMap::new(),
            timeout_at: FAR_TIMEOUT_AT,
            created_at: FIXED_NOW,
            settled_at: None,
            settlement_seq: None,
        },
    );
    let error = save_at_key(
        &io,
        &durable_nats::store::kv_key(origin),
        origin,
        &state,
        0,
        PayloadLimit::from_max_payload(4096),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, StoreError::PayloadTooLarge { .. }));
    assert!(
        io.entries.lock().unwrap().is_empty(),
        "refused state left a root, manifest, receipt, or chunk behind"
    );
}

#[test]
fn payload_limit_boundary_is_exact() {
    let limit = PayloadLimit::from_max_payload(4096);
    assert!(limit.check(&vec![0; 3840]).is_ok());
    let error = limit.check(&vec![0; 3841]).unwrap_err();
    assert!(matches!(
        error,
        StoreError::PayloadTooLarge {
            size: 3841,
            limit: 3840
        }
    ));
}

#[test]
fn task_suspend_has_no_child_input_field() {
    let data = json!({
        "id": "parent",
        "version": 1,
        "actions": [{
            "kind": "promise.create",
            "head": {"corrId": CORR_ID, "version": VERSION},
            "data": promise_create_data("child", b"not-a-callback"),
        }],
    });
    let raw = serde_json::value::RawValue::from_string(data.to_string()).unwrap();
    let decoded = durable_nats::handler::decode_task_suspend(
        &raw,
        &RequestHead {
            corr_id: CORR_ID.to_owned(),
            version: VERSION.to_owned(),
            origin: "offline-payload-limits".to_owned(),
            debug_time: None,
        },
    );
    assert!(decoded.is_err(), "task.suspend must reject child inputs");
}

// ---- Live tests ----

async fn run_live_case(name: &str, config: &str, max_payload: usize) -> anyhow::Result<()> {
    let mut harness = LiveHarness::start(name, config).await?;
    let mut mutation_fixtures = Vec::new();

    for mutation in Mutation::ALL {
        let mut per_door = Vec::new();
        for door in [Door::Nats, Door::Http] {
            harness.reset().await?;
            let (largest_raw, smallest_raw) = bisect_mutation(
                door,
                &harness.nc,
                &harness.http,
                harness.http_addr,
                mutation,
                max_payload,
            )
            .await;
            let accepted = materialize_accepted(
                door,
                &harness.nc,
                &harness.http,
                harness.http_addr,
                mutation,
                largest_raw,
            )
            .await;
            let (smallest_raw, refused) = materialize_refused(
                door,
                &harness.nc,
                &harness.http,
                harness.http_addr,
                &harness.kv,
                mutation,
                smallest_raw.max(accepted.raw_len + 1),
            )
            .await;
            let (accepted, smallest_raw, refused) = close_boundary(
                door,
                &harness.nc,
                &harness.http,
                harness.http_addr,
                &harness.kv,
                mutation,
                accepted,
                smallest_raw,
                refused,
            )
            .await;
            let AcceptedCase {
                raw_len: largest_raw,
                origin,
                id,
                child_id,
                raw,
            } = accepted;
            let refusal = refused.refused_kind();
            let root = harness
                .kv
                .entry(durable_nats::store::kv_key(&origin))
                .await?
                .expect("accepted mutation must leave a root");
            let natural_chunked = parse_manifest(&root.value)?.is_some();
            let chunked_after_host_metadata =
                force_host_metadata_chunk(&harness.kv, &origin, max_payload).await?;
            assert!(
                chunked_after_host_metadata,
                "host metadata did not force a chunked root for {} {}",
                mutation.as_str(),
                door.as_str()
            );
            let expected_data = value_data(&raw);
            let record = AcceptedRecord {
                mutation,
                origin: origin.clone(),
                id: id.clone(),
                child_id: child_id.clone(),
            };
            for read_door in [Door::Nats, Door::Http] {
                let actual = read_record(
                    read_door,
                    &harness.nc,
                    &harness.http,
                    harness.http_addr,
                    &record,
                )
                .await
                .map_err(anyhow::Error::msg)?;
                assert_eq!(
                    actual,
                    expected_data,
                    "{} {} written over {} read over {read_door:?} changed bytes",
                    mutation.as_str(),
                    door.as_str(),
                    door.as_str()
                );
            }

            let nats_url = harness.nats_url.clone();
            harness.restart_engine(&nats_url).await?;
            for read_door in [Door::Nats, Door::Http] {
                let actual = read_record(
                    read_door,
                    &harness.nc,
                    &harness.http,
                    harness.http_addr,
                    &record,
                )
                .await
                .map_err(anyhow::Error::msg)?;
                assert_eq!(
                    actual,
                    expected_data,
                    "restart read changed bytes for {} over {read_door:?}",
                    mutation.as_str()
                );
            }
            per_door.push((
                door,
                LimitFixture {
                    sample_encoded_bytes: encoded_request(
                        door,
                        mutation,
                        SAMPLE_ORIGIN,
                        SAMPLE_ID,
                        "payload-limits-sample-child",
                        &vec![b'x'; SAMPLE_RAW_BYTES],
                    )
                    .len(),
                    largest_accepted_raw_bytes: largest_raw,
                    largest_accepted_encoded_bytes: encoded_request(
                        door,
                        mutation,
                        SAMPLE_ORIGIN,
                        SAMPLE_ID,
                        "payload-limits-sample-child",
                        &vec![b'x'; largest_raw],
                    )
                    .len(),
                    smallest_refused_raw_bytes: smallest_raw,
                    smallest_refused_encoded_bytes: encoded_request(
                        door,
                        mutation,
                        SAMPLE_ORIGIN,
                        SAMPLE_ID,
                        "payload-limits-sample-child",
                        &vec![b'x'; smallest_raw],
                    )
                    .len(),
                    refusal: refusal.clone(),
                    state_changed_on_refusal: false,
                    read_same_transport: true,
                    read_other_transport: true,
                    natural_chunked,
                    read_after_host_metadata_chunk: chunked_after_host_metadata,
                },
            ));
        }
        let nats = per_door
            .iter()
            .find(|(door, _)| *door == Door::Nats)
            .map(|(_, fixture)| fixture.clone())
            .unwrap();
        let http = per_door
            .iter()
            .find(|(door, _)| *door == Door::Http)
            .map(|(_, fixture)| fixture.clone())
            .unwrap();
        mutation_fixtures.push(MutationFixture {
            mutation: mutation.as_str().to_owned(),
            nats,
            http,
        });
    }

    harness.reset().await?;
    let transport = measure_transport_ceilings(
        &harness.nc,
        &harness.http,
        harness.http_addr,
        &harness.kv,
        max_payload,
    )
    .await?;
    harness.stop_engine().await;

    let measured = BrokerFixture {
        name: name.to_owned(),
        max_payload,
        state_limit: max_payload.saturating_sub(STATE_WRITE_OVERHEAD),
        transport,
        mutations: mutation_fixtures,
    };
    if std::env::var_os("DURABLE_PAYLOAD_LIMITS_WRITE_FIXTURE").is_some() {
        write_fixture_broker(measured)?;
    } else {
        compare_fixture_broker(&measured)?;
    }
    Ok(())
}

async fn measure_transport_ceilings(
    nc: &NatsProbe,
    client: &reqwest::Client,
    http_addr: std::net::SocketAddr,
    kv: &async_nats::jetstream::kv::Store,
    max_payload: usize,
) -> anyhow::Result<TransportFixture> {
    let mut low = 0usize;
    let mut high = max_payload;
    let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Nats);
    let bytes = nats_request(Mutation::PromiseCreate, &origin, &id, &child_id, &[]);
    let observed = nats_request_once(nc, &origin, bytes, NATS_REPLY_TIMEOUT).await;
    assert!(
        observed.status.is_some(),
        "NATS zero-size request got no reply"
    );
    let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Nats);
    let bytes = nats_request(
        Mutation::PromiseCreate,
        &origin,
        &id,
        &child_id,
        &vec![b'x'; high],
    );
    let observed = nats_request_once(nc, &origin, bytes, NATS_REPLY_TIMEOUT).await;
    assert!(
        observed.status.is_none(),
        "NATS upper bound got an engine reply"
    );
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Nats);
        let bytes = nats_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; mid],
        );
        let observed = nats_request_once(nc, &origin, bytes, NATS_REPLY_TIMEOUT).await;
        if observed.status.is_some() {
            low = mid;
        } else {
            high = mid;
        }
    }
    let nats_accepted_raw = low;
    let nats_refused_raw = high;
    let nats_accepted_encoded = {
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Nats);
        nats_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; nats_accepted_raw],
        )
        .len()
    };
    let nats_refused_encoded = {
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Nats);
        nats_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; nats_refused_raw],
        )
        .len()
    };
    let nats_refusal = {
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Nats);
        let bytes = nats_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; nats_refused_raw],
        );
        let observed = nats_request_once(nc, &origin, bytes, NATS_REPLY_TIMEOUT).await;
        assert!(
            observed.status.is_none(),
            "expected no engine reply at NATS transport refusal: {observed:?}"
        );
        assert!(
            root_value(kv, &origin).await.is_none(),
            "NATS transport refusal left origin state behind"
        );
        observed.message
    };

    let mut http_low = 0usize;
    let mut http_high = CONNECT_BODY_LIMIT;
    while http_high - http_low > 1 {
        let mid = http_low + (http_high - http_low) / 2;
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Http);
        let bytes = http_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; mid],
        );
        let observed = http_request_once(client, http_addr, "PromiseService/Create", bytes).await;
        if observed.transport_visible && observed.kind != "resource_exhausted" {
            http_low = mid;
        } else {
            http_high = mid;
        }
    }
    let http_visible_raw = http_low;
    let http_refused_raw = http_high;
    let http_visible_encoded = {
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Http);
        http_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; http_visible_raw],
        )
        .len()
    };
    let http_refused_encoded = {
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Http);
        http_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; http_refused_raw],
        )
        .len()
    };
    let http_refusal = {
        let (origin, id, child_id) = probe_names(Mutation::PromiseCreate, Door::Http);
        let bytes = http_request(
            Mutation::PromiseCreate,
            &origin,
            &id,
            &child_id,
            &vec![b'x'; http_refused_raw],
        );
        let observed = http_request_once(client, http_addr, "PromiseService/Create", bytes).await;
        assert_eq!(observed.status, Some(429));
        assert_eq!(observed.kind, "resource_exhausted");
        assert!(observed.message.contains("request body size exceeds limit"));
        assert!(
            root_value(kv, &origin).await.is_none(),
            "HTTP transport refusal left origin state behind"
        );
        observed.message
    };

    Ok(TransportFixture {
        nats_wire_overhead: max_payload - nats_accepted_encoded,
        nats_max_engine_visible_raw_bytes: nats_accepted_raw,
        nats_max_engine_visible_encoded_bytes: nats_accepted_encoded,
        nats_min_transport_refused_raw_bytes: nats_refused_raw,
        nats_min_transport_refused_encoded_bytes: nats_refused_encoded,
        nats_refusal,
        http_max_engine_visible_raw_bytes: http_visible_raw,
        http_max_engine_visible_encoded_bytes: http_visible_encoded,
        http_min_transport_refused_raw_bytes: http_refused_raw,
        http_min_transport_refused_encoded_bytes: http_refused_encoded,
        http_refusal,
    })
}

fn write_fixture_broker(broker: BrokerFixture) -> anyhow::Result<()> {
    let _guard = FIXTURE_WRITE_LOCK.lock().unwrap();
    let path = fixture_path();
    let mut fixture = if path.exists() {
        load_fixture()
    } else {
        Fixture {
            version: 1,
            sample_raw_bytes: SAMPLE_RAW_BYTES,
            sample_origin: SAMPLE_ORIGIN.to_owned(),
            sample_id: SAMPLE_ID.to_owned(),
            state_write_overhead: STATE_WRITE_OVERHEAD,
            connect_body_limit: CONNECT_BODY_LIMIT,
            brokers: Vec::new(),
        }
    };
    if let Some(existing) = fixture
        .brokers
        .iter_mut()
        .find(|known| known.name == broker.name)
    {
        *existing = broker;
    } else {
        fixture.brokers.push(broker);
    }
    fixture
        .brokers
        .sort_by(|left, right| left.name.cmp(&right.name));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&fixture)?)?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

fn compare_fixture_broker(measured: &BrokerFixture) -> anyhow::Result<()> {
    let fixture = load_fixture();
    let expected = fixture
        .brokers
        .iter()
        .find(|known| known.name == measured.name)
        .ok_or_else(|| anyhow::anyhow!("fixture has no broker {}", measured.name))?;
    assert_eq!(measured.max_payload, expected.max_payload);
    assert_eq!(measured.state_limit, expected.state_limit);
    assert_eq!(
        measured.transport.nats_wire_overhead,
        expected.transport.nats_wire_overhead
    );
    assert_eq!(
        measured.transport.nats_max_engine_visible_encoded_bytes,
        expected.transport.nats_max_engine_visible_encoded_bytes
    );
    assert_eq!(
        measured.transport.nats_min_transport_refused_encoded_bytes,
        expected.transport.nats_min_transport_refused_encoded_bytes
    );
    assert_eq!(
        measured.transport.http_max_engine_visible_encoded_bytes,
        expected.transport.http_max_engine_visible_encoded_bytes
    );
    assert_eq!(
        measured.transport.http_min_transport_refused_encoded_bytes,
        expected.transport.http_min_transport_refused_encoded_bytes
    );
    assert_eq!(
        measured.transport.nats_refusal,
        expected.transport.nats_refusal
    );
    assert_eq!(
        measured.transport.http_refusal,
        expected.transport.http_refusal
    );
    for mutation in &measured.mutations {
        let expected_mutation = expected
            .mutations
            .iter()
            .find(|known| known.mutation == mutation.mutation)
            .ok_or_else(|| anyhow::anyhow!("fixture has no mutation {}", mutation.mutation))?;
        for (door, actual, expected) in [
            ("nats", &mutation.nats, &expected_mutation.nats),
            ("http", &mutation.http, &expected_mutation.http),
        ] {
            assert_eq!(actual.sample_encoded_bytes, expected.sample_encoded_bytes);
            assert_eq!(
                actual.refusal, expected.refusal,
                "{} {door} refusal",
                mutation.mutation
            );
            assert_eq!(
                actual.state_changed_on_refusal,
                expected.state_changed_on_refusal
            );
            assert_eq!(actual.read_same_transport, expected.read_same_transport);
            assert_eq!(actual.read_other_transport, expected.read_other_transport);
            assert_eq!(actual.natural_chunked, expected.natural_chunked);
            assert_eq!(
                actual.read_after_host_metadata_chunk,
                expected.read_after_host_metadata_chunk
            );
            let low_delta = actual
                .largest_accepted_raw_bytes
                .abs_diff(expected.largest_accepted_raw_bytes);
            let high_delta = actual
                .smallest_refused_raw_bytes
                .abs_diff(expected.smallest_refused_raw_bytes);
            assert!(
                low_delta <= STATE_BOUNDARY_TOLERANCE
                    && high_delta <= STATE_BOUNDARY_TOLERANCE,
                "{} {door} state boundary moved: measured {}..{}, fixture {}..{}, tolerance {STATE_BOUNDARY_TOLERANCE}",
                mutation.mutation,
                actual.largest_accepted_raw_bytes,
                actual.smallest_refused_raw_bytes,
                expected.largest_accepted_raw_bytes,
                expected.smallest_refused_raw_bytes
            );
            let parsed = Mutation::ALL
                .iter()
                .find(|known| known.as_str() == mutation.mutation)
                .copied()
                .unwrap();
            let door = if door == "nats" {
                Door::Nats
            } else {
                Door::Http
            };
            assert_eq!(
                actual.largest_accepted_encoded_bytes,
                encoded_request(
                    door,
                    parsed,
                    SAMPLE_ORIGIN,
                    SAMPLE_ID,
                    "payload-limits-sample-child",
                    &vec![b'x'; actual.largest_accepted_raw_bytes],
                )
                .len(),
                "{} {door:?} largest encoded size does not match raw size",
                mutation.mutation
            );
            assert_eq!(
                actual.smallest_refused_encoded_bytes,
                encoded_request(
                    door,
                    parsed,
                    SAMPLE_ORIGIN,
                    SAMPLE_ID,
                    "payload-limits-sample-child",
                    &vec![b'x'; actual.smallest_refused_raw_bytes],
                )
                .len(),
                "{} {door:?} refused encoded size does not match raw size",
                mutation.mutation
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod transport_signal_tests {
    use super::*;

    #[test]
    fn disconnect_only_in_limit_is_indeterminate_transport_loss() {
        for event in [async_nats::Event::Disconnected, async_nats::Event::Closed] {
            assert_eq!(
                nats_probe_disposition(std::slice::from_ref(&event), 100, 100, false),
                NatsProbeDisposition::TransportLost
            );
            assert_eq!(
                nats_probe_disposition(std::slice::from_ref(&event), 99, 100, false),
                NatsProbeDisposition::TransportLost
            );
        }
    }

    #[test]
    fn explicit_max_payload_error_is_broker_refusal() {
        let events = [async_nats::Event::ServerError(
            async_nats::ServerError::Other("Maximum Payload Violation".to_owned()),
        )];
        assert_eq!(
            nats_probe_disposition(&events, 50, 100, false),
            NatsProbeDisposition::BrokerRefused
        );
    }

    #[test]
    fn over_limit_disconnect_is_broker_refusal() {
        let events = [async_nats::Event::Disconnected];
        assert_eq!(
            nats_probe_disposition(&events, 101, 100, false),
            NatsProbeDisposition::BrokerRefused
        );
    }

    #[test]
    fn buffered_reply_wins_over_disconnect() {
        let events = [async_nats::Event::Disconnected];
        assert_eq!(
            nats_probe_disposition(&events, 100, 100, true),
            NatsProbeDisposition::ReplyReady
        );
        assert_eq!(
            nats_probe_disposition(&events, 101, 100, true),
            NatsProbeDisposition::ReplyReady
        );
    }

    #[test]
    fn no_events_is_pending_not_a_refusal() {
        assert_eq!(
            nats_probe_disposition(&[], 50, 100, false),
            NatsProbeDisposition::Pending
        );
    }

    #[test]
    fn hpub_body_size_counts_serialized_headers_and_payload() {
        let mut headers = HeaderMap::new();
        headers.insert("Workflow-Reply-To", "_INBOX.test");
        assert_eq!(
            nats_headers_size(&headers),
            b"NATS/1.0\r\nWorkflow-Reply-To: _INBOX.test\r\n\r\n".len()
        );
    }

    #[tokio::test]
    async fn reconnect_wait_requires_disconnect_then_connected() {
        let events = BrokerEvents::new();
        let mark = events.mark();
        events.record(async_nats::Event::ServerError(
            async_nats::ServerError::Other("Maximum Payload Violation".to_owned()),
        ));
        assert!(tokio::time::timeout(
            Duration::from_millis(20),
            events.wait_reconnected_after(mark)
        )
        .await
        .is_err());
        events.record(async_nats::Event::Disconnected);
        assert!(tokio::time::timeout(
            Duration::from_millis(20),
            events.wait_reconnected_after(mark)
        )
        .await
        .is_err());
        events.record(async_nats::Event::Connected);
        tokio::time::timeout(Duration::from_secs(1), events.wait_reconnected_after(mark))
            .await
            .expect("reconnected after disconnect");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a built engine"]
async fn live_payload_limits_default_broker() -> anyhow::Result<()> {
    run_live_case("default", "nats-default.conf", DEFAULT_MAX_PAYLOAD).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a built engine"]
async fn live_payload_limits_small_broker() -> anyhow::Result<()> {
    run_live_case("small", "nats-small.conf", SMALL_MAX_PAYLOAD).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a built engine"]
async fn live_journal_fallback_does_not_claim_the_page_is_complete() -> anyhow::Result<()> {
    let harness = LiveHarness::start("journal", "nats-small.conf").await?;
    let origin = "journal-fallback";
    let request = async |body: Value| {
        let bytes = nats_raw_reply(&harness.nc, origin, serde_json::to_vec(&body)?)
            .await
            .map_err(anyhow::Error::msg)?;
        let reply: Value = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(reply["head"]["status"] == 200, "request failed");
        Ok::<_, anyhow::Error>(reply)
    };
    for (id, size) in [("run.0", 0), ("run.1", 4096)] {
        let data = promise_create_data(id, &vec![0; size]);
        request(envelope("promise.create", origin, data)).await?;
    }
    let mut get = envelope(
        "promise.get",
        origin,
        json!({"id":"run.0","journalLimit":32}),
    );
    let full = request(get.clone()).await?;
    assert_eq!(full["data"]["journalTail"][0]["id"], "run.1");
    assert_eq!(full["data"]["journalComplete"], true);

    // Leave space for the first promise but not the tail in the echoed reply.
    get["head"]["corrId"] = json!("x".repeat(SMALL_MAX_PAYLOAD - 2048));
    let single = request(get.clone()).await?;
    assert_eq!(single["head"]["corrId"], get["head"]["corrId"]);
    assert_eq!(single["data"]["promise"], full["data"]["promise"]);
    assert!(single["data"].get("journalTail").is_none());
    assert!(single["data"].get("journalComplete").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a built engine"]
async fn live_payload_probe_leaves_no_retrying_task() -> anyhow::Result<()> {
    let harness = LiveHarness::start("retry-ttl", "nats-default.conf").await?;
    let (origin, id, child_id) = probe_names(Mutation::TaskFenceCreate, Door::Nats);
    setup_mutation(
        Door::Nats,
        &harness.nc,
        &harness.http,
        harness.http_addr,
        Mutation::TaskFenceCreate,
        &origin,
        &id,
        &child_id,
    )
    .await;
    let observed = send_mutation(
        Door::Nats,
        &harness.nc,
        &harness.http,
        harness.http_addr,
        Mutation::TaskFenceCreate,
        &origin,
        &id,
        &child_id,
        b"",
    )
    .await;
    assert!(
        observed.accepted,
        "task.fence probe failed: status={:?} kind={} message={}",
        observed.status, observed.kind, observed.message
    );
    let key = durable_nats::store::kv_key(&origin);
    let revision =
        |entry: Option<async_nats::jetstream::kv::Entry>| entry.map(|entry| entry.revision);
    let before = revision(harness.kv.entry(key.as_str()).await?);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let after = revision(harness.kv.entry(key.as_str()).await?);
    assert_eq!(
        before, after,
        "a pending payload probe task rewrote its origin after 2.5s; its retry timer is too short"
    );
    Ok(())
}
