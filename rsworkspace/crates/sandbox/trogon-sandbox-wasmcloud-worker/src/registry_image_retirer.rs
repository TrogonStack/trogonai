use std::collections::BTreeSet;

use async_trait::async_trait;
use http::StatusCode;
use serde::Deserialize;

use crate::{ImageRetireError, ImageRetireOutcome, ImageRetirer};
use trogon_sandbox_oci::{is_loopback_registry, resolve_localhost_names};

const MANIFEST_TYPES: &str = "application/vnd.oci.image.manifest.v1+json, \
     application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";

/// Retires a repository through the OCI distribution API: list the tags, resolve each to its
/// manifest digest, delete the manifest. Plain HTTP only for a loopback registry, like the
/// publisher, and anonymous.
#[derive(Clone)]
pub struct RegistryImageRetirer {
    registry: String,
    client: reqwest::Client,
}

#[derive(Deserialize)]
struct TagList {
    #[serde(default)]
    tags: Option<Vec<String>>,
}

impl RegistryImageRetirer {
    /// `registry` is `host` or `host:port`.
    pub fn new(registry: impl Into<String>) -> Result<Self, ImageRetireError> {
        let registry = registry.into();
        let client = resolve_localhost_names(reqwest::Client::builder(), &registry)
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(Self { registry, client })
    }

    fn base(&self) -> String {
        let scheme = if is_loopback_registry(&self.registry) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{}/v2", self.registry)
    }
}

#[async_trait]
impl ImageRetirer for RegistryImageRetirer {
    async fn retire(&self, repository: &str) -> Result<ImageRetireOutcome, ImageRetireError> {
        let base = self.base();
        let listed = self.client.get(format!("{base}/{repository}/tags/list")).send().await?;
        match listed.status() {
            StatusCode::NOT_FOUND => return Ok(ImageRetireOutcome::Absent),
            status if !status.is_success() => {
                return Err(ImageRetireError::Rejected {
                    status,
                    what: format!("listing the tags of {repository}"),
                });
            }
            _ => {}
        }
        let body = listed.bytes().await?;
        let tags = serde_json::from_slice::<TagList>(&body)
            .map_err(ImageRetireError::Decode)?
            .tags
            .unwrap_or_default();
        let mut digests = BTreeSet::new();
        for tag in &tags {
            let head = self
                .client
                .head(format!("{base}/{repository}/manifests/{tag}"))
                .header("accept", MANIFEST_TYPES)
                .send()
                .await?;
            if head.status() == StatusCode::NOT_FOUND {
                continue;
            }
            if !head.status().is_success() {
                return Err(ImageRetireError::Rejected {
                    status: head.status(),
                    what: format!("resolving {repository}:{tag}"),
                });
            }
            if let Some(digest) = head
                .headers()
                .get("docker-content-digest")
                .and_then(|value| value.to_str().ok())
            {
                digests.insert(digest.to_string());
            }
        }
        if digests.is_empty() {
            return Ok(ImageRetireOutcome::Absent);
        }
        let mut deleted = 0;
        for digest in &digests {
            let response = self
                .client
                .delete(format!("{base}/{repository}/manifests/{digest}"))
                .send()
                .await?;
            match response.status() {
                StatusCode::METHOD_NOT_ALLOWED => {
                    return Ok(ImageRetireOutcome::DeleteUnsupported { tags: tags.len() });
                }
                StatusCode::NOT_FOUND => {}
                status if status.is_success() => deleted += 1,
                status => {
                    return Err(ImageRetireError::Rejected {
                        status,
                        what: format!("deleting {repository}@{digest}"),
                    });
                }
            }
        }
        Ok(ImageRetireOutcome::Deleted(deleted))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, StatusCode as AxumStatus, Uri};
    use axum::routing::any;

    use super::*;

    type Calls = Arc<Mutex<Vec<String>>>;

    async fn registry(delete_status: AxumStatus) -> (String, Calls) {
        let calls: Calls = Arc::default();
        let app = Router::new()
            .fallback(any(
                move |State(calls): State<Calls>, method: Method, uri: Uri, _h: HeaderMap| async move {
                    calls.lock().expect("lock").push(format!("{method} {uri}"));
                    let path = uri.path().to_string();
                    if path.ends_with("/tags/list") {
                        if path.contains("/gone/") {
                            return (AxumStatus::NOT_FOUND, HeaderMap::new(), String::new());
                        }
                        return (
                            AxumStatus::OK,
                            HeaderMap::new(),
                            r#"{"name":"x","tags":["sha-1"]}"#.to_string(),
                        );
                    }
                    if method == Method::HEAD {
                        let mut headers = HeaderMap::new();
                        headers.insert("docker-content-digest", "sha256:abc".parse().expect("header"));
                        return (AxumStatus::OK, headers, String::new());
                    }
                    (delete_status, HeaderMap::new(), String::new())
                },
            ))
            .with_state(Arc::clone(&calls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });
        (format!("127.0.0.1:{}", address.port()), calls)
    }

    #[tokio::test]
    async fn deletes_each_manifest_of_the_repository() {
        let (address, calls) = registry(AxumStatus::ACCEPTED).await;
        let outcome = RegistryImageRetirer::new(address)
            .expect("client")
            .retire("p/lease-a")
            .await
            .expect("retires");
        assert_eq!(outcome, ImageRetireOutcome::Deleted(1));
        let calls = calls.lock().expect("lock");
        assert_eq!(
            calls.last().map(String::as_str),
            Some("DELETE /v2/p/lease-a/manifests/sha256:abc")
        );
    }

    #[tokio::test]
    async fn a_registry_that_forbids_deletes_is_best_effort() {
        let (address, _) = registry(AxumStatus::METHOD_NOT_ALLOWED).await;
        let outcome = RegistryImageRetirer::new(address)
            .expect("client")
            .retire("p/lease-a")
            .await
            .expect("ok");
        assert_eq!(outcome, ImageRetireOutcome::DeleteUnsupported { tags: 1 });
    }

    #[tokio::test]
    async fn a_repository_that_was_never_pushed_is_absent() {
        let (address, _) = registry(AxumStatus::ACCEPTED).await;
        let outcome = RegistryImageRetirer::new(address)
            .expect("client")
            .retire("gone/x")
            .await
            .expect("ok");
        assert_eq!(outcome, ImageRetireOutcome::Absent);
    }
}
