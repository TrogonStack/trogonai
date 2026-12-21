use std::collections::BTreeSet;

use async_trait::async_trait;
use http::StatusCode;
use serde::Deserialize;

use crate::constants;
use crate::{ImageRetireError, ImageRetireOutcome, ImageRetirer};
use trogon_sandbox_oci::{is_loopback_registry, resolve_localhost_names};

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
                .header("accept", constants::MANIFEST_TYPES)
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
mod tests;
