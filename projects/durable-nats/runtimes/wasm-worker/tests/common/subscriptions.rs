use std::time::Duration;

use reqwest::{redirect::Policy, Client};
use tokio::time::{sleep, timeout};

pub async fn wait(
    monitor_url: &str,
    group: &str,
    count: usize,
    ready_timeout: Duration,
) -> Result<(), String> {
    let url = format!("{monitor_url}/subsz?subs=1&test=workers.{group}");
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|_| "failed to initialize NATS monitor client".to_owned())?;
    let mut last = "no completed monitor request".to_owned();
    timeout(ready_timeout, async {
        loop {
            last = match probe(&client, &url).await {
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

async fn probe(client: &Client, url: &str) -> Result<usize, String> {
    let response = client.get(url).send().await.map_err(transport_error)?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(transport_error)?;
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "malformed JSON".to_owned())?;
    match body.get("subscriptions_list") {
        Some(serde_json::Value::Array(subs)) => Ok(subs.len()),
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
    workers: impl IntoIterator<Item = (&'a str, &'a mut WorkerTask)>,
    ready_timeout: Duration,
) -> Result<(), String> {
    use durable_nats_sdk::error::ClientError;
    use futures::{stream::FuturesUnordered, StreamExt};

    let mut exits = workers
        .into_iter()
        .map(|(name, task)| async move { (name, task.await) })
        .collect::<FuturesUnordered<_>>();
    let count = exits.len();
    assert!(count > 0);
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
        ready = wait(monitor_url, group, count, ready_timeout) => ready,
    }
}
