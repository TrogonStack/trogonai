use durable_nats::store::{kv_key, OriginState};
use durable_nats::stream::{ensure_kv, ensure_stream, publish_subject, subscribe};
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::process::Command;
use trogon_nats::test_support::RestartableTestServer;

async fn pending(url: &str, partitions: usize) -> anyhow::Result<Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
        .args([
            "pending",
            "--nats-url",
            url,
            "--partitions",
            &partitions.to_string(),
        ])
        .kill_on_drop(true)
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pending_observes_timers_after_the_status_page_and_fails_closed() -> anyhow::Result<()> {
    let broker = RestartableTestServer::start_with_jetstream().await;
    let url = format!("nats://{}", broker.address());
    let nc = trogon_nats::test_support::connect_nats_when_ready!(&url)?;
    let js = async_nats::jetstream::new(nc);
    ensure_stream(&js, 1).await?;
    let kv = ensure_kv(&js).await?;
    assert!(
        pending(&url, 1).await.is_err(),
        "missing partition consumer"
    );
    let _consumers = subscribe(&js, &[0]).await?;
    assert_eq!(pending(&url, 1).await?["idle"], true);
    for i in 0..129 {
        let state = OriginState::new(&format!("completed-{i}"));
        kv.put(kv_key(&state.origin), serde_json::to_vec(&state)?.into())
            .await?;
    }
    kv.put("clock.test", "1".into()).await?;
    let quiet = pending(&url, 1).await?;
    assert_eq!(quiet["counts"]["origins"], 129);
    assert_eq!(quiet["idle"], true);
    let state = OriginState::new("waiting");
    let key = kv_key(&state.origin);
    let mut data = serde_json::to_value(state)?;
    data["promises"]["timer"] = json!({
        "id":"timer", "state":"pending", "timeoutAt":4102444800000_i64,
        "param":{}, "value":{}, "tags":{"workflow:timer":"true"}, "createdAt":123
    });
    kv.put(&key, serde_json::to_vec(&data)?.into()).await?;
    let waiting = pending(&url, 1).await?;
    assert_eq!(waiting["counts"]["pendingPromises"], 1);
    assert_eq!(waiting["counts"]["pendingRequests"], 0);
    assert_eq!(waiting["idle"], false);
    kv.put(&key, "broken".into()).await?;
    assert!(pending(&url, 1).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pending_aggregates_work_from_partition_one() -> anyhow::Result<()> {
    let broker = RestartableTestServer::start_with_jetstream().await;
    let url = format!("nats://{}", broker.address());
    let nc = trogon_nats::test_support::connect_nats_when_ready!(&url)?;
    let js = async_nats::jetstream::new(nc);
    ensure_stream(&js, 2).await?;
    let _kv = ensure_kv(&js).await?;
    let mut consumers = subscribe(&js, &[0, 1]).await?;

    let mut partition_one_messages = 0;
    for i in 0..64 {
        js.publish(
            publish_subject(&format!("partition-probe-{i}")),
            bytes::Bytes::from_static(b"request"),
        )
        .await?
        .await?;
        let info = consumers[1].info().await?;
        if info.num_pending >= 2 {
            partition_one_messages = info.num_pending;
            break;
        }
    }
    anyhow::ensure!(
        partition_one_messages >= 2,
        "did not route work to partition 1"
    );
    let pending_only = pending(&url, 2).await?;
    let partition_zero = consumers[0].info().await?.num_pending;
    let partition_one = consumers[1].info().await?.num_pending;
    assert_eq!(
        pending_only["counts"]["pendingRequests"].as_u64(),
        Some(partition_zero + partition_one)
    );

    let mut messages = consumers[1].messages().await?;
    let _unacknowledged = messages.next().await.transpose()?;
    let observed = pending(&url, 2).await?;
    assert!(
        observed["counts"]["unacknowledgedRequests"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    Ok(())
}
