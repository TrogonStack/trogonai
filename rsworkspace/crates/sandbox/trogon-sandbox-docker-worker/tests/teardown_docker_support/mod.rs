//! A fake Docker engine for teardown tests: it records the order of kill and remove requests for one owned container.
#![allow(dead_code, reason = "shared test support; every test binary uses a different subset")]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use bollard::API_DEFAULT_VERSION;
use bollard::Docker;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

struct State {
    container: String,
    labels: BTreeMap<String, String>,
    present: bool,
    requests: Vec<String>,
}

/// Serves one container's inspect, kill and remove endpoints. Inspect answers 200 until DELETE, then 404.
pub struct TeardownDocker {
    endpoint: String,
    state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
}

impl Drop for TeardownDocker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TeardownDocker {
    pub async fn start(container: &str, labels: &[(&str, &str)]) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let state = Arc::new(Mutex::new(State {
            container: container.to_owned(),
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            present: true,
            requests: Vec::new(),
        }));
        let served = Arc::clone(&state);
        let task = tokio::spawn(async move {
            while let Ok((mut connection, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let Ok(read) = connection.read(&mut chunk).await else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                let request = String::from_utf8_lossy(&request);
                let mut words = request.split_ascii_whitespace();
                let method = words.next().unwrap_or("");
                let target = words.next().unwrap_or("");
                let path = target.split('?').next().unwrap_or(target);
                let (status, body) = {
                    let mut state = served.lock().unwrap_or_else(PoisonError::into_inner);
                    let container = state.container.clone();
                    let suffix = format!("/containers/{container}");
                    let inspect = format!("{suffix}/json");
                    if method == "GET" && path.ends_with(&inspect) {
                        if state.present {
                            let labels: serde_json::Map<String, Value> = state
                                .labels
                                .iter()
                                .map(|(key, value)| (key.clone(), json!(value)))
                                .collect();
                            (200, json!({"Id": container, "Config": {"Labels": labels}}))
                        } else {
                            (404, json!({"message": format!("No such container: {container}")}))
                        }
                    } else if method == "POST" && path.ends_with(&format!("{suffix}/kill")) {
                        state.requests.push(format!("kill {container}"));
                        (204, Value::Null)
                    } else if method == "DELETE" && path.ends_with(&suffix) {
                        state.requests.push(format!("remove {container}"));
                        state.present = false;
                        (204, Value::Null)
                    } else {
                        state.requests.push(format!("unexpected {method} {target}"));
                        (500, json!({"message": "unexpected request"}))
                    }
                };
                let body = if status == 204 { String::new() } else { body.to_string() };
                let reason = match status {
                    200 => "OK",
                    204 => "No Content",
                    404 => "Not Found",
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
        Ok(Self { endpoint, state, task })
    }

    pub fn docker(&self) -> anyhow::Result<Docker> {
        Ok(Docker::connect_with_http(&self.endpoint, 5, API_DEFAULT_VERSION)?)
    }

    pub fn requests(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .requests
            .clone()
    }
}
