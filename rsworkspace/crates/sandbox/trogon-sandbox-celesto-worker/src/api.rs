use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use crate::CelestoConfig;

const BASE: &str = "https://api.celesto.ai/v1/computers";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ComputerId(String);

impl ComputerId {
    pub(crate) fn parse(value: &str) -> Result<Self, ApiError> {
        let usable = value.strip_prefix("cmp_").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.len() <= 64 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
        if usable {
            Ok(Self(value.to_owned()))
        } else {
            Err(ApiError::InvalidComputer)
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ComputerStatus {
    Creating,
    Running,
    Stopping,
    Stopped,
    Starting,
    Restoring,
    Restorable,
    Deleting,
    Deleted,
    Error,
    Lost,
}

impl ComputerStatus {
    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, Self::Deleted | Self::Error | Self::Lost)
    }
}

#[derive(Deserialize)]
pub(crate) struct Computer {
    id: String,
    pub(crate) status: ComputerStatus,
    size_id: Option<String>,
    vcpus: Option<u32>,
    ram_mb: Option<u32>,
    disk_size_mb: Option<u32>,
    network_policy: Option<NetworkPolicy>,
    external_volume_enabled: Option<bool>,
    template_id: Option<String>,
    template_version: Option<String>,
}

impl Computer {
    pub(crate) fn matches(&self, config: &CelestoConfig) -> bool {
        self.size_id.as_deref() == Some(config.size.as_str())
            && self.vcpus == Some(config.size.vcpus())
            && self.ram_mb == Some(config.size.memory_mib())
            && self.disk_size_mb == Some(config.size.disk_mib())
            && self.network_policy.as_ref().is_some_and(|policy| policy.mode == "open")
            && self.external_volume_enabled == Some(false)
            && self.template_id.as_deref() == Some(config.template.as_str())
            && config
                .template_version
                .as_ref()
                .is_none_or(|version| self.template_version.as_ref() == Some(version))
    }
}

#[derive(Deserialize, Serialize)]
struct NetworkPolicy {
    mode: String,
}

#[derive(Serialize)]
pub(crate) struct CreateComputer<'a> {
    size_id: &'static str,
    template_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    template_version: Option<&'a str>,
    external_volume_enabled: bool,
    network_policy: NetworkPolicy,
}

#[derive(Deserialize)]
struct CreateReceipt {
    id: String,
}

#[derive(Deserialize)]
pub(crate) struct ExecReceipt {
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) exit_code: i32,
    #[serde(default)]
    pub(crate) timed_out: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ApiError {
    #[error("CELESTO_API_KEY is missing or malformed")]
    InvalidKey,
    #[error("Celesto HTTP client initialization failed")]
    Client,
    #[error("Celesto HTTP request failed before a response could be confirmed")]
    Transport,
    #[error("Celesto HTTP request returned status {0}")]
    Http(StatusCode),
    #[error("Celesto response was unreadable or exceeded the response limit")]
    InvalidResponse,
    #[error("Celesto returned an invalid computer identity")]
    InvalidComputer,
}

impl ApiError {
    pub(crate) fn definitely_refused_create(&self) -> bool {
        matches!(
            self,
            Self::Http(
                StatusCode::BAD_REQUEST
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::PAYMENT_REQUIRED
                    | StatusCode::FORBIDDEN
                    | StatusCode::UNPROCESSABLE_ENTITY
                    | StatusCode::TOO_MANY_REQUESTS
            )
        )
    }
}

pub(crate) struct CelestoApi {
    client: Client,
    base: String,
    account_fingerprint: String,
}

impl CelestoApi {
    pub(crate) fn production(key: &str) -> Result<Self, ApiError> {
        Self::new(BASE.to_owned(), key)
    }

    pub(crate) fn new(base: String, key: &str) -> Result<Self, ApiError> {
        if key.is_empty() || key.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(ApiError::InvalidKey);
        }
        let mut bearer = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| ApiError::InvalidKey)?;
        bearer.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, bearer);
        let mut account = Sha256::new();
        account.update(base.as_bytes());
        account.update([0]);
        account.update(key.as_bytes());
        let account_fingerprint = account
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let client = Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(5))
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ApiError::Client)?;
        Ok(Self {
            client,
            base,
            account_fingerprint,
        })
    }

    pub(crate) fn create_request(config: &CelestoConfig) -> CreateComputer<'_> {
        CreateComputer {
            size_id: config.size.as_str(),
            template_id: &config.template,
            template_version: config.template_version.as_deref(),
            external_volume_enabled: false,
            network_policy: NetworkPolicy {
                mode: "open".to_owned(),
            },
        }
    }

    pub(crate) fn account_fingerprint(&self) -> &str {
        &self.account_fingerprint
    }

    pub(crate) async fn create(&self, config: &CelestoConfig, idempotency_key: &str) -> Result<ComputerId, ApiError> {
        let body = Self::create_request(config);
        let response = self
            .client
            .post(&self.base)
            .header("Idempotency-Key", idempotency_key)
            .json(&body)
            .send()
            .await;
        let receipt: CreateReceipt = json(success(response)?).await?;
        ComputerId::parse(&receipt.id)
    }

    pub(crate) async fn get(&self, id: &ComputerId) -> Result<Option<Computer>, ApiError> {
        let response = self.request(Method::GET, id, "").send().await;
        if response
            .as_ref()
            .is_ok_and(|response| response.status() == StatusCode::NOT_FOUND)
        {
            return Ok(None);
        }
        let computer: Computer = json(success(response)?).await?;
        if id.as_str() != computer.id {
            return Err(ApiError::InvalidComputer);
        }
        Ok(Some(computer))
    }

    pub(crate) async fn delete(&self, id: &ComputerId) -> Result<bool, ApiError> {
        let response = self.request(Method::DELETE, id, "").send().await;
        if response
            .as_ref()
            .is_ok_and(|response| response.status() == StatusCode::NOT_FOUND)
        {
            return Ok(false);
        }
        success(response).map(|_| true)
    }

    pub(crate) async fn set_running(&self, id: &ComputerId, running: bool) -> Result<(), ApiError> {
        let path = if running { "/start" } else { "/stop" };
        let request = self.request(Method::POST, id, path);
        // Celesto requires an explicit length even when the request has no body.
        let request = request.header(reqwest::header::CONTENT_LENGTH, "0");
        success(request.send().await).map(|_| ())
    }

    pub(crate) async fn exec(&self, id: &ComputerId, command: &str, timeout: u32) -> Result<ExecReceipt, ApiError> {
        let response = self
            .request(Method::POST, id, "/exec")
            .timeout(Duration::from_secs(u64::from(timeout)) + REQUEST_TIMEOUT)
            .json(&serde_json::json!({"command": command, "timeout": timeout}))
            .send()
            .await;
        json(success(response)?).await
    }

    fn request(&self, method: Method, id: &ComputerId, suffix: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}/{}{suffix}", self.base, id.as_str()))
    }
}

fn success(response: Result<Response, reqwest::Error>) -> Result<Response, ApiError> {
    let response = response.map_err(|_| ApiError::Transport)?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(ApiError::Http(response.status()))
    }
}

async fn json<T: DeserializeOwned>(mut response: Response) -> Result<T, ApiError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ApiError::InvalidResponse)? {
        if chunk.len() > MAX_RESPONSE.saturating_sub(body.len()) {
            return Err(ApiError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ApiError::InvalidResponse)
}
