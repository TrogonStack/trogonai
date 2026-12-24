#![allow(dead_code)]

pub mod guests;
pub mod subscriptions;

use std::net::TcpListener;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::network::{NatsNetwork, Network, Transport};
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use trogon_nats::test_support::{published_port, start_tied};

const READY_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Nats,
    Connect,
}

impl Path {
    pub const ALL: [Path; 2] = [Path::Nats, Path::Connect];
}

pub struct LiveServer {
    pub nats_url: String,
    pub http_url: String,
    monitor_url: String,
    _nats: Option<ContainerAsync<GenericImage>>,
    _server: tokio::process::Child,
}

pub fn server_binary() -> std::path::PathBuf {
    match std::env::var_os("DURABLE_NATS_E2E_BINARY").filter(|path| !path.is_empty()) {
        Some(path) => path.into(),
        None => {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/durable-nats")
        }
    }
}

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind port 0");
    listener.local_addr().expect("local_addr").port()
}

async fn wait_for_http(addr: &str) {
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("server did not listen on {addr} within {READY_TIMEOUT:?}");
}

impl LiveServer {
    pub async fn start() -> Self {
        Self::start_with_binary(server_binary()).await
    }

    pub async fn start_with_binary(binary: std::path::PathBuf) -> Self {
        assert!(
            binary.exists(),
            "durable-nats binary not found at {binary:?}; run `cargo build` in projects/durable-nats or set DURABLE_NATS_E2E_BINARY"
        );
        let (nats, nats_url, monitor_url) = if let Ok(nats_url) =
            std::env::var("DURABLE_WASM_LIVE_NATS_URL")
        {
            assert!(
                nats_url.starts_with("nats://127.0.0.1:") || nats_url.starts_with("nats://[::1]:"),
                "DURABLE_WASM_LIVE_NATS_URL must use a literal loopback address"
            );
            let monitor_url = std::env::var("DURABLE_WASM_LIVE_MONITOR_URL")
                .expect("DURABLE_WASM_LIVE_MONITOR_URL is required with an external broker");
            (None, nats_url, monitor_url)
        } else {
            let nats = start_tied(|| {
                GenericImage::new("nats", "2.14.6")
                    .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                    .with_exposed_port(4222.tcp())
                    .with_exposed_port(8222.tcp())
                    .with_cmd(vec!["--jetstream", "-m", "8222"])
                    .with_startup_timeout(READY_TIMEOUT)
            })
            .await
            .expect("start NATS container");
            let nats_port = published_port(&nats, 4222).await;
            let nats_url = format!("nats://127.0.0.1:{nats_port}");
            let monitor_port = published_port(&nats, 8222).await;
            let monitor_url = format!("http://127.0.0.1:{monitor_port}");
            (Some(nats), nats_url, monitor_url)
        };

        let http_addr = format!("127.0.0.1:{}", pick_free_port());
        let server = tokio::process::Command::new(binary)
            .args(["connect-serve", "--nats-url", &nats_url])
            .args(["--partitions", "1", "--http-addr", &http_addr])
            .stdout(Stdio::null())
            .stderr(if std::env::var_os("LIVE_SERVER_LOG").is_some() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true)
            .spawn()
            .expect("spawn durable-nats connect-serve");
        wait_for_http(&http_addr).await;
        tokio::time::sleep(Duration::from_secs(1)).await;

        Self {
            nats_url,
            http_url: format!("http://{http_addr}"),
            monitor_url,
            _nats: nats,
            _server: server,
        }
    }

    // The normal kill-on-drop teardown discards the engine's last OTLP batch.
    #[cfg(unix)]
    pub async fn shutdown(mut self) {
        use rustix::process::{kill_process, Pid, Signal};
        let pid = Pid::from_raw(self._server.id().expect("running engine") as i32).unwrap();
        kill_process(pid, Signal::TERM).expect("signal engine");
        let status = tokio::time::timeout(Duration::from_secs(30), self._server.wait())
            .await
            .expect("engine shutdown timeout")
            .expect("wait for engine");
        assert!(status.success(), "engine shutdown failed");
    }

    pub async fn capture(&self, origin: &str, id: &str) -> Vec<u8> {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("capture.json");
        let status = tokio::process::Command::new(server_binary())
            .args(["wasm-capture", "--nats-url", &self.nats_url])
            .args(["--origin", origin, "--run", id, "--output"])
            .arg(&file)
            .kill_on_drop(true)
            .status()
            .await
            .expect("spawn durable-nats wasm-capture");
        assert!(status.success(), "capture failed for {id}");
        std::fs::read(file).unwrap()
    }

    pub async fn wait_for_workers(&self, group: &str, ids: &[u64]) {
        subscriptions::wait(&self.monitor_url, group, ids, READY_TIMEOUT)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }

    pub async fn wait_for_worker_tasks<'a>(
        &self,
        group: &str,
        workers: impl IntoIterator<Item = (&'a str, u64, &'a mut subscriptions::WorkerTask)>,
    ) {
        subscriptions::wait_for_tasks(&self.monitor_url, group, workers, READY_TIMEOUT)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }

    pub async fn transport(&self, path: Path, origin: &str) -> Arc<Transport> {
        let network: Arc<dyn Network> = match path {
            Path::Nats => Arc::new(
                NatsNetwork::connect(&self.nats_url, origin)
                    .await
                    .expect("connect NATS"),
            ),
            Path::Connect => Arc::new(ConnectNetwork::new(
                self.nats_url.clone(),
                origin,
                self.http_url.clone(),
            )),
        };
        Arc::new(Transport::new(network, origin))
    }
}
