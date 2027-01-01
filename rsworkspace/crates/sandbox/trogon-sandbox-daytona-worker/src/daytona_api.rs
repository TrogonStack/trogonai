//! Daytona REST client: sandbox lifecycle on the control plane, and process and file calls through the sandbox's
//! toolbox proxy.
//!
//! The key is held only inside a sensitive header value, so it never shows up in `Debug` output or logs. Only a 404
//! confirms that something is absent; a 403, a 5xx or a transport failure stays an error.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use reqwest::{Method, RequestBuilder, Response};

use crate::constants::{CONNECT_TIMEOUT, PROXY_CACHE_LIMIT, TOOLBOX_DEADLINE_SLACK};
use crate::multipart::file_part;
use crate::proxy_url::ProxyUrl;
use crate::safe_id::safe_id;
use crate::{
    DaytonaApiError, DaytonaConfig, ExecuteReply, ExecuteRequest, GitCloneRequest, NewSandbox, PortPreview,
    SandboxRecord,
};

/// A client for the Daytona REST API.
#[derive(Debug, Clone)]
pub struct DaytonaApi {
    config: DaytonaConfig,
    http: reqwest::Client,
    timeout: Duration,
    proxies: Arc<Mutex<HashMap<String, ProxyUrl>>>,
}

impl DaytonaApi {
    /// Builds a client whose every request gives up after `timeout`.
    pub fn new(config: DaytonaConfig, timeout: Duration) -> Result<Self, DaytonaApiError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .build()
            .map_err(DaytonaApiError::transport)?;
        Ok(Self {
            config,
            http,
            timeout,
            proxies: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn config(&self) -> &DaytonaConfig {
        &self.config
    }

    /// The timeout every request carries unless a call extends it.
    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    pub(crate) fn control(&self, method: Method, path: &str) -> RequestBuilder {
        let base = self.config.endpoint().as_str().trim_end_matches('/');
        self.http
            .request(method, format!("{base}{path}"))
            .header(reqwest::header::AUTHORIZATION, self.config.api_key().header())
            .header(reqwest::header::ACCEPT, "application/json")
    }

    /// Turns a non-2xx response into the matching [`DaytonaApiError`].
    pub(crate) async fn check(response: Response) -> Result<Response, DaytonaApiError> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok());
        let bytes = response.bytes().await.map_err(DaytonaApiError::transport)?;
        Err(DaytonaApiError::from_status(status, retry_after, &bytes))
    }

    pub(crate) async fn send(request: RequestBuilder) -> Result<Bytes, DaytonaApiError> {
        let response = request.send().await.map_err(DaytonaApiError::transport)?;
        let response = Self::check(response).await?;
        response.bytes().await.map_err(DaytonaApiError::transport)
    }

    pub(crate) fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, DaytonaApiError> {
        serde_json::from_slice(bytes).map_err(DaytonaApiError::unexpected)
    }

    pub async fn create_sandbox(&self, new: &NewSandbox) -> Result<SandboxRecord, DaytonaApiError> {
        let bytes = Self::send(self.control(Method::POST, "/sandboxes").json(new)).await?;
        Self::parse(&bytes)
    }

    pub async fn get_sandbox(&self, id: &str) -> Result<SandboxRecord, DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        let bytes = Self::send(self.control(Method::GET, &format!("/sandboxes/{id}"))).await?;
        Self::parse(&bytes)
    }

    pub async fn start_sandbox(&self, id: &str) -> Result<(), DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        Self::send(self.control(Method::POST, &format!("/sandboxes/{id}/start")))
            .await
            .map(|_| ())
    }

    pub async fn stop_sandbox(&self, id: &str) -> Result<(), DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        Self::send(self.control(Method::POST, &format!("/sandboxes/{id}/stop")))
            .await
            .map(|_| ())
    }

    /// `Ok(false)` when the sandbox is already gone.
    pub async fn delete_sandbox(&self, id: &str) -> Result<bool, DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        let response = self
            .control(Method::DELETE, &format!("/sandboxes/{id}"))
            .send()
            .await
            .map_err(DaytonaApiError::transport)?;
        self.proxies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        match Self::check(response).await {
            Ok(response) if response.status() == reqwest::StatusCode::ACCEPTED => {
                self.wait_for_deletion(id).await?;
                Ok(true)
            }
            Ok(_) => Ok(true),
            Err(DaytonaApiError::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn wait_for_deletion(&self, id: &str) -> Result<(), DaytonaApiError> {
        let wait = async {
            while let Some(record) = self.find_sandbox(id).await? {
                if record.state == Some(crate::SandboxState::Deleted) {
                    break;
                }
                tokio::time::sleep(crate::constants::STATE_POLL_INTERVAL).await;
            }
            Ok(())
        };
        tokio::time::timeout(self.timeout(), wait)
            .await
            .map_err(|_| DaytonaApiError::Transport("Daytona did not confirm sandbox deletion in time".to_owned()))?
    }

    /// The public URL and token for `port` of a sandbox.
    pub async fn port_preview(&self, id: &str, port: u16) -> Result<PortPreview, DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        let bytes =
            Self::send(self.control(Method::POST, &format!("/sandboxes/{id}/ports/{port}/preview-url"))).await?;
        Self::parse(&bytes)
    }

    /// Keep the scoped token and URL together until refresh or sandbox deletion.
    async fn proxy_for(&self, id: &str) -> Result<ProxyUrl, DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        let known = self
            .proxies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .filter(|proxy| proxy.usable())
            .cloned();
        if let Some(proxy) = known {
            return Ok(proxy);
        }
        let proxy = ProxyUrl::discover(self, id).await?;
        let mut proxies = self.proxies.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if proxies.len() >= PROXY_CACHE_LIMIT {
            proxies.clear();
        }
        proxies.insert(id.to_owned(), proxy.clone());
        Ok(proxy)
    }

    pub(crate) async fn toolbox(
        &self,
        method: Method,
        id: &str,
        rest: &str,
    ) -> Result<RequestBuilder, DaytonaApiError> {
        let proxy = self.proxy_for(id).await?;
        Ok(self
            .http
            .request(method, format!("{}/{rest}", proxy.url))
            .header(reqwest::header::AUTHORIZATION, proxy.authorization)
            .header(reqwest::header::ACCEPT, "application/json"))
    }

    /// The timeout bounds the whole process, including every wait and log page.
    pub async fn execute(&self, id: &str, request: &ExecuteRequest) -> Result<ExecuteReply, DaytonaApiError> {
        let deadline = request.timeout.map_or(self.timeout(), |seconds| {
            self.timeout()
                .max(Duration::from_secs(seconds).saturating_add(TOOLBOX_DEADLINE_SLACK))
        });
        tokio::time::timeout(deadline, self.run_process(id, request, deadline))
            .await
            .map_err(|_| DaytonaApiError::Transport("toolbox execution timed out".to_owned()))?
    }

    /// The content of a file; a missing file is [`DaytonaApiError::NotFound`].
    pub async fn download(&self, id: &str, path: &str) -> Result<Bytes, DaytonaApiError> {
        let call = self.toolbox(Method::GET, id, "files/download").await?;
        Self::send(call.query(&[("path", path)])).await
    }

    pub async fn upload(&self, id: &str, path: &str, content: &[u8]) -> Result<(), DaytonaApiError> {
        let (boundary, body) = file_part(path, content);
        let call = self.toolbox(Method::POST, id, "files/bulk-upload").await?;
        let reply = Self::send(
            call.header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body),
        )
        .await?;
        crate::multipart::confirm_upload(&reply, path, content.len())
    }

    /// Removes a file; a file that is already gone is not an error.
    pub async fn delete_file(&self, id: &str, path: &str) -> Result<(), DaytonaApiError> {
        let call = self.toolbox(Method::DELETE, id, "files").await?;
        match Self::send(call.query(&[("path", path)])).await {
            Ok(_) | Err(DaytonaApiError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub async fn set_permissions(&self, id: &str, path: &str, mode: u32) -> Result<(), DaytonaApiError> {
        let call = self.toolbox(Method::POST, id, "files/permissions").await?;
        Self::send(call.query(&[("path", path), ("mode", &format!("{mode:o}"))]))
            .await
            .map(|_| ())
    }

    /// Creates `path` and its parents with the given octal `mode`.
    pub async fn create_folder(&self, id: &str, path: &str, mode: u32) -> Result<(), DaytonaApiError> {
        let call = self.toolbox(Method::POST, id, "files/folder").await?;
        Self::send(call.query(&[("path", path), ("mode", &format!("{mode:o}"))]))
            .await
            .map(|_| ())
    }

    pub async fn git_clone(&self, id: &str, request: &GitCloneRequest) -> Result<(), DaytonaApiError> {
        let call = self.toolbox(Method::POST, id, "git/clone").await?;
        Self::send(call.json(request)).await.map(|_| ())
    }
}
