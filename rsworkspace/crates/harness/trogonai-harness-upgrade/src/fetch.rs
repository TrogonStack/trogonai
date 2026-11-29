//! Bounded discovery of releases owned by this product.

use std::future::Future;

use futures_util::{StreamExt, future::Either};
use serde_json::Value;
use trogonai_harness_host::{CancelToken, HttpRequest, HttpTransport, Redirects};
use trogonai_harness_types::Channel;

use crate::cdn::{CdnBase, GITHUB_API_BASE};
use crate::progress::UpgradeError;
use crate::target::{MAX_MANIFEST_BYTES, Target};

mod constants;
pub use constants::MAX_LATEST_VERSION_BYTES;
use constants::{MAX_RELEASE_BYTES, REQUIRED_STATUS};

/// The build `channel` is offering at `base`.
///
/// # Errors
///
/// Missing, inaccessible, malformed or incomplete releases fail closed.
pub async fn fetch_target(
    http: &dyn HttpTransport,
    channel: Channel,
    base: &CdnBase,
    cancel: Option<&CancelToken>,
) -> Result<Target, UpgradeError> {
    match channel {
        Channel::Stable => {
            let latest = fetch_latest_version(http, base, cancel).await?;
            Target::stable(&latest).map_err(|_| UpgradeError::FetchFailed)
        }
        Channel::Dev => {
            let url = if base.is_published() {
                let release = github_release(http, "tags/dev", cancel).await?;
                release.check("dev", Channel::Dev)?;
                release.asset(base, "dev.json")?
            } else {
                format!("{base}/dev.json")
            };
            let manifest = fetch_text_bounded(http, &url, MAX_MANIFEST_BYTES, cancel).await?;
            Target::from_dev_manifest(&manifest).map_err(|_| UpgradeError::FetchFailed)
        }
    }
}

/// The latest stable release tag, or the version supplied by a loopback fixture.
///
/// # Errors
///
/// Returns [`UpgradeError::FetchFailed`] unless the response names a stable build.
pub async fn fetch_latest_version(
    http: &dyn HttpTransport,
    base: &CdnBase,
    cancel: Option<&CancelToken>,
) -> Result<String, UpgradeError> {
    if base.is_published() {
        let release = github_release(http, "latest", cancel).await?;
        let target = Target::stable(&release.tag).map_err(|_| UpgradeError::FetchFailed)?;
        release.check(target.artifact_ref(), Channel::Stable)?;
        return Ok(release.tag);
    }
    let url = format!("{base}/latest.txt");
    let raw = fetch_text_bounded(http, &url, MAX_LATEST_VERSION_BYTES, cancel).await?;
    let text = String::from_utf8(raw).map_err(|_| UpgradeError::FetchFailed)?;
    Ok(text.trim_matches([' ', '\t', '\r', '\n']).to_owned())
}

pub(crate) struct ReleaseAssets {
    pub(crate) archive: String,
    pub(crate) checksum: String,
}

pub(crate) async fn release_assets(
    http: &dyn HttpTransport,
    base: &CdnBase,
    target: &Target,
    platform: &str,
    cancel: Option<&CancelToken>,
) -> Result<ReleaseAssets, UpgradeError> {
    let tag = release_tag(target)?;
    let archive_name = format!("trogonai-{platform}.tar.gz");
    let checksum_name = format!("trogonai-{platform}.tar.gz.sha256");
    if !base.is_published() {
        return Ok(ReleaseAssets {
            archive: base.asset_url(target.artifact_ref(), &archive_name),
            checksum: base.asset_url(target.artifact_ref(), &checksum_name),
        });
    }
    let release = github_release(http, &format!("tags/{tag}"), cancel).await?;
    release.check(&tag, target.channel())?;
    Ok(ReleaseAssets {
        archive: release.asset(base, &archive_name)?,
        checksum: release.asset(base, &checksum_name)?,
    })
}

fn release_tag(target: &Target) -> Result<String, UpgradeError> {
    match target {
        Target::Stable { version, artifact_ref } => {
            let validated = Target::stable(artifact_ref).map_err(|_| UpgradeError::FetchFailed)?;
            if validated.version() != version || validated.artifact_ref() != artifact_ref {
                return Err(UpgradeError::FetchFailed);
            }
            Ok(artifact_ref.clone())
        }
        Target::Dev {
            revision, artifact_ref, ..
        } => {
            if artifact_ref != &format!("dev/{revision}") {
                return Err(UpgradeError::FetchFailed);
            }
            Ok(format!("dev-{revision}"))
        }
    }
}

struct GitHubRelease {
    tag: String,
    document: Value,
}

impl GitHubRelease {
    fn check(&self, tag: &str, channel: Channel) -> Result<(), UpgradeError> {
        if self.tag != tag
            || self.document.get("draft").and_then(Value::as_bool) != Some(false)
            || self.document.get("prerelease").and_then(Value::as_bool) != Some(channel == Channel::Dev)
        {
            return Err(UpgradeError::FetchFailed);
        }
        Ok(())
    }

    fn asset(&self, base: &CdnBase, name: &str) -> Result<String, UpgradeError> {
        let assets = self
            .document
            .get("assets")
            .and_then(Value::as_array)
            .ok_or(UpgradeError::FetchFailed)?;
        let mut matching = assets
            .iter()
            .filter(|asset| asset.get("name").and_then(Value::as_str) == Some(name));
        let asset = matching.next().ok_or(UpgradeError::FetchFailed)?;
        let expected = base.asset_url(&self.tag, name);
        if matching.next().is_some()
            || asset.get("state").and_then(Value::as_str) != Some("uploaded")
            || asset.get("browser_download_url").and_then(Value::as_str) != Some(&expected)
        {
            return Err(UpgradeError::FetchFailed);
        }
        Ok(expected)
    }
}

async fn github_release(
    http: &dyn HttpTransport,
    selector: &str,
    cancel: Option<&CancelToken>,
) -> Result<GitHubRelease, UpgradeError> {
    let url = format!("{GITHUB_API_BASE}/releases/{selector}");
    let mut request = HttpRequest::get(url);
    request.redirects = Redirects::Returned;
    request
        .headers
        .insert("accept".to_owned(), "application/vnd.github+json".to_owned());
    request
        .headers
        .insert("x-github-api-version".to_owned(), "2026-03-10".to_owned());
    request
        .headers
        .insert("user-agent".to_owned(), "trogonai-rust-upgrade".to_owned());
    let raw = fetch_request_bounded(http, request, MAX_RELEASE_BYTES, cancel).await?;
    let document: Value = serde_json::from_slice(&raw).map_err(|_| UpgradeError::FetchFailed)?;
    let tag = document
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or(UpgradeError::FetchFailed)?
        .to_owned();
    Ok(GitHubRelease { tag, document })
}

/// Everything `url` answers with, so long as it is no more than `max_bytes`.
///
/// # Errors
///
/// Returns [`UpgradeError::FetchFailed`] for a refused or oversized response.
pub async fn fetch_text_bounded(
    http: &dyn HttpTransport,
    url: &str,
    max_bytes: usize,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, UpgradeError> {
    fetch_request_bounded(http, HttpRequest::get(url), max_bytes, cancel).await
}

async fn fetch_request_bounded(
    http: &dyn HttpTransport,
    request: HttpRequest,
    max_bytes: usize,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, UpgradeError> {
    let response = cancellable(http.send(request), cancel)
        .await?
        .map_err(|_| UpgradeError::FetchFailed)?;
    if response.status != REQUIRED_STATUS {
        return Err(UpgradeError::FetchFailed);
    }
    if response
        .headers
        .get("content-length")
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .is_some_and(|announced| announced > max_bytes as u64)
    {
        return Err(UpgradeError::FetchFailed);
    }
    let mut body = response.body;
    let mut out = Vec::new();
    while let Some(chunk) = cancellable(body.next(), cancel).await? {
        let chunk = chunk.map_err(|_| UpgradeError::FetchFailed)?;
        if chunk.len() > max_bytes.saturating_sub(out.len()) {
            return Err(UpgradeError::FetchFailed);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(crate) async fn cancellable<T>(
    operation: impl Future<Output = T>,
    cancel: Option<&CancelToken>,
) -> Result<T, UpgradeError> {
    let Some(cancel) = cancel else {
        return Ok(operation.await);
    };
    let cancelled = cancel.cancelled();
    futures_util::pin_mut!(operation, cancelled);
    match futures_util::future::select(cancelled, operation).await {
        Either::Left(_) => Err(UpgradeError::Cancelled),
        Either::Right((value, _)) if !cancel.is_cancelled() => Ok(value),
        Either::Right(_) => Err(UpgradeError::Cancelled),
    }
}

#[cfg(test)]
mod tests;
