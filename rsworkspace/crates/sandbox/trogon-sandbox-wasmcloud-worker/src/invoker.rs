use std::time::Duration;

use http::StatusCode;
use tokio::time::{Instant, timeout_at};

use crate::constants;
use crate::constants::{MAX_RUN_RESPONSE_BYTES, RUN_PATH, TOKEN_HEADER};
use crate::{InvokeError, RunOutcome};

/// Calls the runner's `POST /run` through the host's ingress.
///
/// Retry rules, all inside one overall deadline:
/// Only connect errors are retried. Ingress provides no proof that a 404 or 503 preceded forwarding.
/// - A failure to connect also means nothing was sent: retry.
/// - Any other transport failure may have happened after the guest started: `Ambiguous`, never retried.
/// - When the deadline passes the in-flight request is dropped, which closes the connection and
///   cancels the run on the host. That is the only cancel Desktop honours.
#[derive(Debug, Clone)]
pub struct Invoker {
    client: reqwest::Client,
}

impl Invoker {
    pub fn new() -> Result<Self, InvokeError> {
        // Idle connections are never reused, so dropping a request really closes its connection.
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(InvokeError::Build)?;
        Ok(Self { client })
    }

    /// Runs the guest once. `ingress_url` is the base URL of the ingress, for example
    /// `http://127.0.0.1:8080`, and `host` is the workload's ingress host.
    pub async fn run(
        &self,
        ingress_url: &str,
        host: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<RunOutcome, InvokeError> {
        self.run_with_retries(ingress_url, host, token, Instant::now() + deadline)
            .await
    }

    async fn run_with_retries(
        &self,
        ingress_url: &str,
        host: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<RunOutcome, InvokeError> {
        let url = format!("{}{RUN_PATH}", ingress_url.trim_end_matches('/'));
        let mut backoff = constants::FIRST_BACKOFF;
        loop {
            let request = self
                .client
                .post(&url)
                .header(http::header::HOST, host)
                .header(TOKEN_HEADER, token)
                .send();
            match timeout_at(deadline, request).await.map_err(|_| InvokeError::TimedOut)? {
                Err(e) if e.is_builder() => return Err(InvokeError::Build(e)),
                Err(e) if e.is_connect() => {}
                Err(e) => return Err(InvokeError::Ambiguous(e)),
                Ok(response) => match response.status() {
                    StatusCode::NOT_FOUND | StatusCode::SERVICE_UNAVAILABLE => {
                        return Err(InvokeError::AmbiguousStatus(response.status()));
                    }
                    StatusCode::OK => {
                        let bytes = timeout_at(deadline, read_bounded(response))
                            .await
                            .map_err(|_| InvokeError::TimedOut)??;
                        return RunOutcome::from_json(&bytes);
                    }
                    StatusCode::INTERNAL_SERVER_ERROR => return Err(InvokeError::GuestTrap),
                    StatusCode::FORBIDDEN => return Err(InvokeError::TokenRejected),
                    other => return Err(InvokeError::Rejected(other)),
                },
            }
            timeout_at(deadline, tokio::time::sleep(backoff))
                .await
                .map_err(|_| InvokeError::ConnectDeadline)?;
            backoff = (backoff * 2).min(constants::MAX_BACKOFF);
        }
    }
}

async fn read_bounded(mut response: reqwest::Response) -> Result<Vec<u8>, InvokeError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(InvokeError::Ambiguous)? {
        if body.len() + chunk.len() > MAX_RUN_RESPONSE_BYTES {
            return Err(InvokeError::TooLarge {
                limit: MAX_RUN_RESPONSE_BYTES,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests;
