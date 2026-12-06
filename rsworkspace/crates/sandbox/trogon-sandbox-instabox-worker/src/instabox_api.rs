use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use trogon_sandbox_protocol::FileNotFoundError;
use url::Url;

use crate::constants::{CREATE_TIMEOUT, DEFAULT_TIMEOUT, MAX_ERROR_RESPONSE_BYTES, MAX_FILE_BYTES, POLL};
use crate::{
    ApiErrorCode, ExecResult, InstaboxApiError, InstaboxApiKey, InstaboxEndpoint, Machine, MachineId, Operation,
    OperationState, PublicPort,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingResponse {
    Allow,
    Reject,
}

/// A client for the InstaBox machines API.
///
/// It never follows redirects, so the API key cannot leave the configured endpoint. Error messages from InstaBox
/// are discarded; only their bounded, machine-readable codes are retained.
#[derive(Clone)]
pub struct InstaboxApi {
    endpoint: InstaboxEndpoint,
    key: HeaderValue,
    http: reqwest::Client,
}

impl InstaboxApi {
    pub fn new(endpoint: InstaboxEndpoint, key: InstaboxApiKey) -> Result<Self, InstaboxApiError> {
        let mut key = HeaderValue::from_bytes(key.as_str().as_bytes()).map_err(|_| InstaboxApiError::ApiKeyHeader)?;
        key.set_sensitive(true);
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .map_err(InstaboxApiError::Client)?;
        Ok(Self { endpoint, key, http })
    }

    fn url(&self, segments: &[&str]) -> Result<Url, InstaboxApiError> {
        let mut url = self.endpoint.url().clone();
        {
            let mut path = url.path_segments_mut().map_err(|_| InstaboxApiError::UrlPath)?;
            path.pop_if_empty();
            for segment in segments {
                path.push(segment);
            }
        }
        Ok(url)
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.http
            .request(method, url)
            .header("x-api-key", self.key.clone())
            .header(ACCEPT, "application/json")
    }

    fn with_idempotency(request: RequestBuilder, key: impl AsRef<str>) -> Result<RequestBuilder, InstaboxApiError> {
        let key = key.as_ref();
        let valid = (1..=200).contains(&key.len()) && key.bytes().all(|byte| (0x21..=0x7e).contains(&byte));
        if !valid {
            return Err(InstaboxApiError::InvalidIdempotencyKey);
        }
        let value = HeaderValue::from_bytes(key.as_bytes()).map_err(|_| InstaboxApiError::InvalidIdempotencyKey)?;
        Ok(request.header("idempotency-key", value))
    }

    async fn send(
        &self,
        request: RequestBuilder,
        timeout: Duration,
        missing: MissingResponse,
        max_bytes: Option<usize>,
    ) -> Result<Option<Vec<u8>>, InstaboxApiError> {
        let response = request
            .timeout(timeout)
            .send()
            .await
            .map_err(InstaboxApiError::Transport)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND && missing == MissingResponse::Allow {
            return Ok(None);
        }
        if !status.is_success() {
            let code = match Self::read_bounded(response, MAX_ERROR_RESPONSE_BYTES).await {
                Ok(bytes) => ApiErrorCode::parse(&bytes),
                Err(InstaboxApiError::ResponseTooLarge { .. }) => None,
                Err(error) => return Err(error),
            };
            return Err(InstaboxApiError::Status { status, code });
        }
        let bytes = match max_bytes {
            Some(limit) => Self::read_bounded(response, limit).await?,
            None => response.bytes().await.map_err(InstaboxApiError::Transport)?.to_vec(),
        };
        Ok(Some(bytes))
    }

    async fn read_bounded(mut response: Response, limit: usize) -> Result<Vec<u8>, InstaboxApiError> {
        let too_large = || InstaboxApiError::ResponseTooLarge { max_bytes: limit };
        let capacity = response
            .content_length()
            .map(|length| {
                usize::try_from(length)
                    .ok()
                    .filter(|length| *length <= limit)
                    .ok_or_else(too_large)
            })
            .transpose()?
            .unwrap_or_default();
        let mut bytes = Vec::with_capacity(capacity);
        while let Some(chunk) = response.chunk().await.map_err(InstaboxApiError::Transport)? {
            if chunk.len() > limit - bytes.len() {
                return Err(too_large());
            }
            let length = bytes.len() + chunk.len();
            if length > bytes.capacity() {
                let capacity = length.max(bytes.capacity().saturating_mul(2)).min(limit);
                bytes.reserve_exact(capacity - bytes.len());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        timeout: Duration,
        missing: MissingResponse,
    ) -> Result<Option<T>, InstaboxApiError> {
        self.send(request, timeout, missing, None)
            .await?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(InstaboxApiError::Decode))
            .transpose()
    }

    fn file_url(&self, id: &MachineId, leaf: &[&str], path: &str) -> Result<Url, InstaboxApiError> {
        let valid = !path.is_empty() && path.len() <= 4096 && path.starts_with('/') && !path.contains('\0');
        if !valid {
            return Err(InstaboxApiError::InvalidFilePath);
        }
        let mut segments = vec!["v1", "machines", id.as_str()];
        segments.extend_from_slice(leaf);
        let mut url = self.url(&segments)?;
        url.query_pairs_mut().append_pair("path", path);
        Ok(url)
    }

    /// Lists every machine, following InstaBox's cursor pagination.
    pub async fn list(&self) -> Result<Vec<Machine>, InstaboxApiError> {
        self.list_matching_metadata(&[]).await
    }

    pub(crate) async fn list_matching_metadata(
        &self,
        metadata: &[(&str, &str)],
    ) -> Result<Vec<Machine>, InstaboxApiError> {
        #[derive(Deserialize)]
        struct MachineList {
            machines: Vec<Machine>,
            #[serde(rename = "nextCursor")]
            next_cursor: Option<String>,
        }

        let mut machines = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut url = self.url(&["v1", "machines"])?;
            {
                let mut query = url.query_pairs_mut();
                query.append_pair("limit", "100");
                for (key, value) in metadata {
                    query.append_pair("metadata", &format!("{key}:{value}"));
                }
                if let Some(cursor) = cursor.as_deref() {
                    query.append_pair("cursor", cursor);
                }
            }
            let page: MachineList = self
                .json(self.request(Method::GET, url), DEFAULT_TIMEOUT, MissingResponse::Allow)
                .await?
                .ok_or(InstaboxApiError::NotFound("the machine list"))?;
            machines.extend(page.machines);
            match page.next_cursor {
                Some(next) if !next.is_empty() => {
                    if cursor.as_deref() == Some(next.as_str()) {
                        return Err(InstaboxApiError::Protocol("the machine list cursor did not advance"));
                    }
                    cursor = Some(next);
                }
                _ => return Ok(machines),
            }
        }
    }

    pub async fn list_machines(&self) -> Result<Vec<Machine>, InstaboxApiError> {
        self.list().await
    }

    pub async fn get(&self, id: &MachineId) -> Result<Option<Machine>, InstaboxApiError> {
        let url = self.url(&["v1", "machines", id.as_str()])?;
        self.json(self.request(Method::GET, url), DEFAULT_TIMEOUT, MissingResponse::Allow)
            .await
    }

    pub async fn get_machine(&self, id: &MachineId) -> Result<Option<Machine>, InstaboxApiError> {
        self.get(id).await
    }

    /// Accepts a create and returns its operation. The machine is not ready until the operation succeeds.
    pub async fn create(&self, body: impl Serialize, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        let body = serde_json::to_value(body).map_err(InstaboxApiError::Decode)?;
        let url = self.url(&["v1", "machines"])?;
        let request = self.request(Method::POST, url).json(&body);
        let request = Self::with_idempotency(request, key)?;
        self.json(request, CREATE_TIMEOUT, MissingResponse::Reject)
            .await?
            .ok_or(InstaboxApiError::NotFound("the create operation"))
    }

    pub async fn create_machine(
        &self,
        body: impl Serialize,
        key: impl AsRef<str>,
    ) -> Result<Operation, InstaboxApiError> {
        self.create(body, key).await
    }

    /// Deletes a machine. `None` means it was already absent.
    pub async fn delete(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Option<Operation>, InstaboxApiError> {
        let url = self.url(&["v1", "machines", id.as_str()])?;
        let request = self.request(Method::DELETE, url);
        let request = Self::with_idempotency(request, key)?;
        let request = request.header("x-confirm-delete", id.as_str());
        self.json(request, DEFAULT_TIMEOUT, MissingResponse::Allow).await
    }

    pub async fn delete_machine(
        &self,
        id: &MachineId,
        key: impl AsRef<str>,
    ) -> Result<Option<Operation>, InstaboxApiError> {
        self.delete(id, key).await
    }

    /// Reads an operation, long-polling until its state or phase changes.
    pub async fn get_operation(&self, id: impl AsRef<str>) -> Result<Option<Operation>, InstaboxApiError> {
        let id = id.as_ref();
        if id.is_empty() {
            return Err(InstaboxApiError::InvalidOperationId);
        }
        let mut url = self.url(&["v1", "operations", id])?;
        url.query_pairs_mut().append_pair("wait", "25s");
        self.json(self.request(Method::GET, url), DEFAULT_TIMEOUT, MissingResponse::Allow)
            .await
    }

    pub async fn operation(&self, id: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        self.get_operation(id)
            .await?
            .ok_or(InstaboxApiError::NotFound("the operation"))
    }

    /// Waits for an operation to succeed. A failed operation becomes [`InstaboxApiError::OperationFailed`].
    pub async fn wait_operation(&self, id: impl AsRef<str>, limit: Duration) -> Result<Operation, InstaboxApiError> {
        let id = id.as_ref();
        if id.is_empty() {
            return Err(InstaboxApiError::InvalidOperationId);
        }
        let wait = async {
            loop {
                let operation = self
                    .get_operation(id)
                    .await?
                    .ok_or(InstaboxApiError::NotFound("the operation"))?;
                match &operation.state {
                    OperationState::Succeeded => return Ok(operation),
                    OperationState::Failed => {
                        return Err(InstaboxApiError::OperationFailed {
                            code: operation.failure_code(),
                        });
                    }
                    _ => {}
                }
                tokio::time::sleep(POLL).await;
            }
        };
        tokio::time::timeout(limit, wait)
            .await
            .map_err(|_| InstaboxApiError::OperationTimeout(limit))?
    }

    pub async fn wait_for_operation(
        &self,
        id: impl AsRef<str>,
        limit: Duration,
    ) -> Result<Operation, InstaboxApiError> {
        self.wait_operation(id, limit).await
    }

    pub async fn wait_for(&self, operation: &Operation, limit: Duration) -> Result<Operation, InstaboxApiError> {
        match operation.state {
            OperationState::Succeeded => Ok(operation.clone()),
            OperationState::Failed => Err(InstaboxApiError::OperationFailed {
                code: operation.failure_code(),
            }),
            _ => self.wait_operation(&operation.id, limit).await,
        }
    }

    /// Pauses a running machine, keeping its processes.
    pub async fn suspend(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        let url = self.url(&["v1", "machines", id.as_str(), "suspend"])?;
        let request = self.request(Method::POST, url);
        let request = Self::with_idempotency(request, key)?;
        self.json(request, DEFAULT_TIMEOUT, MissingResponse::Reject)
            .await?
            .ok_or(InstaboxApiError::NotFound("the suspend operation"))
    }

    pub async fn suspend_machine(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        self.suspend(id, key).await
    }

    /// Resumes a paused machine.
    pub async fn resume(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        let url = self.url(&["v1", "machines", id.as_str(), "resume"])?;
        let request = self.request(Method::POST, url);
        let request = Self::with_idempotency(request, key)?;
        self.json(request, DEFAULT_TIMEOUT, MissingResponse::Reject)
            .await?
            .ok_or(InstaboxApiError::NotFound("the resume operation"))
    }

    pub async fn resume_machine(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        self.resume(id, key).await
    }

    /// Starts a stopped machine, or resumes a paused one.
    pub async fn start(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        let url = self.url(&["v1", "machines", id.as_str(), "start"])?;
        let request = self.request(Method::POST, url);
        let request = Self::with_idempotency(request, key)?;
        self.json(request, DEFAULT_TIMEOUT, MissingResponse::Reject)
            .await?
            .ok_or(InstaboxApiError::NotFound("the start operation"))
    }

    pub async fn start_machine(&self, id: &MachineId, key: impl AsRef<str>) -> Result<Operation, InstaboxApiError> {
        self.start(id, key).await
    }

    /// Runs a command. The body is an InstaBox `ExecRequest` (`argv`, `envs`, `cwd`, `timeoutSeconds`).
    pub async fn exec(
        &self,
        id: &MachineId,
        body: impl Serialize,
        timeout: Duration,
    ) -> Result<ExecResult, InstaboxApiError> {
        let body = serde_json::to_value(body).map_err(InstaboxApiError::Decode)?;
        let url = self.url(&["v1", "machines", id.as_str(), "exec"])?;
        let request = self.request(Method::POST, url).json(&body);
        self.json(request, timeout, MissingResponse::Reject)
            .await?
            .ok_or(InstaboxApiError::NotFound("the machine"))
    }

    pub async fn exec_command(
        &self,
        id: &MachineId,
        body: impl Serialize,
        timeout: Duration,
    ) -> Result<ExecResult, InstaboxApiError> {
        self.exec(id, body, timeout).await
    }

    /// Publishes an HTTP port and returns its public URL.
    pub async fn publish_port(
        &self,
        id: &MachineId,
        port: u16,
        key: impl AsRef<str>,
    ) -> Result<PublicPort, InstaboxApiError> {
        self.publish_port_with_access(id, port, "public", key).await
    }

    /// Publishes a port with an explicit access mode (`public` or `private`).
    pub async fn publish_port_with_access(
        &self,
        id: &MachineId,
        port: u16,
        access: &str,
        key: impl AsRef<str>,
    ) -> Result<PublicPort, InstaboxApiError> {
        #[derive(Serialize)]
        struct PublishPort<'a> {
            port: u16,
            access: &'a str,
        }

        if !matches!(access, "public" | "private") {
            return Err(InstaboxApiError::InvalidPortAccess);
        }
        let url = self.url(&["v1", "machines", id.as_str(), "ports"])?;
        let request = self.request(Method::POST, url).json(&PublishPort { port, access });
        let request = Self::with_idempotency(request, key)?;
        self.json(request, DEFAULT_TIMEOUT, MissingResponse::Reject)
            .await?
            .ok_or(InstaboxApiError::NotFound("the published port"))
    }

    pub async fn list_ports(&self, id: &MachineId) -> Result<Vec<PublicPort>, InstaboxApiError> {
        #[derive(Deserialize)]
        struct PortList {
            ports: Vec<PublicPort>,
        }

        let url = self.url(&["v1", "machines", id.as_str(), "ports"])?;
        let list: PortList = self
            .json(self.request(Method::GET, url), DEFAULT_TIMEOUT, MissingResponse::Allow)
            .await?
            .ok_or(InstaboxApiError::NotFound("the machine ports"))?;
        Ok(list.ports)
    }

    pub async fn ports(&self, id: &MachineId) -> Result<Vec<PublicPort>, InstaboxApiError> {
        self.list_ports(id).await
    }

    /// Removes a published port. `false` means it was already absent.
    pub async fn unpublish_port(
        &self,
        id: &MachineId,
        port: u16,
        key: impl AsRef<str>,
    ) -> Result<bool, InstaboxApiError> {
        let url = self.url(&["v1", "machines", id.as_str(), "ports", &port.to_string()])?;
        let request = self.request(Method::DELETE, url);
        let request = Self::with_idempotency(request, key)?;
        Ok(self
            .send(request, DEFAULT_TIMEOUT, MissingResponse::Allow, None)
            .await?
            .is_some())
    }

    /// Writes exact bytes through the native file endpoint, creating parent directories as needed.
    pub async fn write_file(
        &self,
        id: &MachineId,
        path: &str,
        mode: u32,
        content: impl AsRef<[u8]>,
    ) -> Result<(), InstaboxApiError> {
        let mut url = self.file_url(id, &["files"], path)?;
        url.query_pairs_mut()
            .append_pair("mode", &format!("{mode:04o}"))
            .append_pair("parents", "true");
        let request = self
            .request(Method::PUT, url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(content.as_ref().to_vec());
        self.send(request, CREATE_TIMEOUT, MissingResponse::Reject, None)
            .await?;
        Ok(())
    }

    /// Writes exact bytes with the content before the mode, for callers that prefer that order.
    pub async fn upload_file(
        &self,
        id: &MachineId,
        path: &str,
        content: impl AsRef<[u8]>,
        mode: u32,
    ) -> Result<(), InstaboxApiError> {
        self.write_file(id, path, mode, content).await
    }

    /// Reads exact bytes through the native file content endpoint.
    pub async fn read_file(&self, id: &MachineId, path: &str) -> Result<Vec<u8>, InstaboxApiError> {
        let url = self.file_url(id, &["files", "content"], path)?;
        let request = self
            .request(Method::GET, url)
            .header(ACCEPT, "application/octet-stream");
        self.send(request, CREATE_TIMEOUT, MissingResponse::Allow, Some(MAX_FILE_BYTES))
            .await?
            .ok_or_else(|| InstaboxApiError::FileNotFound(FileNotFoundError { path: path.to_owned() }))
    }

    pub async fn read_file_bytes(&self, id: &MachineId, path: &str) -> Result<Vec<u8>, InstaboxApiError> {
        self.read_file(id, path).await
    }
}

#[cfg(test)]
mod tests;
