//! Full-detail route recovery records for the ctrl+o transcript.

use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_types::recovery::{
    ModelRecoveryCause, RouteRecoveryKind, RouteRecoveryStatus, RouteRecoveryStatusTone,
};

/// Maps recovery footer tone to the notice tone a full-detail record uses.
#[must_use]
pub fn route_recovery_notice_tone(status: &RouteRecoveryStatus) -> NoticeTone {
    match status.tone() {
        RouteRecoveryStatusTone::Warning => NoticeTone::Warning,
        RouteRecoveryStatusTone::Success => NoticeTone::Success,
        RouteRecoveryStatusTone::Danger => NoticeTone::Error,
    }
}

/// Pure formatter for the recovery record body.
#[must_use]
pub fn write_route_recovery_body(status: &RouteRecoveryStatus) -> String {
    let mut body = status.label();
    body.push_str("\nkind: ");
    body.push_str(route_recovery_kind_tag(&status.kind));
    match &status.kind {
        RouteRecoveryKind::AutoRetry(progress) => {
            body.push_str(" · cause: ");
            body.push_str(model_recovery_cause_tag(progress.cause));
            body.push_str(&format!(" · attempt: {}", progress.attempt));
            if progress.delay.as_secs() > 0 {
                body.push_str(&format!(" · retry delay: {}s", progress.delay.as_secs()));
            }
            if let Some(diagnostic) = &progress.diagnostic {
                body.push_str(" · diagnostic: ");
                body.push_str(diagnostic.as_str());
            }
        }
        RouteRecoveryKind::AutoRecovered { attempt } => {
            body.push_str(&format!(" · attempt: {attempt}"));
        }
        RouteRecoveryKind::TerminalProviderError(paused) => {
            body.push_str(" · cause: ");
            body.push_str(model_recovery_cause_tag(paused.cause));
            body.push_str(&format!(" · attempt: {}", paused.attempt));
            if let Some(diagnostic) = &paused.diagnostic {
                body.push_str(" · diagnostic: ");
                body.push_str(diagnostic.as_str());
            }
        }
        RouteRecoveryKind::ManualRetryWithoutFast { diagnostic }
        | RouteRecoveryKind::Unsafe { diagnostic, .. }
        | RouteRecoveryKind::ContentFilter { diagnostic } => {
            if let Some(diagnostic) = diagnostic {
                body.push_str(" · diagnostic: ");
                body.push_str(diagnostic.as_str());
            }
        }
        RouteRecoveryKind::ManualRecoveredWithoutFast => {}
    }
    body
}

fn model_recovery_cause_tag(cause: ModelRecoveryCause) -> &'static str {
    match cause {
        ModelRecoveryCause::NetworkInterrupted => "network_interrupted",
        ModelRecoveryCause::ConnectivityLost => "connectivity_lost",
        ModelRecoveryCause::ResponseInterrupted => "response_interrupted",
        ModelRecoveryCause::ResponseMalformed => "response_malformed",
        ModelRecoveryCause::ProviderStreamTimeout => "provider_stream_timeout",
        ModelRecoveryCause::ProviderUnavailable => "provider_unavailable",
        ModelRecoveryCause::RateLimited => "rate_limited",
        ModelRecoveryCause::SystemResumed => "system_resumed",
        ModelRecoveryCause::Authentication => "authentication",
        ModelRecoveryCause::RequestLimitReached => "request_limit_reached",
        ModelRecoveryCause::CompactionPrepared => "compaction_prepared",
    }
}

fn route_recovery_kind_tag(kind: &RouteRecoveryKind) -> &'static str {
    match kind {
        RouteRecoveryKind::AutoRetry(_) => "auto_retry",
        RouteRecoveryKind::AutoRecovered { .. } => "auto_recovered",
        RouteRecoveryKind::ManualRetryWithoutFast { .. } => "manual_retry_without_fast",
        RouteRecoveryKind::ManualRecoveredWithoutFast => "manual_recovered_without_fast",
        RouteRecoveryKind::TerminalProviderError(_) => "terminal_provider_error",
        RouteRecoveryKind::Unsafe { .. } => "unsafe",
        RouteRecoveryKind::ContentFilter { .. } => "content_filter",
    }
}

/// Builds the full-only recovery notice for one admitted status transition.
#[must_use]
pub fn route_recovery_full_detail_notice(status: &RouteRecoveryStatus) -> SemanticNotice {
    SemanticNotice::new(
        "recovery",
        route_recovery_notice_tone(status),
        write_route_recovery_body(status),
    )
    .only_in_full()
}

#[cfg(test)]
mod tests;
