use std::sync::Arc;

use durable_nats::stream::{ensure_stream, STREAM_NAME};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

async fn broker() -> anyhow::Result<(
    testcontainers::ContainerAsync<GenericImage>,
    async_nats::Client,
    async_nats::jetstream::Context,
)> {
    broker_version("2.14.6").await
}

async fn broker_version(
    version: &str,
) -> anyhow::Result<(
    testcontainers::ContainerAsync<GenericImage>,
    async_nats::Client,
    async_nats::jetstream::Context,
)> {
    let container = start_tied(|| {
        GenericImage::new("nats", version)
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    Ok((container, nc.clone(), async_nats::jetstream::new(nc)))
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn mismatched_partition_bootstrap_preserves_the_live_stream_configuration(
) -> anyhow::Result<()> {
    let (_container, _nc, js) = broker().await?;
    ensure_stream(&js, 2).await?;
    let before: serde_json::Value = js
        .request(format!("STREAM.INFO.{STREAM_NAME}"), &())
        .await?;

    let result = ensure_stream(&js, 1).await;

    assert!(result.is_err());
    let after: serde_json::Value = js
        .request(format!("STREAM.INFO.{STREAM_NAME}"), &())
        .await?;
    assert_eq!(before["config"], after["config"]);
    ensure_stream(&js, 2).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn concurrent_server_bootstraps_agree_on_one_schedulable_stream() -> anyhow::Result<()> {
    let (_container, _nc, js) = broker().await?;
    let barrier = Arc::new(tokio::sync::Barrier::new(12));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let js = js.clone();
        let barrier = Arc::clone(&barrier);
        tasks.spawn(async move {
            barrier.wait().await;
            ensure_stream(&js, 2).await
        });
    }
    while let Some(result) = tasks.join_next().await {
        result??;
    }
    let info: serde_json::Value = js
        .request(format!("STREAM.INFO.{STREAM_NAME}"), &())
        .await?;
    assert_eq!(info["config"]["allow_msg_schedules"], true);
    assert_eq!(
        info["config"]["subject_transform"]["dest"],
        "workflow.requests.{{partition(2,1)}}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn zero_partitions_cannot_bootstrap_a_non_consumable_stream() -> anyhow::Result<()> {
    let (_container, _nc, js) = broker().await?;

    assert!(ensure_stream(&js, 0).await.is_err());

    ensure_stream(&js, 1).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn server_refuses_unroutable_partition_assignments_before_reporting_ready(
) -> anyhow::Result<()> {
    let (_container, nc, js) = broker().await?;
    ensure_stream(&js, 2).await?;
    let mut invalid_readiness = Vec::new();
    for (partitions, assignments) in [(0, vec![]), (2, vec![2])] {
        let (tx, rx) = tokio::sync::watch::channel(true);
        drop(tx);
        let (ready, started) = tokio::sync::oneshot::channel();
        let result = durable_nats::server::serve_with_debug_flag(
            rx,
            nc.clone(),
            js.clone(),
            String::new(),
            durable_nats::protocol::TASK_RETRY_TTL,
            partitions,
            assignments,
            false,
            durable_nats::debug::DebugMode::default(),
            Some(ready),
        )
        .await;

        if result.is_ok() || started.await.is_ok() {
            invalid_readiness.push(partitions);
        }
    }
    assert!(
        invalid_readiness.is_empty(),
        "unroutable servers appeared ready: {invalid_readiness:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn server_rejects_pre_cron_brokers_before_creating_state_or_reporting_ready(
) -> anyhow::Result<()> {
    let (_container, nc, js) = broker_version("2.12-alpine").await?;
    ensure_stream(&js, 1).await?;
    let (tx, rx) = tokio::sync::watch::channel(true);
    drop(tx);
    let (ready, started) = tokio::sync::oneshot::channel();

    let result = durable_nats::server::serve_with_debug_flag(
        rx,
        nc,
        js.clone(),
        String::new(),
        durable_nats::protocol::TASK_RETRY_TTL,
        1,
        vec![],
        false,
        durable_nats::debug::DebugMode::default(),
        Some(ready),
    )
    .await;

    assert!(
        result.is_err(),
        "a broker without cron support appeared ready"
    );
    assert!(started.await.is_err());
    assert!(js
        .get_key_value(durable_nats::constants::KV_BUCKET)
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn serve_commands_reject_old_brokers_without_creating_engine_resources() -> anyhow::Result<()>
{
    let (container, _nc, js) = broker_version("2.12-alpine").await?;
    let port = published_port(&container, 4222).await;
    let url = format!("nats://127.0.0.1:{port}");
    for command in ["serve", "connect-serve"] {
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::process::Command::new(env!("CARGO_BIN_EXE_durable-nats"))
                .args([command, "--nats-url", &url])
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("NATS 2.14 or newer"));
        let info: serde_json::Value = js
            .request(format!("STREAM.INFO.{STREAM_NAME}"), &())
            .await?;
        assert_eq!(info["error"]["err_code"], 10059);
        assert!(js
            .get_key_value(durable_nats::constants::KV_BUCKET)
            .await
            .is_err());
    }
    Ok(())
}
