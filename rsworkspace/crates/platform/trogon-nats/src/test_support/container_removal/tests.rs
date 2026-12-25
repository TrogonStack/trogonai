use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;
use testcontainers_modules::testcontainers::bollard::API_DEFAULT_VERSION;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

/// Answers a kill with `kill_status` and a remove with 204, recording each method and target.
async fn fake_engine(kill_status: u16) -> (Docker, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut connection, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = connection.read(&mut chunk).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8_lossy(&request);
            let mut words = request.split_ascii_whitespace();
            let method = words.next().unwrap_or("");
            let target = words.next().unwrap_or("");
            recorded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!("{method} {target}"));
            let status = if method == "POST" { kill_status } else { 204 };
            let body = if status == 204 {
                String::new()
            } else {
                json!({"message": "container is not running"}).to_string()
            };
            let reason = match status {
                204 => "No Content",
                409 => "Conflict",
                _ => "Internal Server Error",
            };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = connection.write_all(reply.as_bytes()).await;
            let _ = connection.shutdown().await;
        }
    });
    let docker = Docker::connect_with_http(&endpoint, 5, API_DEFAULT_VERSION).unwrap();
    (docker, requests)
}

#[tokio::test]
async fn a_container_is_killed_before_it_is_force_removed() {
    let (docker, requests) = fake_engine(204).await;

    kill_then_remove(&docker, "c1").await.expect("kill and remove");

    let requests = requests.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].starts_with("POST /") && requests[0].ends_with("/containers/c1/kill"),
        "{requests:?}"
    );
    assert!(
        requests[1].starts_with("DELETE /") && requests[1].contains("/containers/c1?"),
        "{requests:?}"
    );
    assert!(
        requests[1].contains("force=true") && requests[1].contains("v=true"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_refused_kill_still_force_removes_the_container() {
    let (docker, requests) = fake_engine(409).await;

    kill_then_remove(&docker, "c1")
        .await
        .expect("remove after refused kill");

    let requests = requests.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].starts_with("POST /") && requests[0].ends_with("/containers/c1/kill"),
        "{requests:?}"
    );
    assert!(
        requests[1].starts_with("DELETE /") && requests[1].contains("/containers/c1?"),
        "{requests:?}"
    );
}
