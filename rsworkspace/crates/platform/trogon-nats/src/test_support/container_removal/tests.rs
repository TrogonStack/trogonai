use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;
use testcontainers_modules::testcontainers::{bollard::API_DEFAULT_VERSION, core::client::docker_client_instance};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::TlsTestServer;
use super::*;

/// Answers a kill or an inspect with `engine_status` and a remove with 204, recording each method and target.
async fn fake_engine(engine_status: u16) -> (Docker, Arc<Mutex<Vec<String>>>) {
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
            let status = if method == "DELETE" { 204 } else { engine_status };
            let body = match status {
                200 => json!({"Id": "c1"}).to_string(),
                204 => String::new(),
                _ => json!({"message": "refused"}).to_string(),
            };
            let reason = match status {
                200 => "OK",
                204 => "No Content",
                404 => "Not Found",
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

#[tokio::test]
async fn a_container_exists_until_the_engine_says_it_is_missing() {
    let (docker, requests) = fake_engine(200).await;
    assert!(container_exists(&docker, "c1").await.expect("inspect"));
    let requests = requests.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(requests[0].ends_with("/containers/c1/json"), "{requests:?}");

    let (docker, _) = fake_engine(404).await;
    assert!(!container_exists(&docker, "c1").await.expect("inspect"));

    let (docker, _) = fake_engine(500).await;
    container_exists(&docker, "c1")
        .await
        .expect_err("a failed inspect says nothing about the container");
}

#[tokio::test]
async fn a_dropped_server_leaves_no_container() {
    let docker = docker_client_instance().await.expect("connect to the container engine");
    let server = TlsTestServer::start().await;
    let id = server.container_id().to_owned();
    assert!(container_exists(&docker, &id).await.expect("inspect a running server"));

    drop(server);

    assert!(!container_exists(&docker, &id).await.expect("inspect a dropped server"));
}
