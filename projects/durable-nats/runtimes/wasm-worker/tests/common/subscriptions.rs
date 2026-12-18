use durable_nats_sdk::network::NatsNetwork;
use std::{sync::Arc, time::Duration};

use reqwest::{redirect::Policy, Client};
use tokio::time::{sleep, timeout};

// Use the actual delivery connection, not the separate request transport.
pub async fn delivery(url: &str, origin: &str) -> (Arc<NatsNetwork>, u64) {
    let client = timeout(Duration::from_secs(30), async_nats::connect(url))
        .await
        .ok()
        .and_then(Result::ok)
        .expect("worker delivery connection failed");
    let cid = client.server_info().client_id;
    assert_ne!(cid, 0, "broker did not provide a client ID");
    (Arc::new(NatsNetwork::from_client(client, origin)), cid)
}

pub async fn wait(
    monitor_url: &str,
    group: &str,
    ids: &[u64],
    ready_timeout: Duration,
) -> Result<(), String> {
    let count = ids.len();
    assert!(count > 0);
    let subject = format!("workers.{group}");
    let url = format!("{monitor_url}/subsz?subs=1&test=workers.{group}");
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|_| "failed to initialize NATS monitor client".to_owned())?;
    let mut last = "no completed monitor request".to_owned();
    timeout(ready_timeout, async {
        loop {
            last = match probe(&client, &url, &subject, ids).await {
                Ok(n) if n >= count => return,
                Ok(n) => format!("observed subscription count: {n}"),
                Err(reason) => reason,
            };
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| {
        format!(
            "timed out after {ready_timeout:?} waiting for {count} workers on workers.{group}, \
             last /subsz observation: {last}"
        )
    })
}

async fn probe(client: &Client, url: &str, subject: &str, ids: &[u64]) -> Result<usize, String> {
    let response = client.get(url).send().await.map_err(transport_error)?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(transport_error)?;
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "malformed JSON".to_owned())?;
    match body.get("subscriptions_list") {
        Some(serde_json::Value::Array(subs)) => Ok(ids
            .iter()
            .filter(|&&cid| {
                subs.iter()
                    .any(|sub| sub["cid"].as_u64() == Some(cid) && sub["subject"] == subject)
            })
            .count()),
        Some(_) => Err("subscriptions_list is not an array".to_owned()),
        None => Err("missing subscriptions_list".to_owned()),
    }
}

fn transport_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "transport timeout"
    } else if error.is_connect() {
        "transport connection failed"
    } else {
        "transport error"
    }
    .to_owned()
}

pub type WorkerTask = tokio::task::JoinHandle<durable_nats_sdk::error::Result<()>>;

pub async fn wait_for_tasks<'a>(
    monitor_url: &str,
    group: &str,
    workers: impl IntoIterator<Item = (&'a str, u64, &'a mut WorkerTask)>,
    ready_timeout: Duration,
) -> Result<(), String> {
    use durable_nats_sdk::error::ClientError;
    use futures::{stream::FuturesUnordered, StreamExt};

    let mut ids = Vec::new();
    let mut exits = workers
        .into_iter()
        .map(|(name, cid, task)| {
            ids.push(cid);
            async move { (name, task.await) }
        })
        .collect::<FuturesUnordered<_>>();

    tokio::select! {
        biased;
        Some((name, exit)) = exits.next() => {
            let reason = match exit {
                Ok(Ok(())) => "stopped",
                Ok(Err(ClientError::ConnectionError(_))) => "connection failed",
                Ok(Err(ClientError::NetworkError(_))) => "network error",
                Ok(Err(ClientError::EngineIncompatible { .. })) => "incompatible engine",
                Ok(Err(error)) if error.is_infrastructure() => "infrastructure error",
                Ok(Err(_)) => "startup error",
                Err(error) if error.is_panic() => "panicked",
                Err(_) => "cancelled",
            };
            Err(format!("{name} exited during startup on workers.{group}: {reason}"))
        }
        ready = wait(monitor_url, group, &ids, ready_timeout) => ready,
    }
}
