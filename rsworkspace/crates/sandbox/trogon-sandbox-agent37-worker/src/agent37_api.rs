use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::constants::{CREATE_TIMEOUT, DEFAULT_TIMEOUT, READ_CHUNK_BYTES, READ_CHUNK_SCRIPT, READ_EXIT_NOT_FOUND};
use crate::create_requests::ExecBody;
use crate::{
    Agent37ApiError, Agent37ApiKey, Agent37Endpoint, ApiErrorCode, Billing, ExecOutput, FundingFlag, GuestCommand,
    Instance, InstanceId, InstanceStatus,
};

/// A client for the Agent37 instances API.
///
/// It never follows redirects, so the bearer key cannot leave the configured endpoint.
#[derive(Clone)]
pub struct Agent37Api {
    endpoint: Agent37Endpoint,
    key: Agent37ApiKey,
    http: reqwest::Client,
    funding: Arc<FundingFlag>,
}

impl Agent37Api {
    pub fn new(endpoint: Agent37Endpoint, key: Agent37ApiKey) -> Result<Self, Agent37ApiError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .map_err(Agent37ApiError::Client)?;
        Ok(Self {
            endpoint,
            key,
            http,
            funding: Arc::new(FundingFlag::default()),
        })
    }

    fn url(&self, segments: &[&str]) -> Result<Url, Agent37ApiError> {
        let path = format!("/v1/instances/{}", segments.join("/"));
        Ok(self.endpoint.url().join(path.trim_end_matches('/'))?)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Option<Value>, Agent37ApiError> {
        let mut request = self
            .http
            .request(method.clone(), url)
            .timeout(timeout)
            .header(reqwest::header::AUTHORIZATION, self.key.header())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND && (method == Method::GET || method == Method::DELETE) {
            return Ok(None);
        }
        let bytes = response.bytes().await?;
        if !status.is_success() {
            let code = ApiErrorCode::parse(&bytes);
            if status == StatusCode::PAYMENT_REQUIRED {
                let refusal = match code.as_ref().map(ApiErrorCode::as_str) {
                    Some("insufficient_balance") => Some(Agent37ApiError::InsufficientBalance),
                    Some("instance_suspended") => Some(Agent37ApiError::InstanceSuspended),
                    _ => None,
                };
                if let Some(refusal) = refusal {
                    self.funding.mark_unfunded();
                    return Err(refusal);
                }
            }
            return Err(Agent37ApiError::Status { status, code });
        }
        if bytes.is_empty() {
            return Ok(Some(Value::Null));
        }
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: Option<&Value>,
        timeout: Duration,
        missing: &'static str,
    ) -> Result<T, Agent37ApiError> {
        let value = self
            .send(method, self.url(segments)?, body, timeout)
            .await?
            .ok_or(Agent37ApiError::NotFound(missing))?;
        Ok(serde_json::from_value(value)?)
    }

    pub async fn list(&self) -> Result<Vec<Instance>, Agent37ApiError> {
        #[derive(serde::Deserialize)]
        struct Listing {
            data: Vec<Instance>,
        }
        let listing: Listing = self
            .call(Method::GET, &[""], None, DEFAULT_TIMEOUT, "the instance list")
            .await?;
        Ok(listing.data)
    }

    pub async fn create(&self, body: &Value) -> Result<Instance, Agent37ApiError> {
        let since = self.funding.generation();
        let instance = self
            .call(Method::POST, &[""], Some(body), CREATE_TIMEOUT, "the new instance")
            .await?;
        self.funding.mark_funded_since(since);
        Ok(instance)
    }

    /// Whether a call has been refused for want of funds since the wallet was last seen funded.
    pub fn is_unfunded(&self) -> bool {
        self.funding.is_unfunded()
    }

    /// Reads the wallet and clears the unfunded flag when it can cover instances. A failed read leaves it as it
    /// was.
    pub async fn refresh_funding(&self) -> Result<(), Agent37ApiError> {
        let since = self.funding.generation();
        let url = self.endpoint.url().join("/v1/billing")?;
        let value = self
            .send(Method::GET, url, None, DEFAULT_TIMEOUT)
            .await?
            .ok_or(Agent37ApiError::NotFound("the billing account"))?;
        let billing: Billing = serde_json::from_value(value)?;
        if billing.can_fund_instances() {
            self.funding.mark_funded_since(since);
        }
        Ok(())
    }

    pub async fn get(&self, id: &InstanceId) -> Result<Option<Instance>, Agent37ApiError> {
        let url = self.url(&[id.as_str()])?;
        match self.send(Method::GET, url, None, DEFAULT_TIMEOUT).await? {
            Some(value) => Ok(Some(serde_json::from_value(value)?)),
            None => Ok(None),
        }
    }

    /// Deleting is final and idempotent: an instance that is already gone is success.
    pub async fn delete(&self, id: &InstanceId) -> Result<(), Agent37ApiError> {
        let url = self.url(&[id.as_str()])?;
        self.send(Method::DELETE, url, None, DEFAULT_TIMEOUT).await?;
        Ok(())
    }

    /// Puts the instance to sleep with its memory saved; `start` wakes it.
    pub async fn sleep(&self, id: &InstanceId) -> Result<(), Agent37ApiError> {
        let url = self.url(&[id.as_str(), "sleep"])?;
        self.send(Method::POST, url, None, Duration::from_secs(120)).await?;
        Ok(())
    }

    /// Starts or wakes the instance and returns the status it reports, which is `starting` while the start
    /// continues in the background.
    pub async fn start(&self, id: &InstanceId) -> Result<InstanceStatus, Agent37ApiError> {
        #[derive(serde::Deserialize)]
        struct Started {
            status: InstanceStatus,
        }
        let started: Started = self
            .call(
                Method::POST,
                &[id.as_str(), "start"],
                None,
                Duration::from_secs(120),
                "the instance",
            )
            .await?;
        Ok(started.status)
    }

    pub async fn exec(
        &self,
        id: &InstanceId,
        command: &GuestCommand,
        timeout: Duration,
    ) -> Result<ExecOutput, Agent37ApiError> {
        let body = serde_json::to_value(ExecBody {
            command: command.as_str(),
        })
        .map_err(Agent37ApiError::Decode)?;
        self.call(
            Method::POST,
            &[id.as_str(), "exec"],
            Some(&body),
            timeout,
            "the instance",
        )
        .await
    }

    /// Reads the 192 KiB chunk of `path` starting at `offset`, which must sit on a chunk boundary. The flag is
    /// true when the chunk was full, so a further chunk may follow.
    pub async fn read_file_chunk(
        &self,
        id: &InstanceId,
        path: &str,
        offset: usize,
    ) -> Result<(Vec<u8>, bool), Agent37ApiError> {
        if path.is_empty() || path.contains('\0') || !offset.is_multiple_of(READ_CHUNK_BYTES) {
            return Err(Agent37ApiError::InvalidReadPosition);
        }
        let skip = (offset / READ_CHUNK_BYTES).to_string();
        let command = GuestCommand::shell(READ_CHUNK_SCRIPT, &[path, &skip])?;
        let output = self.exec(id, &command, Duration::from_secs(60)).await?;
        if output.exit_code == READ_EXIT_NOT_FOUND {
            return Err(Agent37ApiError::FileNotFound(
                trogon_sandbox_protocol::FileNotFoundError { path: path.into() },
            ));
        }
        if output.exit_code != 0 {
            return Err(Agent37ApiError::GuestRead(output.exit_code));
        }
        if output.truncated {
            return Err(Agent37ApiError::ReadTruncated);
        }
        let chunk = base64::engine::general_purpose::STANDARD.decode(output.stdout.trim())?;
        let full = chunk.len() == READ_CHUNK_BYTES;
        Ok((chunk, full))
    }
}
