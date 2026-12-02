use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::StatusCode;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use hyperlocal::UnixConnector;
use serde::Deserialize;

use crate::{DesktopWorkload, HostControl, HostControlError, WorkloadEntry, WorkloadRenderInput};

const REQUEST_DEADLINE: Duration = Duration::from_secs(30);
const SOCKET_UNDER_HOME: &str = "Library/Application Support/Cosmonic/cosmonicd.sock";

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
    pub fn from_home() -> Result<Self, HostControlError> {
        let home = std::env::var_os("HOME").ok_or(HostControlError::NoHome)?;
        Ok(Self::new(Path::new(&home).join(SOCKET_UNDER_HOME)))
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
        tokio::time::timeout(REQUEST_DEADLINE, async {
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
mod tests {
    use axum::Router;
    use axum::extract::Path as AxPath;
    use axum::http::StatusCode as AxStatus;
    use axum::response::IntoResponse;
    use axum::routing::get;

    use super::*;

    /// Shapes recorded from Cosmonic Desktop 0.5.33 with read-only GETs.
    const LIST_FIXTURE: &str = r#"[{"workload":{"apiVersion":"runtime.wasmcloud.dev/v1alpha1","kind":"Workload","metadata":{"name":"example-api","namespace":"default","annotations":{"desktop.cosmonic.com/enabled":"true","desktop.cosmonic.com/unsafe-allow-unsigned":"true"}},"spec":{"hostInterfaces":[{"namespace":"wasi","package":"http","interfaces":["incoming-handler"],"config":{"host":"example-api.localhost"}}],"components":[{"name":"example-api","image":"oci.localhost:8200/apps/example-api:0.1.2@sha256:2007","poolSize":1,"maxInvocations":0,"maxConcurrency":0,"localResources":{}}]}},"status":{"state":"running","imageDigests":{"example-api":"sha256:2007"},"lastTransition":"2026-12-02T05:41:43.097Z","observedRevision":3,"specHash":"ce","desiredSpecHash":"ce","restarts":0,"invocationsTotal":0,"invocationsPerMin":0,"componentInterfaces":{"example-api":{"imports":["wasi:cli/stdout"],"exports":["wasi:http/incoming-handler"]}},"signature":"unsigned_allowed"}}]"#;
    const NOT_FOUND_FIXTURE: &str = r#"{"code":"not_found","message":"no workload default/nonexistent"}"#;

    #[test]
    fn decodes_the_recorded_list_shape() {
        let entries: Vec<WorkloadEntry> = serde_json::from_str(LIST_FIXTURE).expect("decodes");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "example-api");
        assert_eq!(entries[0].namespace, "default");
        assert_eq!(entries[0].status.state, crate::WorkloadState::Running);
        assert_eq!(entries[0].status.signature.as_deref(), Some("unsigned_allowed"));
        assert_eq!(entries[0].status.observed_revision, Some(3));
    }

    #[test]
    fn decodes_the_recorded_error_shape() {
        let err = rejected(StatusCode::NOT_FOUND, NOT_FOUND_FIXTURE.as_bytes());
        let HostControlError::Rejected { code, message, .. } = err else {
            panic!("wrong variant")
        };
        assert_eq!(code, "not_found");
        assert!(message.contains("nonexistent"));
    }

    #[test]
    fn a_non_json_error_body_is_kept_as_the_message() {
        let HostControlError::Rejected { code, message, .. } = rejected(StatusCode::BAD_GATEWAY, b"oops") else {
            panic!("wrong variant")
        };
        assert_eq!((code.as_str(), message.as_str()), ("unknown", "oops"));
    }

    #[test]
    fn segments_reject_path_tricks() {
        for bad in ["", "..", "a/b", "a?b", "a b", "a#"] {
            assert!(segment(bad).is_err(), "{bad:?}");
        }
        assert!(segment("lease-a1.b_c").is_ok());
    }

    async fn serve() -> (tempfile::TempDir, DesktopHostControl) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("d.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        let app = Router::new()
            .route(
                "/v1/workloads",
                get(|| async { LIST_FIXTURE.into_response() }).post(|| async { AxStatus::CONFLICT.into_response() }),
            )
            .route(
                "/v1/workloads/{ns}/{name}",
                get(|AxPath((_, name)): AxPath<(String, String)>| async move {
                    if name == "example-api" {
                        (
                            AxStatus::OK,
                            LIST_FIXTURE.trim_start_matches('[').trim_end_matches(']').to_string(),
                        )
                            .into_response()
                    } else {
                        (AxStatus::NOT_FOUND, NOT_FOUND_FIXTURE).into_response()
                    }
                })
                .delete(|| async { AxStatus::NOT_FOUND.into_response() }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (dir, DesktopHostControl::new(socket))
    }

    #[tokio::test]
    async fn get_distinguishes_a_found_workload_from_a_missing_one() {
        let (_dir, control) = serve().await;
        let found = control.get("default", "example-api").await.expect("ok").expect("found");
        assert_eq!(found.status.state, crate::WorkloadState::Running);
        assert_eq!(found.annotations.len(), 2);
        assert!(control.get("default", "nonexistent").await.expect("ok").is_none());
    }

    #[tokio::test]
    async fn list_decodes_entries() {
        let (_dir, control) = serve().await;
        assert_eq!(control.list("default").await.expect("ok").len(), 1);
    }

    #[tokio::test]
    async fn list_keeps_only_the_namespace_asked_for() {
        let (_dir, control) = serve().await;
        assert!(control.list("elsewhere").await.expect("ok").is_empty());
    }

    #[tokio::test]
    async fn deleting_a_missing_workload_is_idempotent() {
        let (_dir, control) = serve().await;
        control.delete("default", "gone").await.expect("idempotent");
    }

    #[tokio::test]
    async fn applying_an_existing_workload_surfaces_the_conflict() {
        let (_dir, control) = serve().await;
        let env = std::collections::BTreeMap::new();
        let input = crate::WorkloadRenderInput {
            namespace: "default",
            worker_id: "w",
            lease_id: "l",
            attempt: "1",
            image: "i",
            env: &env,
            run_token: "t",
            ingress_domain: "localhost",
            allow_unsigned: true,
            memory_mib: std::num::NonZeroU32::new(64).expect("non-zero"),
            allowed_hosts: &[],
        };
        let err = control.apply(&input).await.expect_err("conflict");
        assert!(matches!(
            err,
            HostControlError::Rejected {
                status: StatusCode::CONFLICT,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn an_unreachable_socket_is_a_request_error() {
        let control = DesktopHostControl::new("/nonexistent/desktop.sock");
        assert!(matches!(
            control.list("default").await,
            Err(HostControlError::Request(_))
        ));
    }
}
