use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};
use zeroize::Zeroizing;

use super::model::Endpoint;
use super::{
    ApiError, CONTROL_RESPONSE_LIMIT, CONTROL_TIMEOUT, CloudApi, ExecOutput, ExecRequest, Sandbox, SandboxId,
    SandboxStatus, append_segments, bearer, json, require_success, response_bytes, validate_https,
};

const DATA_EXEC_RESPONSE_LIMIT: usize = 24 * 1024 * 1024;
const FILE_CONTENT_TYPE: &str = "application/octet-stream";

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
enum Permission {
    #[serde(rename = "sandboxesExec")]
    Execute,
    #[serde(rename = "sandboxesFilesRead")]
    ReadFiles,
    #[serde(rename = "sandboxesFilesWrite")]
    WriteFiles,
}

struct DataOperation {
    permission: Permission,
    capability: &'static str,
    path: &'static [&'static str],
}

const EXEC: DataOperation = DataOperation {
    permission: Permission::Execute,
    capability: "exec",
    path: &["v1", "processes", "exec"],
};

const READ: DataOperation = DataOperation {
    permission: Permission::ReadFiles,
    capability: "readFile",
    path: &["v1", "files", "content"],
};

const WRITE: DataOperation = DataOperation {
    permission: Permission::WriteFiles,
    capability: "writeFile",
    path: &["v1", "files", "content"],
};

#[derive(Serialize)]
struct CredentialRequest {
    permissions: [Permission; 1],
}

#[derive(Deserialize)]
struct EndpointCredential {
    token: String,
    sandbox: String,
    audience: String,
    permissions: Vec<Permission>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ExecResponse {
    exit_code: i32,
    stdout: String,
    stderr: String,
    incomplete: bool,
}

impl CloudApi {
    pub fn validate_exec_endpoint(&self, sandbox: &Sandbox) -> Result<(), ApiError> {
        let endpoint = running_endpoint(sandbox)?;
        self.checked_endpoint(&sandbox.id, endpoint, &EXEC)?;
        Ok(())
    }

    pub async fn exec(&self, id: &SandboxId, request: &ExecRequest, timeout: Duration) -> Result<ExecOutput, ApiError> {
        if request.cmd.is_empty() {
            return Err(ApiError::InvalidRequest);
        }
        let deadline = Instant::now().checked_add(timeout).ok_or(ApiError::InvalidRequest)?;
        let prepared = timeout_at(deadline, self.data(id, &EXEC, Method::POST))
            .await
            .map_err(|_| ApiError::Timeout)??;
        if Instant::now() >= deadline {
            return Err(ApiError::Timeout);
        }
        timeout_at(deadline, async {
            let response = prepared
                .json(request)
                .send()
                .await
                .map_err(|error| uncertain_exec_error(error.into()))?;
            let response = require_success(response).map_err(uncertain_exec_error)?;
            let result: ExecResponse = json(response, DATA_EXEC_RESPONSE_LIMIT)
                .await
                .map_err(uncertain_exec_error)?;
            Ok(ExecOutput {
                exit_code: result.exit_code,
                stdout: decode_output(&result.stdout)?,
                stderr: decode_output(&result.stderr)?,
                incomplete: result.incomplete,
            })
        })
        .await
        .map_err(|_| ApiError::ExecTimeout)?
    }

    pub async fn read_file(&self, id: &SandboxId, path: &str, max_bytes: usize) -> Result<Bytes, ApiError> {
        let response = self
            .data(id, &READ, Method::GET)
            .await?
            .timeout(CONTROL_TIMEOUT)
            .query(&[("path", path)])
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(ApiError::GuestFileNotFound);
        }
        let response = require_success(response)?;
        let length = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|length| length.parse::<usize>().ok())
            .ok_or(ApiError::InvalidResponse)?;
        if length > max_bytes {
            return Err(ApiError::ResponseTooLarge);
        }
        let content = response_bytes(response, length).await?;
        if content.len() != length {
            return Err(ApiError::InvalidResponse);
        }
        Ok(content)
    }

    pub async fn write_file(
        &self,
        id: &SandboxId,
        path: &str,
        mode: Option<u32>,
        content: Bytes,
    ) -> Result<(), ApiError> {
        let mut request = self
            .data(id, &WRITE, Method::PUT)
            .await?
            .timeout(CONTROL_TIMEOUT)
            .query(&[("path", path)])
            .header(CONTENT_TYPE, FILE_CONTENT_TYPE)
            .body(content);
        if let Some(mode) = mode {
            request = request.query(&[("mode", mode)]);
        }
        require_success(request.send().await?)?;
        Ok(())
    }

    async fn data(
        &self,
        id: &SandboxId,
        operation: &DataOperation,
        method: Method,
    ) -> Result<RequestBuilder, ApiError> {
        let sandbox = self.get(id).await?.ok_or(ApiError::NotFound)?;
        let endpoint = running_endpoint(&sandbox)?;
        let uri = self.checked_endpoint(id, endpoint, operation)?;
        let credential = self.endpoint_credential(id, endpoint, operation).await?;
        Ok(self
            .http
            .request(method, append_segments(&uri, operation.path)?)
            .header(AUTHORIZATION, credential))
    }

    fn checked_endpoint(
        &self,
        id: &SandboxId,
        endpoint: &Endpoint,
        operation: &DataOperation,
    ) -> Result<Url, ApiError> {
        let uri = Url::parse(&endpoint.uri).map_err(|_| ApiError::UnsafeEndpoint)?;
        if !self.endpoint_trust.permits(&uri)
            || !tls_endpoint(&uri)
            || endpoint.protocol != "http"
            || endpoint.authentication.scheme != "scopedBearer"
            || endpoint.api_version != "v1"
            || endpoint.credential_audience.is_empty()
            || endpoint.sandbox.strip_prefix("sandboxes/") != Some(id.as_str())
            || endpoint.sandbox_uid != id.as_str()
        {
            return Err(ApiError::UnsafeEndpoint);
        }
        if !endpoint
            .capabilities
            .iter()
            .any(|capability| capability == operation.capability)
        {
            return Err(ApiError::Unsupported);
        }
        Ok(uri)
    }

    async fn endpoint_credential(
        &self,
        id: &SandboxId,
        endpoint: &Endpoint,
        operation: &DataOperation,
    ) -> Result<HeaderValue, ApiError> {
        let request = self
            .management(Method::POST, &["v1", "sandboxes", id.as_str(), "endpoint-credentials"])?
            .json(&CredentialRequest {
                permissions: [operation.permission],
            });
        let response = self.send_management(request).await?;
        let credential: EndpointCredential = json(require_success(response)?, CONTROL_RESPONSE_LIMIT).await?;
        let token = Zeroizing::new(credential.token);
        if credential.sandbox != endpoint.sandbox
            || credential.audience != endpoint.credential_audience
            || credential.permissions != [operation.permission]
        {
            return Err(ApiError::CredentialBinding);
        }
        bearer(&token)
    }
}

fn running_endpoint(sandbox: &Sandbox) -> Result<&Endpoint, ApiError> {
    if sandbox.status != SandboxStatus::Running {
        return Err(ApiError::NotReady);
    }
    sandbox.endpoint.as_ref().ok_or(ApiError::NotReady)
}

fn decode_output(encoded: &str) -> Result<Vec<u8>, ApiError> {
    STANDARD.decode(encoded).map_err(|_| ApiError::ExecUncertain)
}

fn uncertain_exec_error(error: ApiError) -> ApiError {
    match error {
        ApiError::Timeout | ApiError::Http(StatusCode::REQUEST_TIMEOUT) => ApiError::ExecTimeout,
        ApiError::Transport | ApiError::InvalidResponse | ApiError::ResponseTooLarge => ApiError::ExecUncertain,
        ApiError::Http(status) if status.is_server_error() => ApiError::ExecUncertain,
        other => other,
    }
}

fn tls_endpoint(uri: &Url) -> bool {
    #[cfg(test)]
    if uri.scheme() == "http"
        && uri.host_str() == Some("127.0.0.1")
        && uri.query().is_none()
        && uri.fragment().is_none()
        && uri.username().is_empty()
        && uri.password().is_none()
    {
        return true;
    }
    validate_https(uri).is_ok()
}
