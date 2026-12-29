//! How a failed provider stream is classified, by HTTP status or by the code
//! the provider names.

use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{ProviderError, refuses_for_quota};
use trogonai_harness_types::HttpStatus;

use crate::retry::is_retryable_status;

const MISSING_MODEL: &str = "model_not_found";
const REQUEST_TOO_LARGE: &str = "request_too_large";

/// How a non-success HTTP status is classified for a direct Responses turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFailureKind {
    /// The provider rejected the request shape.
    InvalidRequest,
    /// Credentials were missing or rejected.
    Unauthorized,
    /// The caller is not allowed to use this route.
    Forbidden,
    /// The request body exceeded a provider limit.
    RequestTooLarge,
    /// The provider asked for a slower rate.
    RateLimited,
    /// The account is out of credit or over a spend cap, which no wait clears.
    QuotaExhausted,
    /// The provider failed on its side.
    ServerError,
    /// An upstream the provider depends on failed.
    BadGateway,
    /// The provider is temporarily unavailable.
    Unavailable,
    /// The provider stopped waiting for an upstream answer.
    GatewayTimeout,
    /// Any other provider-specific refusal.
    ProviderError,
}

/// The failure a provider names with a code string instead of a status, when it
/// is one of the few names whose meaning is unambiguous.
///
/// Every `Some` is a failure that may pass if the request is sent again:
///
/// - `rate_limit_exceeded`, `rate_limited`, `rate_limit_error` →
///   [`StreamFailureKind::RateLimited`]
/// - `server_error` → [`StreamFailureKind::ServerError`]
/// - `upstream_error` → [`StreamFailureKind::BadGateway`]
/// - `capacity_exceeded`, `model_backend_error`, `model_backend_unavailable`,
///   `overloaded`, `overloaded_error`, `service_unavailable` →
///   [`StreamFailureKind::Unavailable`]
///
/// `None` means the code is not one of these. Callers treat it as a problem with
/// the request itself (for example `invalid_prompt`), so it is not retried.
#[must_use]
pub(crate) fn named_failure_kind(code: &str) -> Option<StreamFailureKind> {
    match code {
        "rate_limit_exceeded" | "rate_limited" | "rate_limit_error" => Some(StreamFailureKind::RateLimited),
        "server_error" => Some(StreamFailureKind::ServerError),
        "upstream_error" => Some(StreamFailureKind::BadGateway),
        "capacity_exceeded"
        | "model_backend_error"
        | "model_backend_unavailable"
        | "overloaded"
        | "overloaded_error"
        | "service_unavailable" => Some(StreamFailureKind::Unavailable),
        _ => None,
    }
}

/// Maps one HTTP status to the failure kind a stream reports.
#[must_use]
pub const fn failure_kind(status: HttpStatus) -> StreamFailureKind {
    match status.code() {
        // An unknown model or route and an unprocessable request fail the same
        // way when sent again, and the catch-all below is retried as a 502.
        400 | 404 | 422 => StreamFailureKind::InvalidRequest,
        401 => StreamFailureKind::Unauthorized,
        403 => StreamFailureKind::Forbidden,
        413 => StreamFailureKind::RequestTooLarge,
        429 => StreamFailureKind::RateLimited,
        500 => StreamFailureKind::ServerError,
        502 => StreamFailureKind::BadGateway,
        503 => StreamFailureKind::Unavailable,
        504 => StreamFailureKind::GatewayTimeout,
        _ => StreamFailureKind::ProviderError,
    }
}

/// Maps a refused request to the failure kind a stream reports, reading the
/// body where the status alone would mislead: a gateway that does not know the
/// model id can answer `502` with code `model_not_found`, and sending the same
/// request again cannot pass. A `429` whose body names a spend cap or an empty
/// balance is quota, not pacing, so it never slows the requests after it.
#[must_use]
pub(crate) fn refusal_kind(status: HttpStatus, body: &str) -> StreamFailureKind {
    if status.denies_access() {
        return failure_kind(status);
    }
    if refuses_for_quota(status.code(), body) {
        return StreamFailureKind::QuotaExhausted;
    }
    if serde_json::from_str::<Value>(body)
        .ok()
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|root| body_names(root, MISSING_MODEL))
    {
        return StreamFailureKind::InvalidRequest;
    }
    failure_kind(status)
}

/// Whether a refusal says the requested model does not exist.
///
/// Reads the provider's own JSON body and the diagnostic [`crate::error_message`]
/// renders from it, so a refusal keeps this meaning after it crossed a host.
#[must_use]
pub fn names_missing_model(detail: &str) -> bool {
    names_code(detail, MISSING_MODEL)
}

/// Whether a refusal carries the structured code for a request too large to send.
#[must_use]
pub fn names_oversized_request(detail: &str) -> bool {
    names_code(detail, REQUEST_TOO_LARGE)
}

/// Keeps a `413` readable as one once it travels as a bad request.
pub(crate) fn oversized_request_detail(detail: String) -> String {
    let rendered = detail
        .strip_prefix("API request failed · ")
        .unwrap_or(&detail)
        .strip_prefix("HTTP 413")
        .is_some_and(|after| after.is_empty() || after.starts_with(": ") || after.starts_with(" · "));
    if rendered || names_oversized_request(&detail) {
        detail
    } else {
        crate::error_message(HttpStatus::new(413), &detail)
    }
}

/// Turns a retryable upstream refusal that names a missing model into the
/// bad request it is, so nothing spends another attempt on it.
#[must_use]
pub fn settle_missing_model(error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Upstream { status, message }
            if is_retryable_status(HttpStatus::new(status)) && names_missing_model(&message) =>
        {
            ProviderError::BadRequest(message)
        }
        error => error,
    }
}

fn names_code(detail: &str, code: &str) -> bool {
    if let Ok(Value::Object(root)) = serde_json::from_str::<Value>(detail) {
        return body_names(&root, code);
    }
    let rendered = detail
        .strip_prefix("API request failed · ")
        .or_else(|| detail.strip_prefix("API access denied · "))
        .unwrap_or(detail);
    let Some(rest) = rendered.strip_prefix("HTTP ") else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let rest = &rest[digits..];
    if let Some(body) = rest.strip_prefix(": ") {
        return serde_json::from_str::<Value>(body)
            .ok()
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|root| body_names(root, code));
    }
    rest.strip_prefix(" [")
        .and_then(|rest| rest.split_once(']'))
        .is_some_and(|(name, _)| name == code)
}

/// Only a structured provider field may appear beside the status, before any free text.
pub(crate) fn recovery_code(root: &Map<String, Value>) -> Option<&'static str> {
    [MISSING_MODEL, REQUEST_TOO_LARGE]
        .into_iter()
        .find(|code| body_names(root, code))
}

fn body_names(root: &Map<String, Value>, code: &str) -> bool {
    let names = |object: &Map<String, Value>| {
        ["code", "type"]
            .iter()
            .any(|field| object.get(*field).and_then(Value::as_str) == Some(code))
    };
    root.get("code").and_then(Value::as_str) == Some(code)
        || ["error", "providerError"].iter().any(|key| {
            root.get(*key)
                .and_then(Value::as_object)
                .is_some_and(|error| names(error) || error.get("error").and_then(Value::as_object).is_some_and(names))
        })
}

#[cfg(test)]
mod tests;
