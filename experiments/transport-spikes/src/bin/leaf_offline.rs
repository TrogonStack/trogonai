//! Spike 1: embedded NATS hub + leaf, with the hub going away.
//!
//! - The hub and the leaf are both `nats-server` child processes, each with its own JetStream domain.
//! - The leaf owns the stream EVENTS. The hub's HUB_EVENTS *sources* it across the leaf connection.
//! - A service runs on the leaf. It is called once from the leaf and once from the hub.
//! - The hub is SIGKILLed: does the leaf keep serving requests and acking JetStream writes?
//! - The hub is restarted: how long until it has caught up on what the leaf wrote offline?

use std::time::{Duration, Instant};

use anyhow::Result;
use async_nats::jetstream::{
    self,
    message::PublishMessage as Publish,
    stream::{Config, External, Source},
};
use futures::StreamExt;
use transport_spikes::{EmbeddedNats, ServerSpec, free_port, percentiles};

async fn hub_count(js: &jetstream::Context) -> u64 {
    match js.get_stream("HUB_EVENTS").await {
        Ok(s) => s.get_info().await.map(|i| i.state.messages).unwrap_or(0),
        Err(_) => 0,
    }
}

async fn wait_for(js: &jetstream::Context, n: u64, limit: Duration) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if hub_count(js).await >= n {
            return Some(start.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

async fn time_requests(c: &async_nats::Client, n: usize) -> Result<Vec<Duration>> {
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        c.request("svc.echo", "ping".into()).await?;
        v.push(t.elapsed());
    }
    Ok(v)
}

async fn publish(js: &jetstream::Context, i: u32) -> Result<()> {
    js.send_publish(
        format!("events.e{i}"),
        Publish::build()
            .payload(format!("event {i}").into())
            .message_id(format!("e{i}")),
    )
    .await?
    .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let tmp = tempfile::tempdir()?;

    let mut hub_spec = ServerSpec::new("hub", tmp.path());
    hub_spec.domain = Some("hub".into());
    let leaf_port = free_port();
    hub_spec.leaf_listen = Some(leaf_port);

    let mut leaf_spec = ServerSpec::new("leaf", tmp.path());
    leaf_spec.domain = Some("leaf".into());
    leaf_spec.leaf_remote = Some(leaf_port);

    let t = Instant::now();
    let hub = EmbeddedNats::start(hub_spec).await?;
    let leaf = EmbeddedNats::start(leaf_spec).await?;
    println!(
        "started hub + leaf (2 child processes) in {:?}",
        t.elapsed()
    );

    // The leaf app. With a domain set, plain `$JS.API` is answered locally.
    let leaf_client = async_nats::connect(leaf.url()).await?;
    let leaf_js = jetstream::new(leaf_client.clone());
    leaf_js
        .create_stream(Config {
            name: "EVENTS".into(),
            subjects: vec!["events.>".into()],
            ..Default::default()
        })
        .await?;

    // A local service on the leaf.
    let mut sub = leaf_client.subscribe("svc.echo").await?;
    let responder = leaf_client.clone();
    tokio::spawn(async move {
        while let Some(m) = sub.next().await {
            if let Some(r) = m.reply {
                let _ = responder.publish(r, m.payload).await;
            }
        }
    });
    leaf_client.flush().await?;

    // The hub sources the leaf's stream through the leaf domain's API prefix.
    let hub_client = async_nats::connect(hub.url()).await?;
    let hub_js = jetstream::new(hub_client.clone());
    hub_js
        .create_stream(Config {
            name: "HUB_EVENTS".into(),
            sources: Some(vec![Source {
                name: "EVENTS".into(),
                external: Some(External {
                    api_prefix: "$JS.leaf.API".into(),
                    delivery_prefix: None,
                }),
                ..Default::default()
            }]),
            ..Default::default()
        })
        .await?;

    // Wait until the hub sees the leaf's subscription interest.
    let t = Instant::now();
    while hub_client.request("svc.echo", "ping".into()).await.is_err() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("hub can reach the leaf's service after {:?}\n", t.elapsed());

    println!("request/reply to svc.echo (served on the leaf):");
    println!(
        "  from leaf client : {}",
        percentiles(time_requests(&leaf_client, 500).await?)
    );
    println!(
        "  from hub client  : {}",
        percentiles(time_requests(&hub_client, 500).await?)
    );

    for i in 1..=5 {
        publish(&leaf_js, i).await?;
    }
    let d = wait_for(&hub_js, 5, Duration::from_secs(10)).await;
    println!("\nonline: 5 events written on the leaf, on the hub after {d:?}");

    // ---- hub dies ----
    let hub_spec = hub.crash().await;
    println!("\n*** hub SIGKILLed ***");
    let t = Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(2),
        leaf_client.request("svc.echo", "ping".into()),
    )
    .await;
    println!(
        "  leaf request/reply still works : {} ({:?})",
        matches!(r, Ok(Ok(_))),
        t.elapsed()
    );
    let t = Instant::now();
    for i in 6..=15 {
        publish(&leaf_js, i).await?;
    }
    println!(
        "  10 JetStream writes acked on the leaf while offline in {:?}",
        t.elapsed()
    );
    // An exact retry is dropped by the dedupe window, offline too.
    publish(&leaf_js, 15).await?;
    let leaf_n = leaf_js
        .get_stream("EVENTS")
        .await?
        .get_info()
        .await?
        .state
        .messages;
    println!("  leaf EVENTS has {leaf_n} msgs (a duplicate e15 was dropped by Nats-Msg-Id)");

    tokio::time::sleep(Duration::from_secs(2)).await;

    // ---- hub comes back, same port and store ----
    let t = Instant::now();
    let hub = EmbeddedNats::start(hub_spec).await?;
    println!("\n*** hub restarted in {:?} ***", t.elapsed());
    let hub_client = async_nats::connect(hub.url()).await?;
    let hub_js = jetstream::new(hub_client.clone());
    let t = Instant::now();
    while hub_client.request("svc.echo", "ping".into()).await.is_err() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!(
        "  leaf reconnected (hub reaches svc.echo again) after {:?}",
        t.elapsed()
    );
    let t = Instant::now();
    let d = wait_for(&hub_js, 15, Duration::from_secs(90)).await;
    println!(
        "  hub caught up to {} msgs, {:?} after reconnecting ({:?} total)",
        hub_count(&hub_js).await,
        d,
        t.elapsed()
    );

    if let Ok(s) = hub_js.get_stream("HUB_EVENTS").await {
        let info = s.get_info().await?;
        for src in info.sources {
            println!(
                "  source {} lag={} active={:?}",
                src.name, src.lag, src.active
            );
        }
    }
    drop(leaf);
    drop(hub);
    Ok(())
}
