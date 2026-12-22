use std::net::SocketAddr;
use std::time::Duration;

use durable_nats::protocol::TASK_RETRY_TTL;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use trogon_nats::test_support::{published_port, start_tied};

pub struct Broker {
    _container: testcontainers::ContainerAsync<GenericImage>,
    pub nats_url: String,
    pub nc: async_nats::Client,
    pub js: async_nats::jetstream::Context,
    pub kv: async_nats::jetstream::kv::Store,
}

impl Broker {
    pub async fn start() -> anyhow::Result<Self> {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        let nats_url = format!("nats://127.0.0.1:{port}");
        let nc = {
            let __nats_address = &nats_url;
            trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
            async_nats::connect(__nats_address).await
        }?;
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

pub struct RunningServer {
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl RunningServer {
    pub async fn stop(self) {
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

pub async fn start_nats_server(broker: &Broker) -> anyhow::Result<RunningServer> {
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

pub async fn start_http_server(broker: &Broker) -> anyhow::Result<(SocketAddr, RunningServer)> {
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
