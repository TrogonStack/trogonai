use std::path::{Path, PathBuf};

use async_trait::async_trait;
use bytes::Bytes;
use http::StatusCode;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use hyperlocal::UnixConnector;
use serde::Deserialize;
use trogon_std::env::ReadEnv;

use crate::constants;
use crate::{DesktopWorkload, HostControl, HostControlError, WorkloadEntry, WorkloadRenderInput};

/// Cosmonic Desktop's REST API over its unix socket.
///
/// Verified against Desktop 0.5.33:
/// - `GET /v1/workloads[?namespace=ns]` answers 200 with `[{"workload": {...}, "status": {...}}]`.
/// - `GET /v1/workloads/{ns}/{name}` answers 404 `{"code":"not_found","message":"..."}` when missing.
/// - `POST /v1/workloads` creates; `DELETE /v1/workloads/{ns}/{name}` removes.
#[derive(Debug, Clone)]
pub struct DesktopHostControl {
    socket: PathBuf,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: String,
    message: String,
}

impl DesktopHostControl {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self { socket: socket.into() }
    }

    /// Uses `$HOME/Library/Application Support/Cosmonic/cosmonicd.sock`.
    pub fn from_home(env: &impl ReadEnv) -> Result<Self, HostControlError> {
        let home = env.var_os("HOME").ok_or(HostControlError::NoHome)?;
        Ok(Self::new(Path::new(&home).join(constants::SOCKET_UNDER_HOME)))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<(StatusCode, Bytes), HostControlError> {
        let client: Client<UnixConnector, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(UnixConnector);
        let mut builder = Request::builder()
            .method(method)
            .uri(hyperlocal::Uri::new(&self.socket, path));
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let request = builder.body(Full::new(Bytes::from(body.unwrap_or_default())))?;
        tokio::time::timeout(constants::REQUEST_DEADLINE, async {
            let response = client.request(request).await.map_err(HostControlError::Request)?;
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .map_err(HostControlError::Body)?
                .to_bytes();
            Ok((status, bytes))
        })
        .await
        .map_err(|_| HostControlError::Timeout)?
    }
}

fn segment(value: &str) -> Result<&str, HostControlError> {
    let ok = !value.is_empty()
        && value.len() <= 253
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && value != "."
        && value != "..";
    if ok {
        Ok(value)
    } else {
        Err(HostControlError::InvalidSegment(value.to_string()))
    }
}

fn rejected(status: StatusCode, body: &[u8]) -> HostControlError {
    match serde_json::from_slice::<ErrorBody>(body) {
        Ok(e) => HostControlError::Rejected {
            status,
            code: e.code,
            message: e.message,
        },
        Err(_) => HostControlError::Rejected {
            status,
            code: "unknown".to_string(),
            message: String::from_utf8_lossy(body).chars().take(512).collect(),
        },
    }
}

#[async_trait]
impl HostControl for DesktopHostControl {
    async fn apply(&self, input: &WorkloadRenderInput<'_>) -> Result<(), HostControlError> {
        let workload = DesktopWorkload::render(input);
        let body = serde_json::to_vec(&workload).map_err(HostControlError::Encode)?;
        let (status, bytes) = self.send(Method::POST, "/v1/workloads", Some(body)).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(rejected(status, &bytes))
        }
    }

    async fn get(&self, namespace: &str, name: &str) -> Result<Option<WorkloadEntry>, HostControlError> {
        let path = format!("/v1/workloads/{}/{}", segment(namespace)?, segment(name)?);
        let (status, bytes) = self.send(Method::GET, &path, None).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(rejected(status, &bytes));
        }
        let entry: WorkloadEntry = serde_json::from_slice(&bytes).map_err(HostControlError::Decode)?;
        Ok(Some(entry))
    }

    async fn delete(&self, namespace: &str, name: &str) -> Result<(), HostControlError> {
        let path = format!("/v1/workloads/{}/{}", segment(namespace)?, segment(name)?);
        let (status, bytes) = self.send(Method::DELETE, &path, None).await?;
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(rejected(status, &bytes))
        }
    }

    async fn list(&self, namespace: &str) -> Result<Vec<WorkloadEntry>, HostControlError> {
        let path = format!("/v1/workloads?namespace={}", segment(namespace)?);
        let (status, bytes) = self.send(Method::GET, &path, None).await?;
        if !status.is_success() {
            return Err(rejected(status, &bytes));
        }
        let entries: Vec<WorkloadEntry> = serde_json::from_slice(&bytes).map_err(HostControlError::Decode)?;
        // Desktop 0.5.33 lists every namespace whatever the query says, so the filter is ours.
        Ok(entries
            .into_iter()
            .filter(|entry| entry.namespace == namespace)
            .collect())
    }
}

#[cfg(test)]
mod tests;
