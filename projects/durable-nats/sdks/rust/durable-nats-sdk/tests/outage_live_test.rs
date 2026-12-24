use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::engine::ENGINE_INFO_CAPABILITY;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::network::{Network, NetworkConnectionState};
use durable_nats_sdk::worker::{WorkerReadiness, WorkerTransport};
use futures::Stream;
use serde_json::json;
use tokio::sync::Notify;
use tokio::time::Instant;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use tracing_subscriber::Layer;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[derive(Clone, Debug)]
struct LiveLog {
    level: Level,
    message: String,
    fields: String,
}

static LOGS: OnceLock<Arc<Mutex<Vec<LiveLog>>>> = OnceLock::new();

fn logs() -> &'static Arc<Mutex<Vec<LiveLog>>> {
    LOGS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

struct CaptureLayer;

impl<S: Subscriber> Layer<S> for CaptureLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: LayerContext<'_, S>) {
        let mut visitor = LogVisitor::default();
        event.record(&mut visitor);
        logs().lock().unwrap().push(LiveLog {
            level: *event.metadata().level(),
            message: visitor.message,
            fields: visitor.fields,
        });
    }
}

#[derive(Default)]
struct LogVisitor {
    message: String,
    fields: String,
}

impl Visit for LogVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields
                .push_str(&format!(" {}={value:?}", field.name()));
        }
    }
}

fn install_log_capture() {
    let subscriber = tracing_subscriber::registry()
        .with(CaptureLayer)
        .with(tracing_subscriber::filter::LevelFilter::DEBUG);
    let _ = tracing::subscriber::set_global_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
}

fn clear_logs() {
    logs().lock().unwrap().clear();
}

fn log_count(level: Level, fragment: &str) -> usize {
    logs()
        .lock()
        .unwrap()
        .iter()
        .filter(|record| record.level == level && record.message.contains(fragment))
        .count()
}

struct CountingNetwork {
    inner: ConnectNetwork,
    requests: Arc<Mutex<Vec<(String, Instant)>>>,
}

impl CountingNetwork {
    fn new(
        nats_url: &str,
        group: &str,
        http_url: &str,
        request_timeout: Duration,
        requests: Arc<Mutex<Vec<(String, Instant)>>>,
    ) -> Self {
        Self {
            inner: ConnectNetwork::with_timeout(nats_url, group, http_url, request_timeout),
            requests,
        }
    }
}

#[async_trait]
impl Network for CountingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: serde_json::Value = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        self.requests.lock().unwrap().push((kind, Instant::now()));
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }
}

async fn wait_for_engine(nats_url: &str, http_url: &str) {
    let probe = Client::connect(
        ClientConfig::new(nats_url, http_url)
            .group("outage-probe")
            .pid("probe"),
    )
    .await
    .expect("probe client");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if probe.engine_info().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("engine did not become ready");
}

async fn wait_for_readiness(client: &Client, expected: WorkerReadiness) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if client.readiness() == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("readiness did not become {expected:?}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires NATS and a pre-built durable-nats binary"]
async fn request_outage_is_bounded_logged_once_and_recovers() -> anyhow::Result<()> {
    install_log_capture();
    let Some(mut live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    wait_for_engine(&nats_url, &http_url).await;

    let suffix = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let group = format!("outage-live-{suffix}");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let network = Arc::new(CountingNetwork::new(
        &nats_url,
        &group,
        &http_url,
        Duration::from_secs(2),
        requests.clone(),
    ));
    let mut client = Client::with_network(
        ClientConfig::new(&nats_url, &http_url)
            .group(&group)
            .pid("outage-worker")
            .ttl(1_000)
            .required_capabilities([ENGINE_INFO_CAPABILITY]),
        network.clone(),
    );
    client.register("work", |_ctx, _args| async move { codec::encode(&"done") });
    let client = Arc::new(client);

    let shutdown = Arc::new(Notify::new());
    let worker = tokio::spawn({
        let client = client.clone();
        let shutdown = shutdown.clone();
        async move {
            client
                .start_until(async move { shutdown.notified().await })
                .await
        }
    });
    wait_for_readiness(&client, WorkerReadiness::Healthy).await;

    requests.lock().unwrap().clear();
    clear_logs();
    live.stop_engine().await?;
    wait_for_readiness(
        &client,
        WorkerReadiness::Degraded {
            transport: WorkerTransport::Request,
        },
    )
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;

    let probe_times: Vec<Instant> = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(kind, _)| kind == "promise.get")
        .map(|(_, at)| *at)
        .collect();
    assert!(
        !probe_times.is_empty(),
        "no liveness probe reached the engine"
    );
    assert!(
        probe_times.len() <= 6,
        "{} probes in four seconds",
        probe_times.len()
    );
    let spacings: Vec<u128> = probe_times
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).as_millis())
        .collect();
    println!(
        "OUTAGE_LIVE_MEASURE probes={} spacings_ms={spacings:?}",
        probe_times.len()
    );
    assert!(
        spacings.iter().all(|spacing| *spacing >= 900),
        "{spacings:?}"
    );
    assert_eq!(
        log_count(Level::WARN, "request transport unavailable"),
        1,
        "{:?}",
        logs().lock().unwrap()
    );
    assert_eq!(
        log_count(Level::WARN, "heartbeat failed"),
        0,
        "{:?}",
        logs().lock().unwrap()
    );

    live.start_engine().await?;
    wait_for_engine(&nats_url, &http_url).await;
    wait_for_readiness(&client, WorkerReadiness::Healthy).await;
    assert_eq!(
        log_count(Level::INFO, "request transport restored"),
        1,
        "{:?}",
        logs().lock().unwrap()
    );
    let summaries: Vec<LiveLog> = logs()
        .lock()
        .unwrap()
        .iter()
        .filter(|record| {
            record.level == Level::INFO && record.message.contains("request transport restored")
        })
        .cloned()
        .collect();
    assert_eq!(summaries.len(), 1);
    assert!(summaries[0].fields.contains("failures=promise.get:"));
    println!("OUTAGE_LIVE_MEASURE summary_fields={}", summaries[0].fields);

    let handle = client
        .workflows()
        .start(&format!("outage-live-run-{suffix}"), "work", &json!({}))
        .await?;
    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("workflow did not finish")?;
    let value: String = codec::decode(&result)?.expect("workflow value");
    assert_eq!(value, "done");
    assert!(!worker.is_finished(), "worker restarted during recovery");

    shutdown.notify_one();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker did not stop")??;
    live.close().await?;
    Ok(())
}
