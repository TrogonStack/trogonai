//! Transport coverage for task-acquired operational events.
//!
//! The wire-value test runs offline. The request-path tests need a JetStream
//! broker because both server transports use the same KV-backed pipeline.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

use async_nats::HeaderMap;
use durable_nats::clock::ServerClock;
use durable_nats::events::{self, EventDispatcher, EventObserver, OperationalEvent, Transport};
use durable_nats::pipeline::{
    execute_request_with_io_and_limit, execute_request_with_limit_on_transport, ExecuteOptions,
    PipelineIo,
};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, TASK_RETRY_TTL, VERSION,
};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use trogon_nats::test_support::{published_port, start_tied};

const ORIGIN: &str = "operational-events-transport";
const TARGET: &str = "nats://workers/main";
const TTL_MS: i64 = 30_000;

#[test]
fn transport_dimension_wire_values_are_stable() {
    let cases = [
        (Transport::Nats, "nats"),
        (Transport::ConnectRpc, "connect_rpc"),
        (Transport::InProcess, "in_process"),
    ];

    for (transport, expected) in cases {
        assert_eq!(transport.as_str(), expected);
        assert_eq!(
            OperationalEvent::TaskAcquired { transport }.fields(),
            vec![("transport", expected.to_owned())]
        );
    }
}

#[derive(Default)]
struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    messages: Mutex<Vec<OutgoingMessage>>,
    timeouts: Mutex<Vec<OutgoingTimeout>>,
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
        let mut store = self.store.lock().unwrap();
        let current_revision = store
            .get(origin)
            .map(|(_, revision)| *revision)
            .unwrap_or(0);
        if current_revision != revision {
            return Err(StoreError::CasConflict);
        }
        let next_revision = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), next_revision));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: next_revision,
            },
        );
        Ok(next_revision)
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

#[derive(Clone, Default)]
struct CaptureObserver {
    events: Arc<Mutex<Vec<OperationalEvent>>>,
}

impl CaptureObserver {
    fn events(&self) -> Vec<OperationalEvent> {
        self.events.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.events.lock().unwrap().clear();
    }
}

impl EventObserver for CaptureObserver {
    fn on_event(&self, event: &OperationalEvent) {
        self.events.lock().unwrap().push(*event);
    }
}

fn install(capture: &CaptureObserver) -> EventDispatcher {
    let dispatcher = EventDispatcher::new(vec![Arc::new(capture.clone())]);
    events::set_dispatcher(dispatcher.clone());
    dispatcher
}

fn request_for(origin: &str, kind: &str, corr_id: &str, data: Value) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: corr_id.to_owned(),
            version: VERSION.to_owned(),
            origin: origin.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    }
}

fn task_create_req(origin: &str, id: &str, pid: &str) -> RawRequest {
    let timeout_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
    request_for(
        origin,
        "task.create",
        "transport-create-task",
        json!({
            "pid": pid,
            "ttl": TTL_MS,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "transport-create-action", "version": VERSION},
                "data": {
                    "id": id,
                    "timeoutAt": timeout_at,
                    "param": {"payload": "payload"},
                    "tags": {"workflow:target": TARGET},
                },
            },
        }),
    )
}

fn execute_options<'a>(clock: &'a ServerClock, recovery: &'a OutboxRecovery) -> ExecuteOptions<'a> {
    ExecuteOptions {
        now: 1_000,
        headers: None,
        debug: false,
        publish_outbox: true,
        server_url: "",
        retry_ttl: TASK_RETRY_TTL,
        clock,
        recovery,
    }
}

async fn acquire_in_process(io: &MemIo, cache: &mut Cache, id: &str) -> Value {
    let clock = ServerClock::process();
    let recovery = OutboxRecovery::new();
    let request = task_create_req(ORIGIN, id, "worker-in-process");
    let response = execute_request_with_io_and_limit(
        io,
        None,
        cache,
        ORIGIN,
        &request,
        execute_options(&clock, &recovery),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    serde_json::from_slice(&response).unwrap()
}

async fn execute_on_transport(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    request: &RawRequest,
    transport: Transport,
) -> anyhow::Result<Option<Vec<u8>>> {
    let clock = ServerClock::with_local_source(|| 1_000);
    clock.observe_probe(durable_nats::clock::ClockProbe {
        sent: clock.monotonic_now(),
        received: clock.monotonic_now(),
        server_millis: 1_000,
    });
    let recovery = OutboxRecovery::new();
    execute_request_with_limit_on_transport(
        nc,
        js,
        kv,
        cache,
        origin,
        request,
        execute_options(&clock, &recovery),
        None,
        transport,
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))
}

async fn wait_for_task_acquired(capture: &CaptureObserver, count: usize) -> Vec<Transport> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let transports: Vec<Transport> = capture
            .events()
            .into_iter()
            .filter_map(|event| match event {
                OperationalEvent::TaskAcquired { transport } => Some(transport),
                _ => None,
            })
            .collect();
        if transports.len() >= count {
            return transports;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} task_acquired events; got {transports:?}; all events: {:?}",
            capture.events()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

struct Broker {
    _container: testcontainers::ContainerAsync<GenericImage>,
    nats_url: String,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
}

impl Broker {
    async fn start() -> anyhow::Result<Self> {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        let nats_url = format!("nats://127.0.0.1:{port}");
        let nc = async_nats::connect(&nats_url).await?;
        let js = async_nats::jetstream::new(nc.clone());
        durable_nats::stream::ensure_stream(&js, 1).await?;
        let kv = durable_nats::stream::ensure_kv(&js).await?;
        Ok(Self {
            _container: container,
            nats_url,
            nc,
            js,
            kv,
        })
    }
}

struct RunningServer {
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        let _ = self.shutdown.send(false);
        let mut task = self.task;
        if tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

async fn start_nats_server(broker: &Broker) -> anyhow::Result<RunningServer> {
    let (shutdown, shutdown_rx) = watch::channel(true);
    let (ready_tx, ready_rx) = oneshot::channel();
    let nc = broker.nc.clone();
    let js = broker.js.clone();
    let nats_url = broker.nats_url.clone();
    let task = tokio::spawn(async move {
        if let Err(error) = durable_nats::server::serve_with_debug_flag(
            shutdown_rx,
            nc,
            js,
            nats_url,
            TASK_RETRY_TTL,
            1,
            vec![],
            false,
            durable_nats::debug::DebugMode::default(),
            Some(ready_tx),
        )
        .await
        {
            eprintln!("NATS server error: {error}");
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ready_rx)
        .await
        .map_err(|_| anyhow::anyhow!("NATS server did not become ready"))??;
    Ok(RunningServer { shutdown, task })
}

async fn start_http_server(broker: &Broker) -> anyhow::Result<(SocketAddr, RunningServer)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    drop(listener);

    let (shutdown, shutdown_rx) = watch::channel(true);
    let (ready_tx, ready_rx) = oneshot::channel();
    let nc = broker.nc.clone();
    let js = broker.js.clone();
    let kv = broker.kv.clone();
    let task = tokio::spawn(async move {
        if let Err(error) = durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
            address,
            nc,
            js,
            kv,
            shutdown_rx,
            durable_nats::debug::DebugMode::default(),
            TASK_RETRY_TTL,
            Some(ready_tx),
        )
        .await
        {
            eprintln!("Connect-RPC server error: {error}");
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ready_rx)
        .await
        .map_err(|_| anyhow::anyhow!("Connect-RPC server did not become ready"))??;
    Ok((address, RunningServer { shutdown, task }))
}

async fn send_nats_request(
    nc: &async_nats::Client,
    origin: &str,
    request: &RawRequest,
) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut subscription = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(request)?.into(),
    )
    .await?;
    nc.flush().await?;

    let message = tokio::time::timeout(Duration::from_secs(10), subscription.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for NATS reply"))?
        .ok_or_else(|| anyhow::anyhow!("NATS reply subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

async fn send_http_task_create(address: SocketAddr, id: &str) -> anyhow::Result<Value> {
    let timeout_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let body = json!({
        "origin": ORIGIN,
        "pid": "worker-http",
        "ttl": TTL_MS,
        "action": {
            "promiseId": id,
            "promiseTimeoutAt": timeout_at,
            "promiseParam": {"data": "payload", "headers": {}},
            "promiseTags": {"workflow:target": TARGET},
        },
    });
    let response = reqwest::Client::new()
        .post(format!(
            "http://{address}/durable_nats.v1.TaskService/Create"
        ))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await?;
    anyhow::ensure!(status == 200, "HTTP task.create failed: {body}");
    Ok(body)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn nats_request_reports_nats_transport() -> anyhow::Result<()> {
    let _guard = TRANSPORT_TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let broker = Broker::start().await?;
    let server = start_nats_server(&broker).await?;

    let response = send_nats_request(
        &broker.nc,
        ORIGIN,
        &task_create_req(ORIGIN, "nats-transport-task", "worker-nats"),
    )
    .await?;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let transports = wait_for_task_acquired(&capture, 1).await;
    assert_eq!(transports, vec![Transport::Nats]);
    server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires Docker"]
async fn connect_rpc_request_reports_connect_rpc_transport_and_restores_in_process(
) -> anyhow::Result<()> {
    let _guard = TRANSPORT_TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let broker = Broker::start().await?;
    let (address, server) = start_http_server(&broker).await?;

    send_http_task_create(address, "http-transport-task").await?;

    let transports = wait_for_task_acquired(&capture, 1).await;
    assert_eq!(transports, vec![Transport::ConnectRpc]);
    assert_eq!(
        events::current_transport(),
        Transport::InProcess,
        "connect_rpc request leaked its transport on the handling thread"
    );

    capture.clear();
    let io = MemIo::default();
    let mut cache = Cache::new();
    let response = acquire_in_process(&io, &mut cache, "in-process-after-http").await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    let transports = wait_for_task_acquired(&capture, 1).await;
    assert_eq!(transports, vec![Transport::InProcess]);

    server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires Docker"]
async fn interleaved_transport_requests_keep_their_own_transport() -> anyhow::Result<()> {
    let _guard = TRANSPORT_TEST_LOCK.lock().await;
    let broker = Broker::start().await?;

    let nats_capture = CaptureObserver::default();
    let connect_capture = CaptureObserver::default();
    let nats_dispatcher = EventDispatcher::new(vec![Arc::new(nats_capture.clone())]);
    let connect_dispatcher = EventDispatcher::new(vec![Arc::new(connect_capture.clone())]);

    let mut nats_cache = Cache::new();
    let mut connect_cache = Cache::new();
    let nats_request = task_create_req("transport-nats-interleaved", "nats-interleaved", "worker");
    let connect_request = task_create_req(
        "transport-connect-interleaved",
        "connect-interleaved",
        "worker",
    );

    let mut nats_future = Box::pin(execute_on_transport(
        &broker.nc,
        &broker.js,
        &broker.kv,
        &mut nats_cache,
        "transport-nats-interleaved",
        &nats_request,
        Transport::Nats,
    ));
    let mut connect_future = Box::pin(execute_on_transport(
        &broker.nc,
        &broker.js,
        &broker.kv,
        &mut connect_cache,
        "transport-connect-interleaved",
        &connect_request,
        Transport::ConnectRpc,
    ));
    let mut nats_result = None;
    let mut connect_result = None;

    futures::future::poll_fn(|cx| {
        if nats_result.is_none() {
            events::set_dispatcher(nats_dispatcher.clone());
            if let Poll::Ready(result) = nats_future.as_mut().poll(cx) {
                nats_result = Some(result);
            }
        }
        if connect_result.is_none() {
            events::set_dispatcher(connect_dispatcher.clone());
            if let Poll::Ready(result) = connect_future.as_mut().poll(cx) {
                connect_result = Some(result);
            }
        }
        if nats_result.is_some() && connect_result.is_some() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;

    for (result, transport) in [
        (nats_result, Transport::Nats),
        (connect_result, Transport::ConnectRpc),
    ] {
        let response = result.expect("transport request completed")?;
        let response: Value = serde_json::from_slice(&response.expect("response body"))?;
        assert_eq!(response["head"]["status"], 200, "{response}");
        let capture = match transport {
            Transport::Nats => &nats_capture,
            _ => &connect_capture,
        };
        assert_eq!(wait_for_task_acquired(capture, 1).await, vec![transport]);
    }
    assert_eq!(
        events::current_transport(),
        Transport::InProcess,
        "an interleaved transport request leaked its transport on the runtime thread"
    );
    Ok(())
}

static TRANSPORT_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
