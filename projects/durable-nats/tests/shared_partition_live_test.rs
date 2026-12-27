//! Exercise JetStream pull distribution and redelivery across real engine processes.
#![cfg(unix)]

use std::collections::HashSet;
use std::process::Stdio;
use std::time::Duration;

use async_nats::jetstream::consumer::PullConsumer;
use durable_nats::protocol::{new_corr_id, VERSION};
use durable_nats::stream::{publish_subject, STREAM_NAME};
use futures::future::try_join_all;
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;
use trogon_nats::test_support::RestartableTestServer;

const ORIGIN: &str = "contended";
const START_TIMEOUT: Duration = Duration::from_secs(20);

async fn start_engine(url: &str) -> anyhow::Result<Child> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
        .args([
            "serve",
            "--nats-url",
            url,
            "--partitions",
            "1",
            "--replicas",
            "1",
            "--partition-concurrency",
            "4",
        ])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(START_TIMEOUT, async {
        while let Some(line) = lines.next_line().await? {
            if line.contains("Server started.") {
                return Ok(child);
            }
        }
        anyhow::bail!("engine exited before readiness: {:?}", child.try_wait()?)
    })
    .await?
}

async fn submit(
    nc: &async_nats::Client,
    kind: &str,
    data: Value,
) -> anyhow::Result<async_nats::Subscriber> {
    let inbox = nc.new_inbox();
    let sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let envelope = json!({
        "kind":kind,
        "head":{"corrId":new_corr_id(), "version":VERSION, "workflow:origin":ORIGIN},
        "data":data,
    });
    nc.publish_with_headers(
        publish_subject(ORIGIN),
        headers,
        serde_json::to_vec(&envelope)?.into(),
    )
    .await?;
    Ok(sub)
}

async fn reply(mut sub: async_nats::Subscriber) -> anyhow::Result<Value> {
    let msg = sub
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("reply subscription closed"))?;
    let reply: Value = serde_json::from_slice(&msg.payload)?;
    anyhow::ensure!(reply["head"]["status"] == 200, "unexpected reply {reply}");
    Ok(reply["data"].clone())
}

async fn responders(nc: &async_nats::Client) -> anyhow::Result<HashSet<String>> {
    let replies = try_join_all((0..16).map(|_| async {
        let response = reply(submit(nc, "engine.info", json!({})).await?).await?;
        Ok::<_, anyhow::Error>(response["instanceId"].as_str().unwrap().to_owned())
    }))
    .await?;
    Ok(replies.into_iter().collect())
}

async fn wait_for_pulls(consumer: &mut PullConsumer, count: usize) -> anyhow::Result<()> {
    timeout(START_TIMEOUT, async {
        loop {
            let info = consumer.info().await?;
            if info.num_waiting == count && info.num_ack_pending == 0 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

fn create(id: usize) -> Value {
    json!({
        "id": format!("shared-{id}"),
        "timeoutAt": chrono::Utc::now().timestamp_millis() + 600_000,
        "param": {"data":""},
        "tags": {}
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn two_engines_share_one_partition_and_redeliver_after_loss() -> anyhow::Result<()> {
    let broker = RestartableTestServer::start_with_jetstream().await;
    let url = format!("nats://{}", broker.address());
    let nc = trogon_nats::test_support::connect_nats_when_ready!(&url)?;
    let js = async_nats::jetstream::new(nc.clone());
    let nc = &nc;
    let mut first = start_engine(&url).await?;
    let stream = js.get_stream(STREAM_NAME).await?;
    let mut consumer: PullConsumer = stream
        .get_consumer("workflow-consumer-0")
        .await
        .map_err(anyhow::Error::from_boxed)?;
    assert_eq!(consumer.info().await?.config.max_ack_pending, 8);
    let before = timeout(START_TIMEOUT, responders(nc)).await??;
    assert_eq!(before.len(), 1);

    let mut second = start_engine(&url).await?;
    wait_for_pulls(&mut consumer, 2).await?;
    let both = timeout(START_TIMEOUT, responders(nc)).await??;
    assert!(both.is_superset(&before));
    assert_eq!(both.len(), 2);

    // Different IDs race on the same origin revision. Each ID is also retried
    // while both processes are live.
    timeout(
        START_TIMEOUT,
        try_join_all((0..32).map(|i| async move {
            let sub = submit(nc, "promise.create", create(i % 16)).await?;
            reply(sub).await
        })),
    )
    .await??;

    let outcomes = timeout(
        START_TIMEOUT,
        try_join_all((0..8).map(|i| async move {
            let input = json!({"id": "shared-0", "state": "resolved", "value": {"data": format!("result-{i}")}});
            let settled = reply(submit(nc, "promise.settle", input).await?).await?;
            Ok::<_, anyhow::Error>(settled["promise"].clone())
        })),
    ).await??;
    let winner = &outcomes[0];
    assert_eq!(winner["settlementSeq"], 1);
    assert_eq!(winner["state"], "resolved");
    assert!(outcomes.iter().all(|result| result == winner));

    // Freeze a process with a pull outstanding, then force one delivery to
    // remain unacknowledged until JetStream hands it to the survivor.
    wait_for_pulls(&mut consumer, 2).await?;
    assert!(Command::new("kill")
        .args(["-STOP", &first.id().unwrap().to_string()])
        .status()
        .await?
        .success());
    let requests = try_join_all((16..24).map(|i| submit(nc, "promise.create", create(i)))).await?;
    nc.flush().await?;
    timeout(START_TIMEOUT, async {
        loop {
            let info = consumer.info().await?;
            if info.num_pending == 0 && info.num_ack_pending == 1 && info.num_waiting == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    first.kill().await?;
    let budget = consumer.info().await?.config.ack_wait + START_TIMEOUT;
    timeout(budget, try_join_all(requests.into_iter().map(reply))).await??;
    wait_for_pulls(&mut consumer, 1).await?;
    let after = timeout(START_TIMEOUT, responders(nc)).await??;
    assert_eq!(after, both.difference(&before).cloned().collect());

    timeout(
        START_TIMEOUT,
        try_join_all((0..24).map(|i| async move {
            let id = format!("shared-{i}");
            let result = reply(submit(nc, "promise.get", json!({"id":id})).await?).await?;
            assert_eq!(result["promise"]["id"], id);
            if i == 0 {
                assert_eq!(&result["promise"], winner);
            } else {
                assert_eq!(result["promise"]["state"], "pending");
            }
            Ok::<_, anyhow::Error>(())
        })),
    )
    .await??;
    second.kill().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn added_engines_receive_work_without_repartitioning() -> anyhow::Result<()> {
    let broker = RestartableTestServer::start_with_jetstream().await;
    let url = format!("nats://{}", broker.address());
    let nc = trogon_nats::test_support::connect_nats_when_ready!(&url)?;
    let js = async_nats::jetstream::new(nc.clone());
    let mut engines = Vec::new();
    for _ in 0..3 {
        engines.push(start_engine(&url).await?);
    }
    let stream = js.get_stream(STREAM_NAME).await?;
    let mut consumer: PullConsumer = stream
        .get_consumer("workflow-consumer-0")
        .await
        .map_err(anyhow::Error::from_boxed)?;
    wait_for_pulls(&mut consumer, 3).await?;
    let before = timeout(START_TIMEOUT, responders(&nc)).await??;
    assert_eq!(before.len(), 3);

    let mut observed = before.clone();
    timeout(START_TIMEOUT * 4, async {
        for expected in 4..=6 {
            let traffic = async {
                while observed.len() < expected {
                    observed.extend(responders(&nc).await?);
                }
                Ok::<_, anyhow::Error>(())
            };
            let (engine, ()) = tokio::try_join!(start_engine(&url), traffic)?;
            engines.push(engine);
            assert_eq!(observed.len(), expected);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert_eq!(observed.difference(&before).count(), 3);
    wait_for_pulls(&mut consumer, 6).await?;
    assert_eq!(stream.get_info().await?.state.consumer_count, 1);
    for mut engine in engines {
        engine.kill().await?;
    }
    Ok(())
}
