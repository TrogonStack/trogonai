//! Full-detail network call records for the ctrl+o transcript.

use trogonai_harness_contracts::ProviderError;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_types::tokens::ProviderUsage;
use trogonai_harness_types::{FinishReason, ProviderCompletion, ProviderId, UnixMillis};

use crate::gateway_step::{AttemptFailureError, SettledTurn};
use crate::provider_stream_failure::ProviderStreamFailureKind;

pub use crate::runtime_deps::FullDetailRecordPublisher;

/// Pure formatter for the full-only network record body.
#[must_use]
pub fn write_network_record_body(
    provider: &str,
    model: &str,
    elapsed_ms: u64,
    outcome: NetworkStreamOutcome<'_>,
) -> String {
    let mut body = format!("provider: {provider} · model: {model} · {elapsed_ms}ms\n");
    match outcome {
        NetworkStreamOutcome::Completed(completion) => {
            body.push_str("finish: ");
            body.push_str(match completion.finish_reason {
                Some(FinishReason::Stop) => "stop",
                Some(FinishReason::Length) => "length",
                Some(FinishReason::ToolCalls) => "tool_calls",
                Some(FinishReason::ContentFilter) => "content_filter",
                Some(FinishReason::ProviderError) | Some(FinishReason::Other) => "error",
                None => "unknown",
            });
            if let Some(generation_id) = &completion.generation_id {
                body.push_str(" · generation: ");
                body.push_str(generation_id.as_str());
            }
            if let Some(served_by) = &completion.served_provider {
                body.push_str(" · served-by: ");
                body.push_str(served_by.as_str());
            }
            write_usage_tokens(&mut body, completion.usage);
        }
        NetworkStreamOutcome::Failed {
            kind,
            retry_after_seconds,
        } => {
            body.push_str("failed: ");
            body.push_str(kind.label());
            if let Some(seconds) = retry_after_seconds {
                body.push_str(&format!(" · retry after: {seconds}s"));
            }
        }
    }
    body
}

/// Appends the token-usage line when the completion reports any token counts.
fn write_usage_tokens(body: &mut String, usage: ProviderUsage) {
    let fields = [
        ("in", usage.input_tokens),
        ("out", usage.output_tokens),
        ("cache-read", usage.cache_read_tokens),
        ("cache-write", usage.cache_write_tokens),
        ("reasoning", usage.reasoning_tokens),
    ];
    let mut wrote_any = false;
    for (label, count) in fields {
        let Some(count) = count else {
            continue;
        };
        if wrote_any {
            body.push_str(" · ");
        } else {
            body.push('\n');
            body.push_str("tokens: ");
            wrote_any = true;
        }
        body.push_str(&count.to_string());
        body.push(' ');
        body.push_str(label);
    }
}

/// Settled provider outcome rendered into a network record.
#[derive(Debug, Clone, Copy)]
pub enum NetworkStreamOutcome<'a> {
    /// The gateway returned a completion payload.
    Completed(&'a ProviderCompletion),
    /// The gateway refused or failed before a completion arrived.
    Failed {
        /// Machine-readable failure kind.
        kind: ProviderStreamFailureKind,
        /// Retry delay the provider named, when it did.
        retry_after_seconds: Option<u64>,
    },
}

impl ProviderStreamFailureKind {
    const fn label(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::RequestTooLarge => "request_too_large",
            Self::RateLimited => "rate_limited",
            Self::QuotaExhausted => "quota_exhausted",
            Self::ServerError => "server_error",
            Self::BadGateway => "bad_gateway",
            Self::Unavailable => "unavailable",
            Self::GatewayTimeout => "gateway_timeout",
            Self::ProviderError => "provider_error",
        }
    }
}

/// Maps a provider error to the failure kind the network record shows.
#[must_use]
pub fn failure_kind_from_provider_error(error: &ProviderError) -> ProviderStreamFailureKind {
    match error {
        ProviderError::QuotaExhausted => ProviderStreamFailureKind::QuotaExhausted,
        ProviderError::BadRequest(_) => ProviderStreamFailureKind::InvalidRequest,
        ProviderError::Unauthorized(_) => ProviderStreamFailureKind::Unauthorized,
        ProviderError::RateLimited { .. } => ProviderStreamFailureKind::RateLimited,
        ProviderError::Upstream { status, .. } => match *status {
            400 => ProviderStreamFailureKind::InvalidRequest,
            401 => ProviderStreamFailureKind::Unauthorized,
            403 => ProviderStreamFailureKind::Forbidden,
            413 => ProviderStreamFailureKind::RequestTooLarge,
            429 => ProviderStreamFailureKind::RateLimited,
            500 => ProviderStreamFailureKind::ServerError,
            502 => ProviderStreamFailureKind::BadGateway,
            503 => ProviderStreamFailureKind::Unavailable,
            504 => ProviderStreamFailureKind::GatewayTimeout,
            _ => ProviderStreamFailureKind::ProviderError,
        },
        ProviderError::Transport { .. }
        | ProviderError::OutcomeUnknown(_)
        | ProviderError::Malformed(_)
        | ProviderError::Cancelled => ProviderStreamFailureKind::ProviderError,
    }
}

/// Publishes one full-detail record for a settled provider request.
pub async fn push_network_record(
    publisher: Option<&dyn FullDetailRecordPublisher>,
    provider: ProviderId,
    model: &str,
    started_ms: UnixMillis,
    outcome: NetworkStreamOutcome<'_>,
    now: UnixMillis,
) {
    let Some(publisher) = publisher else {
        return;
    };
    let elapsed_ms = now.since(started_ms).map_or(0, |duration| duration.as_millis() as u64);
    let body = write_network_record_body(provider.label(), model, elapsed_ms, outcome);
    let tone = match outcome {
        NetworkStreamOutcome::Completed(_) => NoticeTone::Neutral,
        NetworkStreamOutcome::Failed { .. } => NoticeTone::Warning,
    };
    publisher
        .push_full_detail_record(SemanticNotice::new("network", tone, body).only_in_full())
        .await;
}

/// Builds the outcome enum from one settled gateway attempt.
#[must_use]
pub fn network_outcome_from_settled(settled: &SettledTurn) -> NetworkStreamOutcome<'_> {
    NetworkStreamOutcome::Completed(&settled.completion)
}

/// Builds the outcome enum from one failed gateway attempt.
#[must_use]
pub fn network_outcome_from_failure(failure: &AttemptFailureError) -> Option<NetworkStreamOutcome<'static>> {
    let AttemptFailureError::Provider { error, .. } = failure else {
        return None;
    };
    let retry_after_seconds = match error {
        ProviderError::RateLimited { retry_after } => retry_after.map(|duration| duration.as_secs()),
        _ => None,
    };
    Some(NetworkStreamOutcome::Failed {
        kind: failure_kind_from_provider_error(error),
        retry_after_seconds,
    })
}

#[cfg(test)]
mod tests;
