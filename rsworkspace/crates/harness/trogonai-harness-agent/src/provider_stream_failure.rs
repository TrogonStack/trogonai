//! How a provider stream failure is classified for retry and compaction.

use trogonai_harness_gateway::retry::{names_missing_model, names_oversized_request};
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_types::HttpStatus;

/// How a provider stream failure is classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderStreamFailureKind {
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
    /// The account needs quota or billing intervention.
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

/// Whether the runtime may spend another provider request on this kind of failure.
#[must_use]
pub const fn is_retryable_model_failure(kind: ProviderStreamFailureKind) -> bool {
    matches!(
        kind,
        ProviderStreamFailureKind::RateLimited
            | ProviderStreamFailureKind::ServerError
            | ProviderStreamFailureKind::BadGateway
            | ProviderStreamFailureKind::Unavailable
            | ProviderStreamFailureKind::GatewayTimeout
    )
}

/// The HTTP status a stream failure kind reports to surfaces and traces.
#[must_use]
pub const fn failure_http_status(kind: ProviderStreamFailureKind) -> HttpStatus {
    match kind {
        ProviderStreamFailureKind::InvalidRequest => HttpStatus::new(400),
        ProviderStreamFailureKind::Unauthorized => HttpStatus::new(401),
        ProviderStreamFailureKind::Forbidden => HttpStatus::new(403),
        ProviderStreamFailureKind::RequestTooLarge => HttpStatus::new(413),
        ProviderStreamFailureKind::RateLimited | ProviderStreamFailureKind::QuotaExhausted => HttpStatus::new(429),
        ProviderStreamFailureKind::ServerError => HttpStatus::new(500),
        ProviderStreamFailureKind::BadGateway => HttpStatus::new(502),
        ProviderStreamFailureKind::Unavailable => HttpStatus::new(503),
        ProviderStreamFailureKind::GatewayTimeout => HttpStatus::new(504),
        ProviderStreamFailureKind::ProviderError => HttpStatus::new(502),
    }
}

/// Where a turn is in its one-shot context-overflow recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextOverflowRecoveryState {
    /// Compaction has not been tried for this overflow yet.
    Ready,
    /// A compaction is in flight.
    Pending,
    /// The one allowed compaction has already been spent.
    Used,
}

use crate::constants::CONTEXT_OVERFLOW_NEEDLES;

/// Whether a provider failure is the context window rather than some other refusal.
#[must_use]
pub fn is_context_overflow_failure(kind: ProviderStreamFailureKind, detail: Option<&str>) -> bool {
    if kind == ProviderStreamFailureKind::RequestTooLarge {
        return true;
    }
    if kind != ProviderStreamFailureKind::InvalidRequest {
        return false;
    }
    let Some(detail) = detail else {
        return false;
    };
    if names_missing_model(detail) {
        return false;
    }
    if is_oversized_request(detail) {
        return true;
    }
    CONTEXT_OVERFLOW_NEEDLES
        .iter()
        .any(|needle| contains_ignore_case(detail, needle))
}

/// Whether a bad request is how a configured or direct provider reports a `413`.
pub(crate) fn is_oversized_request(detail: &str) -> bool {
    if names_missing_model(detail) {
        return false;
    }
    names_oversized_request(detail)
        || detail
            .strip_prefix("API request failed · ")
            .unwrap_or(detail)
            .strip_prefix("HTTP 413")
            .is_some_and(|after| after.is_empty() || after.starts_with(": ") || after.starts_with(" · "))
}

/// Whether an overflow should trigger the typed compaction recovery path.
#[must_use]
pub fn should_recover_context_overflow(
    kind: ProviderStreamFailureKind,
    detail: Option<&str>,
    has_compactable_context: bool,
    replay_safe: bool,
    recovery_available: bool,
    cancelled: bool,
) -> bool {
    !cancelled
        && recovery_available
        && has_compactable_context
        && replay_safe
        && is_context_overflow_failure(kind, detail)
}

#[cfg(test)]
mod tests;
