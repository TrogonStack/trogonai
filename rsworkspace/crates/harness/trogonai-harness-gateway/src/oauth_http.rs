//! Putting an OAuth request on the wire.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_auth::secret::SecretBytes;
use trogonai_harness_auth::transport::{Authorization, Method, OAuthTransport, Request, Response, TransportError};
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::http::{HttpRequest, HttpTransport, Method as HttpMethod, ResponseBody};

use crate::provider::USER_AGENT;

mod constants;
pub use constants::DEFAULT_OAUTH_DEADLINE;
use constants::{DEADLINE_PASSED, FORM_CONTENT_TYPE, JSON_CONTENT_TYPE, MAX_OAUTH_RESPONSE_BYTES, RESPONSE_TOO_LARGE};

/// An OAuth transport that sends through whatever HTTP the host has.
pub struct HostOAuthTransport<T> {
    /// What the request is sent over.
    http: T,
    /// What the deadline is measured on.
    timer: Arc<dyn Timer>,
}

impl<T> HostOAuthTransport<T> {
    /// A transport sending over `http`, timing requests on `timer`.
    #[must_use]
    pub const fn new(http: T, timer: Arc<dyn Timer>) -> Self {
        Self { http, timer }
    }
}

#[async_trait]
impl<T: HttpTransport> OAuthTransport for HostOAuthTransport<T> {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        let deadline = request.deadline.unwrap_or(DEFAULT_OAUTH_DEADLINE);
        let sending = send(&self.http, http_request(&request));
        // The answer is polled first, because unlike a cancellation there is
        // nobody a passed deadline is owed an answer to: a response that arrived
        // is a response, whatever the clock says about it afterwards.
        match select(std::pin::pin!(sending), std::pin::pin!(self.timer.sleep(deadline))).await {
            Either::Left((answer, _)) => answer,
            Either::Right(((), _)) => Err(TransportError::Failed(DEADLINE_PASSED.to_owned())),
        }
    }
}

/// The request the host is asked to send.
fn http_request(request: &Request<'_>) -> HttpRequest {
    let mut http = HttpRequest {
        method: match request.method {
            Method::Get => HttpMethod::Get,
            Method::PostForm | Method::PostJson => HttpMethod::Post,
        },
        url: request.url.to_owned(),
        headers: std::collections::BTreeMap::new(),
        body: request.payload.map(|payload| payload.to_owned().into()),
        redirects: trogonai_harness_host::Redirects::Returned,
    }
    .header("user-agent", USER_AGENT);
    match request.method {
        Method::Get => {}
        Method::PostForm => {
            http = http.header("content-type", FORM_CONTENT_TYPE);
        }
        Method::PostJson => {
            http = http.header("content-type", JSON_CONTENT_TYPE);
        }
    }
    if let Some(authorization) = request.authorization {
        let value = match authorization {
            Authorization::Bearer(credential) => format!("Bearer {}", credential.expose()),
            Authorization::Preformatted(value) => value.to_owned(),
        };
        http = http.header("authorization", value);
    }
    http
}

/// Sends one request and reads as much of the answer as the runtime will hold.
async fn send<T: HttpTransport>(http: &T, request: HttpRequest) -> Result<Response, TransportError> {
    let response = http
        .send(request)
        .await
        .map_err(|error| TransportError::Failed(error.to_string()))?;
    let accepted = response.status == 200;
    let body = collect_secret(response.body).await?;
    Ok(match accepted {
        true => Response::accepted(body),
        false => Response::rejected(body),
    })
}

/// Collects a body a chunk at a time, refusing one that runs past the ceiling.
async fn collect_secret(mut body: ResponseBody) -> Result<SecretBytes, TransportError> {
    let mut collected = SecretBytes::empty();
    collected.reserve(MAX_OAUTH_RESPONSE_BYTES);
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|error| TransportError::Failed(error.to_string()))?;
        if collected.len() + chunk.len() > MAX_OAUTH_RESPONSE_BYTES {
            return Err(TransportError::Failed(RESPONSE_TOO_LARGE.to_owned()));
        }
        collected.push_bytes(&chunk);
    }
    Ok(collected)
}

#[cfg(test)]
mod tests;
