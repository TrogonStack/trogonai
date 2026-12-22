//! Docker-backed broker and engine-process harness.

use std::time::{Duration, Instant};

use async_nats::jetstream::kv::Store;
use durable_nats::constants::{is_reserved_key, STREAM_NAME};
use durable_nats::protocol::RawRequest;
use durable_nats::store::load_state_direct;
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use testcontainers::{
    core::{IntoContainerPort, Mount, WaitFor},
    ContainerAsync, GenericImage, ImageExt,
};
use tokio::process::{Child, Command};
use trogon_nats::test_support::{published_port, start_tied};

pub struct LiveBroker {
    _container: ContainerAsync<GenericImage>,
    pub nats_url: String,
    pub nc: async_nats::Client,
    pub js: async_nats::jetstream::Context,
    pub kv: Store,
}

impl LiveBroker {
    pub async fn start() -> anyhow::Result<Self> {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_mount(Mount::bind_mount(
                    format!(
                        "{}/tests/fixtures/resource_bounds/nats.conf",
                        env!("CARGO_MANIFEST_DIR")
                    ),
                    "/nats.conf",
                ))
                .with_cmd(["-c", "/nats.conf"])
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

pub struct EngineProcess {
    child: Child,
}

impl EngineProcess {
    pub async fn start(nats_url: &str, partitions: usize) -> anyhow::Result<Self> {
        let child = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
            .args([
                "connect-serve",
                "--nats-url",
                nats_url,
                "--http-addr",
                "127.0.0.1:0",
                "--partitions",
                &partitions.to_string(),
                "--retry-ttl",
                "500",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        Ok(Self { child })
    }

    pub async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

pub async fn rpc(
    nc: &async_nats::Client,
    request: &RawRequest,
    timeout: Duration,
) -> anyhow::Result<Value> {
    let subject = durable_nats::stream::publish_subject(&request.head.origin);
    let inbox = nc.new_inbox();
    let mut replies = nc.subscribe(inbox.clone()).await?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    nc.publish_with_headers(subject, headers, serde_json::to_vec(request)?.into())
        .await?;
    nc.flush().await?;
    let message = tokio::time::timeout(timeout, replies.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for {} reply", request.kind))?
        .ok_or_else(|| anyhow::anyhow!("reply subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

pub async fn wait_for_consumers(
    js: &async_nats::jetstream::Context,
    expected: usize,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let stream = js.get_stream(STREAM_NAME).await?;
        let mut names = stream.consumer_names().try_collect::<Vec<_>>().await?;
        names.sort();
        if names.len() >= expected {
            let mut pending = 0;
            let mut ack_pending = 0;
            for name in &names {
                let info = stream.consumer_info(name).await?;
                pending += info.num_pending;
                ack_pending += info.num_ack_pending;
            }
            if pending == 0 && ack_pending == 0 {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            anyhow::bail!("consumers did not become idle");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn wait_for_blob_gc_control(kv: &Store, timeout: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if kv.entry("blob.gc.control").await?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("blob gc control key was not created");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn wait_origin_quiescent(
    kv: &Store,
    origin: &str,
    timeout: Duration,
) -> anyhow::Result<durable_nats::store::OriginState> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some((state, _)) = load_state_direct(kv, origin).await? {
            let active = state
                .tasks
                .values()
                .any(|task| matches!(task.state.as_str(), "pending" | "acquired" | "suspended"));
            if !active
                && state.task_acquired_at.is_empty()
                && state.timeouts.is_empty()
                && state.messages.is_empty()
            {
                return Ok(state);
            }
        }
        if Instant::now() >= deadline {
            anyhow::bail!("origin {origin} did not become quiescent");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrokerMetrics {
    pub workflow_messages: u64,
    pub workflow_bytes: u64,
    pub kv_messages: u64,
    pub kv_bytes: u64,
    pub kv_keys: usize,
    pub origin_keys: usize,
    pub chunk_keys: usize,
    pub receipt_keys: usize,
    pub reserved_keys: usize,
    pub consumers: usize,
    pub consumer_pending: u64,
    pub consumer_ack_pending: u64,
}

pub async fn measure(
    js: &async_nats::jetstream::Context,
    kv: &Store,
) -> anyhow::Result<BrokerMetrics> {
    let mut stream = js.get_stream(STREAM_NAME).await?;
    let workflow = stream.info().await?.state.clone();
    let mut kv_stream = kv.stream.clone();
    let kv_info = kv_stream.info().await?.state.clone();

    let keys = kv.keys().await?.try_collect::<Vec<String>>().await?;
    let mut origin_keys = 0;
    let mut chunk_keys = 0;
    let mut receipt_keys = 0;
    let mut reserved_keys = 0;
    for key in &keys {
        if key.starts_with("blob.chunk.") {
            chunk_keys += 1;
        } else if key.starts_with("blob.receipt.") {
            receipt_keys += 1;
        } else if is_reserved_key(key) {
            reserved_keys += 1;
        } else {
            origin_keys += 1;
        }
    }

    let mut names = stream.consumer_names().try_collect::<Vec<_>>().await?;
    names.sort();
    let mut consumer_pending = 0;
    let mut consumer_ack_pending: u64 = 0;
    for name in &names {
        let info = stream.consumer_info(name).await?;
        consumer_pending += info.num_pending;
        consumer_ack_pending += info.num_ack_pending as u64;
    }

    Ok(BrokerMetrics {
        workflow_messages: workflow.messages,
        workflow_bytes: workflow.bytes,
        kv_messages: kv_info.messages,
        kv_bytes: kv_info.bytes,
        kv_keys: keys.len(),
        origin_keys,
        chunk_keys,
        receipt_keys,
        reserved_keys,
        consumers: names.len(),
        consumer_pending,
        consumer_ack_pending,
    })
}
