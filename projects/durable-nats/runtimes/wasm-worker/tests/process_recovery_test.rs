mod common;
#[path = "common/compare.rs"]
mod compare;

use std::env;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::network::{NatsNetwork, Network, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::wire::Task;
use durable_nats_sdk::worker::{Worker, WorkerConfig};
use durable_nats_sdk::ProviderKey;
use durable_nats_wasm_worker::{
    Body, Capture, HttpClient, HttpError, HttpOutcome, HttpRequest, HttpResponse, HttpStatus,
    Outcome, WasmWorker,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

const GUEST: &str = "examples/wit-guest/target/wit-guest.wasm";
const INVENTORY: &str = "https://inventory.example.test/reservations";
const PROVIDER_ADDR: &str = "WIT_TEST_PROVIDER_ADDR";
const DELIVERY_ID: &str = "WIT_TEST_DELIVERY_ID_FILE";
const LEASE_MS: i64 = 3_000;

// Forward each guest request to the parent, which owns the reservation across
// both worker lifetimes and can withhold the POST reply until the worker dies.
struct Inventory(SocketAddr);

#[async_trait]
impl HttpClient for Inventory {
    async fn send(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut socket = TcpStream::connect(self.0).await.unwrap();
        socket
            .write_all(&serde_json::to_vec(request).unwrap())
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
        let mut reply = Vec::new();
        socket.read_to_end(&mut reply).await.unwrap();
        Ok(serde_json::from_slice(&reply).unwrap())
    }
}

async fn run_worker(provider: SocketAddr, wasm: &[u8]) {
    let nats = env::var("WIT_TEST_NATS").unwrap();
    let origin = env::var("WIT_TEST_ORIGIN").unwrap();
    let network: Arc<dyn Network> = match env::var("WIT_TEST_CONNECT") {
        Ok(url) => Arc::new(ConnectNetwork::new(&nats, &origin, url)),
        Err(_) => Arc::new(NatsNetwork::connect(&nats, &origin).await.unwrap()),
    };
    let transport = Arc::new(Transport::new(network, &origin));
    let guest = WasmWorker::new(wasm, transport.clone())
        .unwrap()
        .http_client(Arc::new(Inventory(provider)));
    let config = WorkerConfig::new(&nats, "wasm", std::process::id().to_string(), LEASE_MS);
    let mut worker = Worker::new(
        config,
        guest.registry("wf"),
        transport,
        Arc::new(DependencyMap::new()),
    );
    if let Some(path) = env::var_os(DELIVERY_ID) {
        let (delivery, cid) = common::subscriptions::delivery(&nats, &origin).await;
        worker = worker.with_delivery_network(delivery);
        let staged = std::path::Path::new(&path).with_extension("staged");
        std::fs::write(&staged, cid.to_string()).unwrap();
        std::fs::rename(staged, path).unwrap();
    }
    worker.start().await.unwrap();
}

fn spawn_worker(
    server: &LiveServer,
    path: Path,
    origin: &str,
    provider: &TcpListener,
    delivery_id: Option<&std::path::Path>,
) -> Child {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "reservation_survives_worker_process_loss",
            "--nocapture",
        ])
        .env(PROVIDER_ADDR, provider.local_addr().unwrap().to_string())
        .env("WIT_TEST_NATS", &server.nats_url)
        .env("WIT_TEST_ORIGIN", origin)
        .env_remove(DELIVERY_ID)
        .env_remove("WIT_TEST_CONNECT")
        .kill_on_drop(true);
    if let Some(path) = delivery_id {
        command.env(DELIVERY_ID, path);
    }
    if path == Path::Connect {
        command.env("WIT_TEST_CONNECT", &server.http_url);
    }
    command.spawn().unwrap()
}

async fn request(provider: &TcpListener, worker: &mut Child) -> (TcpStream, HttpRequest) {
    let (mut socket, _) = tokio::select! {
        socket = provider.accept() => socket.unwrap(),
        status = worker.wait() => panic!("worker exited before sending a request: {status:?}"),
    };
    let mut bytes = Vec::new();
    socket.read_to_end(&mut bytes).await.unwrap();
    (socket, serde_json::from_slice(&bytes).unwrap())
}

async fn lease(transport: &Transport, worker: &Child) -> Task {
    let response = transport
        .send("task.get", json!({"id": "run"}))
        .await
        .unwrap();
    let task: Task = serde_json::from_value(response.data["task"].clone()).unwrap();
    assert_eq!(task.state, "acquired");
    assert_eq!(task.pid, Some(worker.id().unwrap().to_string()));
    assert_eq!(task.ttl, Some(LEASE_MS));
    task
}

#[derive(Debug, Clone, Copy)]
enum Receipt {
    Confirmed,
    Expired,
}

async fn recover(server: &LiveServer, path: Path, origin: &str, wasm: &[u8], receipt: Receipt) {
    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transport = server.transport(path, origin).await;
    let promises = PromiseClient::new(transport.clone());
    let dir = tempfile::tempdir().unwrap();
    let delivery_id = dir.path().join("delivery-id");
    let mut first = spawn_worker(server, path, origin, &provider, Some(&delivery_id));
    tokio::select! {
        biased;
        status = first.wait() => panic!("worker exited during startup: {status:?}"),
        () = async {
            timeout(Duration::from_secs(30), async {
                while !delivery_id.try_exists().unwrap() {
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("worker did not report its delivery connection during startup");
            let cid = std::fs::read_to_string(&delivery_id)
                .unwrap()
                .parse::<u64>()
                .unwrap();
            server.wait_for_workers("wasm", &[cid]).await;
        } => (),
    }
    WasmWorker::new(wasm, transport.clone())
        .unwrap()
        .start("run", "wf", 42)
        .await
        .unwrap();

    let (unanswered, post) = request(&provider, &mut first).await;
    let key = ProviderKey::from_parts(origin, "run", "run/0");
    assert_eq!(post.method.as_str(), "POST");
    assert_eq!(post.url.as_str(), INVENTORY);
    assert_eq!(post.body.as_bytes(), format!("{key}:42").as_bytes());
    let accepted = post.body;
    let before = lease(&transport, &first).await;
    assert!(promises.get("run/0").await.unwrap().is_pending());
    first.kill().await.unwrap();
    drop(unanswered);

    let mut second = spawn_worker(server, path, origin, &provider, None);
    let (mut reply, lookup) = request(&provider, &mut second).await;
    assert_eq!(lookup.method.as_str(), "GET", "duplicate provider write");
    assert_eq!(lookup.url.as_str(), format!("{INVENTORY}/{key}"));
    let after = lease(&transport, &second).await;
    assert_ne!(before.pid, after.pid);
    assert_eq!(after.version, before.version + 1);
    assert_eq!((before.attempt, after.attempt), (Some(1), Some(2)));
    let interrupted = promises.get("run/0").await.unwrap();
    assert!(interrupted.is_rejected());
    assert_eq!(
        interrupted.value.headers.unwrap()["workflow:error"],
        "interrupted"
    );
    let (status, body, expected) = match receipt {
        Receipt::Confirmed => (200, accepted, 42),
        Receipt::Expired => (410, Body::default(), -1),
    };
    let response = HttpResponse {
        status: HttpStatus::new(status),
        body,
    };
    reply
        .write_all(&serde_json::to_vec(&response).unwrap())
        .await
        .unwrap();
    reply.shutdown().await.unwrap();

    let root = loop {
        let root = promises.get("run").await.unwrap();
        if root.is_settled() {
            break root;
        }
        tokio::select! {
            _ = provider.accept() => panic!("unexpected third provider request"),
            status = second.wait() => panic!("replacement exited before settlement: {status:?}"),
            () = sleep(Duration::from_millis(50)) => (),
        }
    };
    second.kill().await.unwrap();
    assert!(root.is_resolved());
    assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(expected));
    let get = promises.get("run/1").await.unwrap();
    assert!(get.is_resolved());
    assert_eq!(
        codec::decode::<HttpOutcome>(&get.value).unwrap(),
        Some(HttpOutcome::Response(response))
    );
    let bytes = server.capture(origin, "run").await;
    compare::compare(&bytes, wasm).await;
    let capture = Capture::parse(&bytes).unwrap();
    let replay = capture.replay(wasm, None).await.original;
    assert_eq!(replay.outcome, Outcome::Match);
    assert_eq!((replay.denied_writes, replay.denied_subscriptions), (0, 0));
    eprintln!(
        "{path:?} {receipt:?}: pid {:?} -> {:?}, task version {} -> {}, one POST, one GET, replay matched",
        before.pid, after.pid, before.version, after.version
    );
}

#[tokio::test]
#[ignore = "requires the compiled WIT guest, Docker and the engine"]
async fn reservation_survives_worker_process_loss() {
    let wasm = std::fs::read(GUEST).unwrap();
    if let Ok(addr) = env::var(PROVIDER_ADDR) {
        return run_worker(addr.parse().unwrap(), &wasm).await;
    }
    let server = LiveServer::start().await;
    for (path, origin, receipt) in [
        (Path::Nats, "lost-wit-nats", Receipt::Confirmed),
        (Path::Connect, "lost-wit-connect", Receipt::Confirmed),
        (Path::Nats, "expired-wit-nats", Receipt::Expired),
        (Path::Connect, "expired-wit-connect", Receipt::Expired),
    ] {
        timeout(
            Duration::from_secs(90),
            recover(&server, path, origin, &wasm, receipt),
        )
        .await
        .unwrap_or_else(|_| panic!("{path:?} {receipt:?} worker recovery timed out"));
    }
}
