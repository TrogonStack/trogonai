use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{
    ensure_journal_consumed, ChildIdSequencer, DurableEngine, EffectsCache,
};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry};
use durable_nats_wasm_worker::WasmWorker;
use futures::Stream;

const SLEEP_TWICE: &str = r#"
(module
  (import "durable" "sleep" (func $sleep (param i64)))
  (func (export "run") (param $input i64) (result i64)
    (call $sleep (i64.const 3600000))
    (call $sleep (i64.const 3600000))
    (local.get $input)))
"#;

#[derive(Clone, Copy)]
enum Fault {
    Network,
    Server,
}

struct FaultyNetwork {
    inner: LocalNetwork,
    armed: Mutex<Option<(&'static str, Fault)>>,
    countdown: Mutex<Option<usize>>,
}

impl FaultyNetwork {
    fn arm(&self, kind: &'static str, fault: Fault) {
        *self.armed.lock().unwrap() = Some((kind, fault));
    }

    fn disarm(&self) {
        *self.armed.lock().unwrap() = None;
    }
}

#[async_trait]
impl Network for FaultyNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        {
            let mut c = self.countdown.lock().unwrap();
            if let Some(n) = *c {
                if n == 0 {
                    *c = None;
                    return Err(ClientError::ConnectionError("injected".into()));
                }
                *c = Some(n - 1);
            }
        }
        let armed = *self.armed.lock().unwrap();
        if let Some((kind, fault)) = armed {
            if request_json.contains(&format!("\"kind\":\"{kind}\"")) {
                return Err(match fault {
                    Fault::Network => ClientError::ConnectionError("injected".into()),
                    Fault::Server => ClientError::ServerError {
                        code: 503,
                        message: "injected".into(),
                    },
                });
            }
        }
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
}

struct Rig {
    network: Arc<FaultyNetwork>,
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Rig {
    fn new() -> Self {
        let network = Arc::new(FaultyNetwork {
            inner: LocalNetwork::new(),
            armed: Mutex::new(None),
            countdown: Mutex::new(None),
        });
        let transport = Arc::new(Transport::new(network.clone(), "test"));
        Self {
            network,
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    async fn task_version(&self, id: &str) -> (String, i32) {
        let resp = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        (
            resp.data["task"]["state"].as_str().unwrap().to_owned(),
            resp.data["task"]["version"].as_i64().unwrap() as i32,
        )
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) {
        let (_, version) = self.task_version(id).await;
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
        .expect("process_task");
    }
}

async fn settled_outcome(
    rig: &Rig,
    worker: &WasmWorker,
    id: &str,
    fail_at: Option<usize>,
) -> ClientError {
    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(rig.transport.clone())
        .load_cache(id, &cache)
        .await
        .expect("load journal");
    let sequencer = Arc::new(ChildIdSequencer::new());
    let (_, version) = rig.task_version(id).await;
    *rig.network.countdown.lock().unwrap() = fail_at;
    let ctx = Context::new(
        id,
        version,
        0,
        cache.clone(),
        sequencer.clone(),
        Arc::new(Registry::new()),
        rig.transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let result = worker
        .execute(ctx, vec![codec::encode(&0i64).unwrap()])
        .await
        .map(|_| Value::default());
    ensure_journal_consumed(result, id, &cache, &sequencer)
        .await
        .unwrap_err()
}

async fn fault_during_second_sleep(kind: &'static str, fault: Fault) -> ClientError {
    let rig = Rig::new();
    let wasm = wat::parse_str(SLEEP_TWICE).unwrap();
    let worker = WasmWorker::new(&wasm, rig.transport.clone()).unwrap();
    worker.start("run-t", "wf", 0).await.unwrap();
    let registry = Arc::new(worker.registry("wf"));

    rig.run(&registry, "run-t").await;
    rig.promises
        .resolve("run-t/0", Value::default())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    rig.network.arm(kind, fault);
    let error = settled_outcome(&rig, &worker, "run-t", None).await;
    rig.network.disarm();
    error
}

#[tokio::test]
async fn a_network_error_creating_the_second_timer_is_not_a_divergence() {
    let error = fault_during_second_sleep("promise.create", Fault::Network).await;
    assert!(
        matches!(error, ClientError::ConnectionError(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_server_error_creating_the_second_timer_is_not_a_divergence() {
    let error = fault_during_second_sleep("promise.create", Fault::Server).await;
    assert!(
        matches!(error, ClientError::ServerError { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_failed_module_pin_read_on_a_resumed_run_is_transient_not_a_divergence() {
    let rig = Rig::new();
    let wasm = wat::parse_str(SLEEP_TWICE).unwrap();
    let worker = WasmWorker::new(&wasm, rig.transport.clone()).unwrap();
    worker.start("run-p", "wf", 0).await.unwrap();
    let registry = Arc::new(worker.registry("wf"));

    rig.run(&registry, "run-p").await;
    rig.promises
        .resolve("run-p/0", Value::default())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    let error = settled_outcome(&rig, &worker, "run-p", Some(0)).await;
    assert!(matches!(error, ClientError::Transient(_)), "{error:?}");
}

#[tokio::test]
async fn a_failed_timer_creation_releases_the_run_without_consuming_a_retry() {
    let rig = Rig::new();
    let wasm = wat::parse_str(SLEEP_TWICE).unwrap();
    let worker = WasmWorker::new(&wasm, rig.transport.clone()).unwrap();
    worker.start("run-r", "wf", 0).await.unwrap();

    let mut registry = Registry::new();
    let guest = worker.clone();
    registry.register_with_options(
        "wf",
        move |ctx, args| {
            let guest = guest.clone();
            async move {
                let execution = guest.execute(ctx, args).await?;
                codec::encode(&execution.output)
            }
        },
        RegistrationOptions::new().retry_policy(RetryPolicy::no_retry()),
    );
    let registry = Arc::new(registry);

    rig.run(&registry, "run-r").await;
    rig.promises
        .resolve("run-r/0", Value::default())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    rig.network.arm("promise.create", Fault::Server);
    rig.run(&registry, "run-r").await;
    rig.network.disarm();

    assert!(rig.promises.get("run-r").await.unwrap().is_pending());
    assert_eq!(rig.task_version("run-r").await.0, "pending");
}
