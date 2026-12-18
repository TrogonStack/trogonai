mod common;

use std::time::Duration;

use common::subscriptions;

use durable_nats_sdk::error::ClientError;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::timeout;

const BUDGET: Duration = Duration::from_secs(5);

async fn monitor(
    replies: &'static [(&str, &str)],
) -> (String, tokio::task::JoinHandle<TcpListener>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = tokio::spawn(async move {
        for (status, body) in replies {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line, "GET /subsz?subs=1&test=workers.wasm HTTP/1.1\r\n");
            line.clear();
            while reader.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
        // Leave subsequent requests unanswered, as a stalled monitor would.
        listener
    });
    (format!("http://{addr}"), served)
}

#[tokio::test]
async fn startup_waits_for_both_subscriptions_after_a_temporary_monitor_failure() {
    let (url, served) = monitor(&[
        ("503 Unavailable", r#"{"subscriptions_list":[{},{}]}"#),
        ("200 OK", r#"{"subscriptions_list":[{}]}"#),
        ("200 OK", r#"{"subscriptions_list":[{},{}]}"#),
    ])
    .await;
    let mut guest = tokio::spawn(std::future::pending());
    let mut service = tokio::spawn(std::future::pending());
    subscriptions::wait_for_tasks(
        &url,
        "wasm",
        [("guest", &mut guest), ("service", &mut service)],
        BUDGET,
    )
    .await
    .unwrap();
    assert!(
        served.is_finished(),
        "readiness accepted a failed or partial response"
    );
    drop(served.await.unwrap());
    assert!(!guest.is_finished() && !service.is_finished());
    guest.abort();
    service.abort();
}

#[tokio::test]
async fn worker_exit_ends_the_wait_without_printing_connection_details() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut guest = tokio::spawn(std::future::pending());
    let mut service =
        tokio::spawn(async { Err(ClientError::ConnectionError("private detail".into())) });
    let reason = timeout(
        BUDGET,
        subscriptions::wait_for_tasks(
            &url,
            "wasm",
            [("guest", &mut guest), ("service", &mut service)],
            Duration::from_secs(120),
        ),
    )
    .await
    .expect("worker exit was ignored")
    .unwrap_err();
    assert_eq!(
        reason,
        "service exited during startup on workers.wasm: connection failed"
    );
    guest.abort();
}

#[tokio::test]
async fn a_stalled_monitor_cannot_outlive_the_startup_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let reason = timeout(
        BUDGET,
        subscriptions::wait(&url, "wasm", 1, Duration::from_millis(100)),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(reason.contains("no completed monitor request"), "{reason}");
}

#[tokio::test]
async fn timeout_preserves_the_last_observation_without_exposing_the_response() {
    let (url, served) = monitor(&[(
        "200 OK",
        r#"{"subscriptions_list":[{"subject":"private detail"}]}"#,
    )])
    .await;
    let reason = subscriptions::wait(&url, "wasm", 2, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(served.is_finished());
    drop(served.await.unwrap());
    assert!(
        reason.contains("observed subscription count: 1"),
        "{reason}"
    );
    assert!(!reason.contains("private detail"));
}
