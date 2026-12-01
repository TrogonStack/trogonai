use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use trogon_sandbox_contract::SandboxPauseObservation;

use super::PauseOutcome;
use super::build_wire::BuildWire;
use super::connect_request::ConnectRequest;
use super::constants::{
    API_KEY_HEADER, CONNECT_TIMEOUT, INVALID_ID_STATUS, MAX_CREATE_SNAPSHOT_REPLY_BYTES, MAX_ID_BYTES, MAX_LIST_PAGES,
    MAX_RESOLVE_SNAPSHOT_REPLY_BYTES, NEXT_TOKEN_HEADER, READY_BUILD_STATUS, UNNAMED_SNAPSHOT_SUFFIX,
};
use super::created_snapshot_wire::CreatedSnapshotWire;
use super::listed_sandbox_wire::ListedSandboxWire;
use super::memory_request::MemoryRequest;
use super::metadata_query::{list_sandboxes_path, metadata_query};
use super::pause_inspection_wire::PauseInspectionWire;
use super::pause_mode_wire::PauseModeWire;
use super::template_wire::TemplateWire;
use super::{ApiError, CreatedSnapshot, E2bConfig, NativeSandboxAccess, NewSandbox, SandboxDetail, SandboxInfo};
use crate::snapshots::{SnapshotBinding, SnapshotTemplateId};

/// The E2B control plane: sandbox and snapshot lifecycle over REST.
#[derive(Clone)]
pub struct E2bApi {
    config: E2bConfig,
    key: HeaderValue,
    http: reqwest::Client,
    timeout: Duration,
}

impl E2bApi {
    pub fn new(config: E2bConfig, timeout: Duration) -> Result<Self, ApiError> {
        let key = config.api_key_header();
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .build()
            .map_err(ApiError::transport)?;
        Ok(Self {
            config,
            key,
            http,
            timeout,
        })
    }

    pub fn config(&self) -> &E2bConfig {
        &self.config
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    pub(crate) async fn snapshot_is_absent(&self, template_id: &SnapshotTemplateId) -> Result<bool, ApiError> {
        match self
            .send::<()>(Method::GET, &format!("/templates/{}", template_id.as_str()), None)
            .await
        {
            Err(ApiError::NotFound(_)) => Ok(true),
            Ok(_) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn send<B: Serialize>(&self, method: Method, path: &str, body: Option<&B>) -> Result<bytes::Bytes, ApiError> {
        self.send_with_status(method, path, body)
            .await
            .map(|(_, _, bytes)| bytes)
    }

    async fn send_with_status<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<(StatusCode, HeaderMap, bytes::Bytes), ApiError> {
        let url = format!("{}{path}", self.config.api_url.as_str().trim_end_matches('/'));
        let mut request = self
            .http
            .request(method, url)
            .header(API_KEY_HEADER, self.key.clone())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let mut response = request.send().await.map_err(ApiError::transport)?;
        let status = response.status();
        let headers = std::mem::take(response.headers_mut());
        let retry_after = headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok());
        let bytes = response.bytes().await.map_err(ApiError::transport)?;
        if status.is_success() {
            Ok((status, headers, bytes))
        } else {
            Err(ApiError::from_status(status, retry_after, &bytes))
        }
    }

    fn id_path(id: &str, suffix: &str) -> Result<String, ApiError> {
        let valid = !id.is_empty()
            && id.len() <= MAX_ID_BYTES
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        if !valid {
            return Err(ApiError::Rejected {
                status: INVALID_ID_STATUS,
                message: "invalid sandbox id".to_owned(),
            });
        }
        Ok(format!("/sandboxes/{id}{suffix}"))
    }

    /// The path of a listed sandbox whatever its id holds: every byte but an ASCII letter, digit, `-` or `_` is
    /// percent-encoded, so the id stays one path segment.
    fn escaped_id_path(id: &str) -> Result<String, ApiError> {
        if id.is_empty() {
            return Err(ApiError::Rejected {
                status: INVALID_ID_STATUS,
                message: "empty sandbox id".to_owned(),
            });
        }
        let mut path = String::from("/sandboxes/");
        for byte in id.bytes() {
            if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                path.push(char::from(byte));
            } else {
                path.push_str(&format!("%{byte:02X}"));
            }
        }
        Ok(path)
    }

    fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
        serde_json::from_slice(bytes).map_err(|error| ApiError::Transport(format!("unexpected E2B response: {error}")))
    }

    pub async fn create_sandbox(&self, new: &NewSandbox) -> Result<SandboxInfo, ApiError> {
        let bytes = self.send(Method::POST, "/v2/sandboxes", Some(new)).await?;
        Self::parse(&bytes)
    }

    pub(crate) async fn create_snapshot(&self, id: &str) -> Result<CreatedSnapshot, ApiError> {
        let bytes = self
            .send(
                Method::POST,
                &Self::id_path(id, "/snapshots")?,
                Some(&MemoryRequest::keep_memory()),
            )
            .await?;
        if bytes.len() > MAX_CREATE_SNAPSHOT_REPLY_BYTES {
            return Err(ApiError::Transport(
                "snapshot create response exceeds the byte limit; safe cleanup is unavailable".to_owned(),
            ));
        }
        let created = Self::parse::<CreatedSnapshotWire>(&bytes).map_err(|error| {
            ApiError::Transport(format!(
                "snapshot create response cannot establish canonical cleanup identity: {error}; safe cleanup is unavailable"
            ))
        })?;
        let raw = created
            .id
            .strip_suffix(UNNAMED_SNAPSHOT_SUFFIX)
            .filter(|_| created.names.is_empty())
            .ok_or_else(|| {
                ApiError::Transport(
                    "unnamed snapshot returned no authoritative canonical raw:default identity; safe cleanup is unavailable"
                        .to_owned(),
                )
            })?;
        let template_id = SnapshotTemplateId::try_from(raw.to_owned()).map_err(|error| {
            ApiError::Transport(format!(
                "snapshot create response cannot establish canonical cleanup identity: {error}; safe cleanup is unavailable"
            ))
        })?;
        Ok(CreatedSnapshot { template_id })
    }

    pub(crate) async fn resolve_snapshot(&self, created: &CreatedSnapshot) -> Result<SnapshotBinding, ApiError> {
        let bytes = self
            .send::<()>(
                Method::GET,
                &format!("/templates/{}", created.template_id.as_str()),
                None,
            )
            .await?;
        if bytes.len() > MAX_RESOLVE_SNAPSHOT_REPLY_BYTES {
            return Err(ApiError::Transport(
                "snapshot resolver response exceeds the byte limit".to_owned(),
            ));
        }
        let template = Self::parse::<TemplateWire>(&bytes)?;
        let unique_ready_build = match template.builds.as_slice() {
            [BuildWire { build_id, status }] => *build_id == template.build_id && status == READY_BUILD_STATUS,
            _ => false,
        };
        if template.template_id != created.template_id || template.build_count != 1 || !unique_ready_build {
            return Err(ApiError::Transport(
                "snapshot resolver did not confirm the newly created template and unique ready build".to_owned(),
            ));
        }
        Ok(SnapshotBinding {
            template_id: template.template_id,
            build_id: template.build_id,
        })
    }

    pub(crate) async fn delete_snapshot(&self, template_id: &SnapshotTemplateId) -> Result<(), ApiError> {
        self.send::<()>(Method::DELETE, &format!("/templates/{}", template_id.as_str()), None)
            .await
            .map(|_| ())
    }

    async fn inspect<T: DeserializeOwned>(&self, id: &str) -> Result<T, ApiError> {
        let bytes = self.send::<()>(Method::GET, &Self::id_path(id, "")?, None).await?;
        Self::parse(&bytes)
    }

    pub async fn get_sandbox(&self, id: &str) -> Result<SandboxDetail, ApiError> {
        self.inspect(id).await
    }

    pub(crate) async fn get_native_access(&self, id: &str) -> Result<NativeSandboxAccess, ApiError> {
        self.inspect(id).await
    }

    /// Ids of the running or paused sandboxes whose metadata holds every entry of `filter`, across every page.
    pub(crate) async fn list_sandboxes_by_metadata(
        &self,
        filter: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, ApiError> {
        let metadata = metadata_query(filter);
        let mut found = Vec::new();
        let mut next_token = None;
        for _ in 0..MAX_LIST_PAGES {
            let path = list_sandboxes_path(&metadata, next_token.as_deref());
            let (_, headers, bytes) = self.send_with_status::<()>(Method::GET, &path, None).await?;
            let page = Self::parse::<Vec<ListedSandboxWire>>(&bytes)?;
            found.extend(
                page.into_iter()
                    .filter(|sandbox| sandbox.matches(filter))
                    .map(|sandbox| sandbox.sandbox_id),
            );
            next_token = headers
                .get(NEXT_TOKEN_HEADER)
                .and_then(|value| value.to_str().ok())
                .filter(|token| !token.is_empty())
                .map(str::to_owned);
            if next_token.is_none() {
                return Ok(found);
            }
        }
        Err(ApiError::Transport(
            "sandbox lookup did not finish within the page limit".to_owned(),
        ))
    }

    /// `Ok(false)` when the sandbox is already gone.
    pub async fn delete_sandbox(&self, id: &str) -> Result<bool, ApiError> {
        match self.send::<()>(Method::DELETE, &Self::id_path(id, "")?, None).await {
            Ok(_) => Ok(true),
            Err(ApiError::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Deletes a sandbox by the id E2B listed or created it under, even one the protocol cannot name, and reports
    /// whether a fresh lookup then misses it.
    pub(crate) async fn delete_listed_sandbox(&self, id: &str) -> Result<bool, ApiError> {
        let path = Self::escaped_id_path(id)?;
        match self.send::<()>(Method::DELETE, &path, None).await {
            Ok(_) | Err(ApiError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        match self.send::<()>(Method::GET, &path, None).await {
            Err(ApiError::NotFound(_)) => Ok(true),
            Ok(_) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Pauses the sandbox keeping its memory, so processes survive the pause.
    pub async fn pause_sandbox(&self, id: &str) -> Result<(), ApiError> {
        let (status, _, _) = self
            .send_with_status(
                Method::POST,
                &Self::id_path(id, "/pause")?,
                Some(&MemoryRequest::keep_memory()),
            )
            .await?;
        if status != StatusCode::NO_CONTENT {
            return Err(ApiError::Transport(format!(
                "E2B pause returned an unconfirmed HTTP status {status}"
            )));
        }
        Ok(())
    }

    pub(crate) async fn inspect_pause(&self, id: &str) -> Result<SandboxPauseObservation, ApiError> {
        Ok(match self.inspect(id).await? {
            PauseInspectionWire::Paused { sandbox_id, pause_mode } if sandbox_id == id => match pause_mode {
                Some(PauseModeWire::Full) => SandboxPauseObservation::FullSnapshot,
                None => SandboxPauseObservation::Transitioning,
                Some(PauseModeWire::Other) => SandboxPauseObservation::Unconfirmed,
            },
            PauseInspectionWire::Running { sandbox_id } if sandbox_id == id => SandboxPauseObservation::Running,
            _ => SandboxPauseObservation::Unconfirmed,
        })
    }

    /// E2B reports a live pausing execution as paused before its snapshot is committed.
    /// Only re-read the detail on a conflict; re-posting could pause a newer execution.
    pub(crate) async fn confirm_conflicting_pause(&self, id: &str) -> Result<PauseOutcome, ApiError> {
        tokio::time::timeout(self.timeout, async {
            loop {
                match self.inspect_pause(id).await? {
                    SandboxPauseObservation::FullSnapshot => return Ok(PauseOutcome::Paused),
                    SandboxPauseObservation::Running => return Ok(PauseOutcome::StillRunning),
                    SandboxPauseObservation::Transitioning => tokio::time::sleep(Duration::from_millis(250)).await,
                    SandboxPauseObservation::Unconfirmed => {
                        return Err(ApiError::Conflict(
                            "inspection did not confirm a full pause of the requested sandbox".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| ApiError::Conflict("pause snapshot is still unconfirmed".into()))?
    }

    /// Resumes a paused sandbox, or returns the running one. `timeout` is the new lifetime
    /// in seconds counted from now.
    pub async fn connect_sandbox(&self, id: &str, timeout: u32) -> Result<SandboxInfo, ApiError> {
        let path = Self::id_path(id, "/connect")?.replacen("/sandboxes/", "/v2/sandboxes/", 1);
        let (status, _, bytes) = self
            .send_with_status(Method::POST, &path, Some(&ConnectRequest { timeout }))
            .await?;
        if !matches!(status, StatusCode::OK | StatusCode::CREATED) {
            return Err(ApiError::Transport(format!(
                "E2B connect returned an unconfirmed HTTP status {status}"
            )));
        }
        Self::parse(&bytes)
    }
}
