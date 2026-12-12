//! How a failed provider stream is classified, by HTTP status or by the code
//! the provider names.

use trogonai_harness_contracts::provider::refuses_for_quota;
use trogonai_harness_types::HttpStatus;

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
        400 => StreamFailureKind::InvalidRequest,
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
    if refuses_for_quota(status.code(), body) {
        return StreamFailureKind::QuotaExhausted;
    }
    let names_missing_model = serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| {
        value.get("error").is_some_and(|error| {
            ["code", "type"]
                .iter()
                .any(|field| error.get(field).and_then(serde_json::Value::as_str) == Some("model_not_found"))
        })
    });
    if names_missing_model {
        return StreamFailureKind::InvalidRequest;
    }
    failure_kind(status)
}

#[cfg(test)]
mod tests;
