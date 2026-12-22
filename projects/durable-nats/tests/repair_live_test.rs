//! Live max-deliveries quarantine, healthy-origin progress, and operator repair proof.
//!
//! Run with Docker when the broker and retained-data receipt need verification.
//! Set `DURABLE_REPAIR_NATS_URL` to use an isolated externally started broker
//! when Docker's bridge address pool is unavailable.

use std::time::Duration;

use async_nats::HeaderMap;
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::process::Command;
use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

const BINARY: &str = env!("CARGO_BIN_EXE_durable-nats");
static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

fn test_lock() -> &'static tokio::sync::Mutex<()> {
    TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct TestBroker {
    nats_url: String,
    nc: async_nats::Client,
    kv: async_nats::jetstream::kv::Store,
    _container: Option<testcontainers::ContainerAsync<GenericImage>>,
    shutdown: watch::Sender<bool>,
}

async fn broker(max_deliver: Option<i64>) -> anyhow::Result<TestBroker> {
    let (nats_url, container) = if let Ok(url) = std::env::var("DURABLE_REPAIR_NATS_URL") {
        (url, None)
    } else {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        (format!("nats://127.0.0.1:{port}"), Some(container))
    };
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let (shutdown, shutdown_rx) = watch::channel(true);
    let nc_server = nc.clone();
    let js_server = js.clone();
    let server_url = nats_url.clone();
    tokio::spawn(async move {
        let result = durable_nats::server::serve_with_debug_flag_and_max_deliver(
            shutdown_rx,
            nc_server,
            js_server,
            server_url,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            false,
            durable_nats::debug::DebugMode::default(),
            None,
            max_deliver,
        )
        .await;
        if let Err(error) = result {
            tracing::error!(%error, "repair proof server stopped");
        }
    });

    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(TestBroker {
        nats_url,
        nc,
        kv,
        _container: container,
        shutdown,
    })
}

async fn wait_for_advisory(
    advisories: &mut async_nats::Subscriber,
    stream: &str,
    consumer: &str,
) -> anyhow::Result<u64> {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(message) = advisories.next().await {
            let value: Value = serde_json::from_slice(&message.payload)?;
            if value["stream"] == stream && value["consumer"] == consumer {
                return value["stream_seq"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("advisory omitted stream_seq: {value}"));
            }
        }
        anyhow::bail!("advisory subscription closed")
    })
    .await?
}

async fn wait_for_repaired_promise(
    kv: &async_nats::jetstream::kv::Store,
    origin: &str,
    promise_id: &str,
) -> anyhow::Result<()> {
    let key = durable_nats::store::kv_key(origin);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(entry) = kv.entry(&key).await? {
                let value: Value = serde_json::from_slice(&entry.value)?;
                if value["promises"][promise_id]["id"] == promise_id
                    && value["promises"][promise_id]["state"] == "pending"
                {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

async fn wait_for_pending_promise(
    kv: &async_nats::jetstream::kv::Store,
    origin: &str,
    promise_id: &str,
) -> anyhow::Result<()> {
    let key = durable_nats::store::kv_key(origin);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(entry) = kv.entry(&key).await? {
                let value: Value = serde_json::from_slice(&entry.value)?;
                if value["promises"][promise_id]["id"] == promise_id
                    && value["promises"][promise_id]["state"] == "pending"
                {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn max_deliver_advisory_repair_replays_retained_request() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let broker = broker(Some(2)).await?;
    let origin = "repair-live-origin";
    let promise_id = "repaired-promise";
    let key = durable_nats::store::kv_key(origin);

    // The request remains in WORKFLOW while the origin head is unreadable.
    broker.kv.put(&key, b"not-json".to_vec().into()).await?;

    let mut advisories = broker
        .nc
        .subscribe("$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.>")
        .await?;
    let request = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "repair-live-request",
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": origin
        },
        "data": {
            "id": promise_id,
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "param": {"data": ""},
            "tags": {}
        }
    });
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", "workflow.internal.noreply");
    broker
        .nc
        .publish_with_headers(
            durable_nats::stream::publish_subject(origin),
            headers,
            serde_json::to_vec(&request)?.into(),
        )
        .await?;
    broker.nc.flush().await?;

    let stream_seq = wait_for_advisory(
        &mut advisories,
        durable_nats::stream::STREAM_NAME,
        "workflow-consumer-0",
    )
    .await?;
    assert!(
        stream_seq > 0,
        "max-deliver advisory must identify a stream record"
    );

    // A quarantined origin must not keep a healthy origin on the same
    // partition from making progress before the operator repairs the bad one.
    let healthy_origin = "repair-live-healthy";
    let healthy_promise_id = "healthy-progress";
    let healthy_request = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "repair-live-healthy-request",
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": healthy_origin
        },
        "data": {
            "id": healthy_promise_id,
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "param": {"data": ""},
            "tags": {}
        }
    });
    broker
        .nc
        .publish_with_headers(
            durable_nats::stream::publish_subject(healthy_origin),
            {
                let mut headers = HeaderMap::new();
                headers.insert("Workflow-Reply-To", "workflow.internal.noreply");
                headers
            },
            serde_json::to_vec(&healthy_request)?.into(),
        )
        .await?;
    broker.nc.flush().await?;
    wait_for_pending_promise(&broker.kv, healthy_origin, healthy_promise_id).await?;

    // Restore the valid origin head before replaying the retained request.
    broker
        .kv
        .put(
            &key,
            serde_json::to_vec(&durable_nats::store::OriginState::new(origin))?.into(),
        )
        .await?;

    let sequence = stream_seq.to_string();
    let output = Command::new(BINARY)
        .args([
            "repair",
            "--nats-url",
            broker.nats_url.as_str(),
            "--stream-seq",
            sequence.as_str(),
            "--origin",
            origin,
        ])
        .output()
        .await?;
    assert!(
        output.status.success(),
        "repair failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(receipt["stream"], durable_nats::stream::STREAM_NAME);
    assert_eq!(receipt["stream_seq"], stream_seq);
    assert_eq!(receipt["origin"], origin);
    assert_eq!(receipt["kind"], "promise.create");
    assert_eq!(
        receipt["message_id"],
        format!("durable-repair-{stream_seq}")
    );
    assert_eq!(
        receipt["payload_digest"].as_str().map(str::len),
        Some(64),
        "repair receipt must bind the retained request bytes"
    );
    assert_eq!(receipt["published"], true);

    wait_for_repaired_promise(&broker.kv, origin, promise_id).await?;

    let js = async_nats::jetstream::new(broker.nc.clone());
    let mut stream = js.get_stream(durable_nats::stream::STREAM_NAME).await?;
    let messages_after_first_repair = stream.info().await?.state.messages;
    let second_output = Command::new(BINARY)
        .args([
            "repair",
            "--nats-url",
            broker.nats_url.as_str(),
            "--stream-seq",
            sequence.as_str(),
            "--origin",
            origin,
        ])
        .output()
        .await?;
    assert!(
        second_output.status.success(),
        "second repair failed: {}",
        String::from_utf8_lossy(&second_output.stderr)
    );
    let second_receipt: Value = serde_json::from_slice(&second_output.stdout)?;
    assert_eq!(second_receipt["message_id"], receipt["message_id"]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        stream.info().await?.state.messages,
        messages_after_first_repair,
        "replaying the same retained sequence must be deduplicated"
    );
    broker.shutdown.send(false)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated native NATS broker"]
async fn unlimited_redelivery_does_not_starve_a_healthy_origin() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let broker = broker(None).await?;
    let failing_origin = "unlimited-failing-origin";
    let healthy_origin = "unlimited-healthy-origin";
    let healthy_promise_id = "unlimited-healthy-promise";

    broker
        .kv
        .put(
            &durable_nats::store::kv_key(failing_origin),
            b"not-json".to_vec().into(),
        )
        .await?;

    let request = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "unlimited-failing-request",
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": failing_origin
        },
        "data": {
            "id": "unlimited-failing-promise",
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "param": {"data": ""},
            "tags": {}
        }
    });
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", "workflow.internal.noreply");
    broker
        .nc
        .publish_with_headers(
            durable_nats::stream::publish_subject(failing_origin),
            headers.clone(),
            serde_json::to_vec(&request)?.into(),
        )
        .await?;

    let healthy_request = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "unlimited-healthy-request",
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": healthy_origin
        },
        "data": {
            "id": healthy_promise_id,
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "param": {"data": ""},
            "tags": {}
        }
    });
    broker
        .nc
        .publish_with_headers(
            durable_nats::stream::publish_subject(healthy_origin),
            headers,
            serde_json::to_vec(&healthy_request)?.into(),
        )
        .await?;
    broker.nc.flush().await?;

    wait_for_pending_promise(&broker.kv, healthy_origin, healthy_promise_id).await?;
    broker.shutdown.send(false)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated native NATS broker"]
async fn two_unlimited_failures_starve_a_healthy_origin() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let broker = broker(None).await?;
    let failing_origins = ["unlimited-failing-origin-a", "unlimited-failing-origin-b"];
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", "workflow.internal.noreply");

    for (index, origin) in failing_origins.iter().enumerate() {
        broker
            .kv
            .put(
                &durable_nats::store::kv_key(origin),
                b"not-json".to_vec().into(),
            )
            .await?;
        let request = json!({
            "kind": "promise.create",
            "head": {
                "corrId": format!("unlimited-failing-request-{index}"),
                "version": durable_nats::protocol::VERSION,
                "workflow:origin": origin
            },
            "data": {
                "id": format!("unlimited-failing-promise-{index}"),
                "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
                "param": {"data": ""},
                "tags": {}
            }
        });
        broker
            .nc
            .publish_with_headers(
                durable_nats::stream::publish_subject(origin),
                headers.clone(),
                serde_json::to_vec(&request)?.into(),
            )
            .await?;
    }

    let healthy_origin = "unlimited-healthy-origin-after-two-failures";
    let healthy_promise_id = "unlimited-healthy-promise-after-two-failures";
    let healthy_request = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "unlimited-healthy-request-after-two-failures",
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": healthy_origin
        },
        "data": {
            "id": healthy_promise_id,
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "param": {"data": ""},
            "tags": {}
        }
    });
    broker
        .nc
        .publish_with_headers(
            durable_nats::stream::publish_subject(healthy_origin),
            headers,
            serde_json::to_vec(&healthy_request)?.into(),
        )
        .await?;
    broker.nc.flush().await?;

    let observed = tokio::time::timeout(
        Duration::from_secs(2),
        wait_for_pending_promise(&broker.kv, healthy_origin, healthy_promise_id),
    )
    .await;
    assert!(
        observed.is_err(),
        "healthy origin unexpectedly progressed while two malformed origins occupied the bounded consumer"
    );
    broker.shutdown.send(false)?;
    Ok(())
}
