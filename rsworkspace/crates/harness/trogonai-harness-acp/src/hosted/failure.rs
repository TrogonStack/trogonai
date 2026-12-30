use std::sync::Arc;
use std::task::Poll;

use futures_util::stream;
use serde_json::Value;
use trogonai_harness_contracts::provider::names_quota_exhaustion;
use trogonai_harness_host::http::HttpResponse;
use trogonai_harness_types::json::is_strict_document;

use super::constants::MAX_REFUSAL_BYTES;
use super::{RequestFailure, Requests};
use crate::jsonrpc::ProviderFailure;

pub(super) fn refusal(response: &mut HttpResponse, requests: &Arc<Requests>) -> ProviderFailure {
    let status = response.status;
    let fallback = match status {
        400 | 422 => ProviderFailure::InvalidRequest,
        402 => ProviderFailure::HttpError,
        429 => ProviderFailure::RateLimited,
        408 | 504 => return ProviderFailure::Timeout,
        _ => return ProviderFailure::HttpError,
    };
    // Observe only what the gateway reads under its own deadline. A prefix, even
    // one that parses as JSON, cannot change the status-based classification.
    let mut stream = std::mem::replace(&mut response.body, Box::pin(stream::empty()));
    let requests = Arc::clone(requests);
    let mut body = Some(Vec::new());
    response.body = Box::pin(stream::poll_fn(move |cx| {
        let next = stream.as_mut().poll_next(cx);
        match &next {
            Poll::Ready(Some(Ok(chunk))) => {
                if let Some(bytes) = &mut body {
                    if chunk.len() <= MAX_REFUSAL_BYTES - bytes.len() {
                        bytes.extend_from_slice(chunk);
                    } else {
                        body = None;
                    }
                }
            }
            Poll::Ready(Some(Err(_))) => body = None,
            Poll::Ready(None) => {
                if let Some(reason) = body.take().and_then(|bytes| classify(status, &bytes))
                    && let Ok(mut failure) = requests.failure.lock()
                {
                    *failure = Some(RequestFailure::Http { status, reason });
                }
            }
            Poll::Pending => {}
        }
        next
    }));
    fallback
}

fn classify(status: u16, bytes: &[u8]) -> Option<ProviderFailure> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !is_strict_document(text) {
        return None;
    }
    let body: Value = serde_json::from_str(text).ok()?;
    match status {
        400 | 422 if body["error"]["code"] == "context_length_exceeded" => {
            Some(ProviderFailure::ContextCapacityExceeded)
        }
        402 | 429 if names_quota_exhaustion(body.as_object()?) => Some(ProviderFailure::QuotaExhausted),
        _ => None,
    }
}

pub(super) fn reported(response: &Value) -> Option<ProviderFailure> {
    if !response["incomplete_details"].is_null() || !response["output"].is_array() {
        return None;
    }
    let error = response["error"].as_object()?;
    let code = error.get("code")?.as_str()?;
    if code.trim().is_empty() || !error.get("message")?.is_string() {
        return None;
    }
    Some(match code {
        "context_length_exceeded" => ProviderFailure::ContextCapacityExceeded,
        _ if names_quota_exhaustion(error) => ProviderFailure::QuotaExhausted,
        "rate_limit_exceeded" | "rate_limited" | "rate_limit_error" => ProviderFailure::RateLimited,
        _ => ProviderFailure::ProviderError,
    })
}

#[cfg(test)]
mod tests;
