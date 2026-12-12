use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::network::{worker_subject, NatsNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use futures::StreamExt;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn maximum_origins_keep_http_nats_timers_and_workers_isolated() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let (completed, mut received) = tokio::sync::mpsc::channel(2);
    let origins = ["o".repeat(4096), "o".repeat(4095) + "z"];
    let mut workers = Vec::new();
    let mut promise_clients = Vec::new();
    for (index, origin) in origins.iter().enumerate() {
        let mut client =
            Client::connect(ClientConfig::new(&nats_url, &http_url).group(origin)).await?;
        let completed = completed.clone();
        client.register("long-origin-flow", move |ctx, _| {
            let completed = completed.clone();
            async move {
                ctx.sleep(Duration::from_secs(2)).await?;
                completed.send(index).await.unwrap();
                codec::encode(&index)
            }
        });
        promise_clients.push(client.promises());
        workers.push(tokio::spawn(async move { client.start().await }));
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if reqwest::get(format!("{http_url}/health")).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let observer = async_nats::connect(&nats_url).await?;
    let js = async_nats::jetstream::new(observer);
    let stream = js.get_stream("WORKFLOW").await?;
    let consumer = stream
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            filter_subject: "workflow.requests.>".to_owned(),
            ..Default::default()
        })
        .await?;
    let mut deliveries = consumer.messages().await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for (origin, promises) in origins.iter().zip(&promise_clients) {
        promises
            .create(
                CreateOptions::new("same-workflow-id", i64::MAX)
                    .tag(
                        "workflow:target",
                        format!("nats://{}", worker_subject(origin)),
                    )
                    .tag("workflow:fn", "long-origin-flow"),
            )
            .await?;
    }
    let mut completed_indices = std::collections::HashSet::new();
    tokio::time::timeout(Duration::from_secs(8), async {
        while completed_indices.len() < 2 {
            completed_indices.insert(
                received
                    .recv()
                    .await
                    .expect("workflow completion channel closed"),
            );
        }
    })
    .await
    .expect("both workflows must resume from native timer delivery without polling");
    let mut timer_origins = std::collections::HashSet::new();
    let mut observed = Vec::new();
    let timer_receipt = tokio::time::timeout(Duration::from_secs(5), async {
        while timer_origins.len() < 2 {
            let message = deliveries.next().await.unwrap().unwrap();
            let body: serde_json::Value = serde_json::from_slice(&message.payload).unwrap();
            observed.push((
                body["kind"].as_str().unwrap_or_default().to_owned(),
                body["data"]["id"].as_str().unwrap_or_default().to_owned(),
                body["head"]["workflow:origin"]
                    .as_str()
                    .unwrap_or_default()
                    .len(),
            ));
            if body["kind"] == "promise.timeout" && body["data"]["id"] == "same-workflow-id/0" {
                timer_origins.insert(body["head"]["workflow:origin"].as_str().unwrap().to_owned());
            }
            message.ack().await.unwrap();
        }
    })
    .await;
    assert!(
        timer_receipt.is_ok(),
        "both original origins must appear in native broker timer deliveries: {observed:?}"
    );
    assert_eq!(timer_origins, origins.iter().cloned().collect());
    for (index, origin) in origins.iter().enumerate() {
        let network = Arc::new(NatsNetwork::connect(&nats_url, origin).await?);
        let promises = PromiseClient::new(Arc::new(Transport::new(network, origin)));
        let value = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let promise = promises.get("same-workflow-id").await.unwrap();
                if promise.is_resolved() {
                    break codec::decode::<usize>(&promise.value).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert_eq!(value, Some(index));
    }
    for worker in workers {
        worker.abort();
        let _ = worker.await;
    }
    live.close().await?;
    Ok(())
}
