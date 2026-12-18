#![allow(dead_code)]

pub mod guests;

use std::net::TcpListener;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::network::{NatsNetwork, Network, Transport};
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use trogon_nats::test_support::StartTied;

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

fn server_binary() -> std::path::PathBuf {
    match std::env::var_os("DURABLE_NATS_BIN") {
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
        let binary = server_binary();
        assert!(
            binary.exists(),
            "durable-nats binary not found at {binary:?}; run `cargo build` in durable-execution or set DURABLE_NATS_BIN"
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
            let nats = GenericImage::new("nats", "2.14.6")
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_exposed_port(4222.tcp())
                .with_exposed_port(8222.tcp())
                .with_cmd(vec!["--jetstream", "-m", "8222"])
                .with_startup_timeout(READY_TIMEOUT)
                .start_tied()
                .await
                .expect("start NATS container");
            let nats_port = nats.get_host_port_ipv4(4222).await.expect("NATS port");
            let nats_url = format!("nats://127.0.0.1:{nats_port}");
            let monitor_port = nats
                .get_host_port_ipv4(8222)
                .await
                .expect("NATS monitor port");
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

    pub async fn wait_for_workers(&self, group: &str, count: usize) {
        let subject = format!("workers.{group}");
        let url = format!("{}/subsz?subs=1&test={subject}", self.monitor_url);
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(response) = reqwest::get(&url).await {
                if let Ok(body) = response.json::<serde_json::Value>().await {
                    let subscribed = body["subscriptions_list"]
                        .as_array()
                        .map_or(0, |subs| subs.len());
                    if subscribed >= count {
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("fewer than {count} workers subscribed to {subject} within {READY_TIMEOUT:?}");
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
