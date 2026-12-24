//! What publishing does to the proxy while NATS is unreachable.

use std::time::{Duration, Instant};

use futures::StreamExt as _;

use trogon_nats::test_support::RestartableTestServer;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// More events than the NATS client buffers while it is disconnected.
const EVENTS: usize = 3000;

#[tokio::test]
async fn publishing_does_not_wait_on_an_unreachable_server() -> TestResult {
    let server = RestartableTestServer::start().await;
    let client = async_nats::connect(server.address()).await?;
    let sink = NatsViolationSink::new(client);
    server.stop().await;

    let mut slowest = Duration::ZERO;
    for n in 0..EVENTS {
        let started = Instant::now();
        let published = tokio::time::timeout(
            Duration::from_secs(5),
            sink.publish(format!("sandbox.egress.violation.L{n}"), b"{}".to_vec()),
        )
        .await;
        assert!(published.is_ok(), "publish {n} waited on the unreachable server");
        slowest = slowest.max(started.elapsed());
    }
    assert!(
        slowest < Duration::from_millis(100),
        "the slowest publish took {slowest:?}"
    );

    server.restart().await;
    let watcher = async_nats::connect(server.address()).await?;
    let mut arrived = watcher.subscribe("sandbox.egress.violation.after").await?;
    trogon_nats::test_support::confirm_subscribed(&watcher).await?;
    let delivered = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let _ = sink
                .publish("sandbox.egress.violation.after".to_string(), b"{}".to_vec())
                .await;
            if let Ok(Some(message)) = tokio::time::timeout(Duration::from_millis(500), arrived.next()).await {
                return message;
            }
        }
    })
    .await?;
    assert_eq!(delivered.payload.as_ref(), b"{}");
    Ok(())
}
