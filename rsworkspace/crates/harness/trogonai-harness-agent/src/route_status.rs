//! The lines a turn shows in place of the stream while its route is failing.
//!
//! Each of these builds one [`RouteRecoveryStatus`]. Pushing it is the caller's,
//! which is what lets the shape of every status line be pinned by a test that
//! needs no runtime.

use trogonai_harness_types::{
    Attempt, FinishReason, ModelFailureDiagnostic, ModelRecoveryAction, ModelRecoveryCause,
    ModelRecoveryRequiredAction, PausedRecovery, ProviderCompletion, RetryProgress, RouteRecoveryKind,
    RouteRecoveryStatus, RouteRecoveryUnsafeReason,
};

use crate::checkpoint::{StreamProgress, checkpoint_action, provider_failure_replay_safe};
use crate::failure_diagnostic::provider_completion_diagnostic;
use crate::finalization::PromptOutcome;
use crate::recovery::{Decision, FailureCause, Strategy};

use crate::constants::UNNAMED_PAUSED_CAUSE;

/// The runtime is trying again on its own.
#[must_use]
pub fn auto_retry(
    attempt: Attempt,
    cause: FailureCause,
    decision: Decision,
    diagnostic: Option<ModelFailureDiagnostic>,
) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt,
        cause: cause.into(),
        action: retry_action(decision.strategy),
        delay: decision.delay,
        deadline: None,
        diagnostic,
    }))
}

/// The runtime tried again on its own and the turn came back.
#[must_use]
pub fn auto_recovered(attempt: Attempt) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered { attempt })
}

/// The provider failed in a way the runtime is not going to try its way out of.
///
/// A refused response is its own line, because there is nothing to retry and
/// the person is the one who has to change something.
#[must_use]
pub fn terminal_provider_failure(
    attempt: Attempt,
    completion: &ProviderCompletion,
    diagnostic: Option<ModelFailureDiagnostic>,
) -> Option<RouteRecoveryStatus> {
    let finish_reason = completion.finish_reason?;
    if finish_reason == FinishReason::ContentFilter {
        return Some(RouteRecoveryStatus::requiring(
            RouteRecoveryKind::ContentFilter { diagnostic },
            ModelRecoveryRequiredAction::ChangeRequest,
        ));
    }
    Some(terminal_route_failure(attempt, UNNAMED_PAUSED_CAUSE, diagnostic))
}

/// Whether a recovery line is standing in for the stream right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryLine {
    /// One is showing, so whatever happens next has to be shown in its place.
    Showing,
    /// None is, and the turn reports its own ending the ordinary way.
    Absent,
}

/// The last failure of a turn the person watched the runtime retry.
///
/// Taking a line back once the retrying stops is that same guard with nothing left to build, so
/// the caller holding the line clears it.
#[must_use]
pub fn terminal_auto_retry(
    line: RecoveryLine,
    attempt: Attempt,
    diagnostic: ModelFailureDiagnostic,
) -> Option<RouteRecoveryStatus> {
    if line == RecoveryLine::Absent {
        return None;
    }
    Some(terminal_route_failure(attempt, UNNAMED_PAUSED_CAUSE, Some(diagnostic)))
}

/// The plain line for a route that failed and is not being tried again.
fn terminal_route_failure(
    attempt: Attempt,
    cause: ModelRecoveryCause,
    diagnostic: Option<ModelFailureDiagnostic>,
) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::TerminalProviderError(PausedRecovery {
        attempt,
        cause,
        action: None,
        diagnostic,
    }))
}

/// Why the runtime gave up on a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalEnding {
    /// Asking again could not help, or was not safe.
    GaveUp,
    /// Asking again was tried as often as this cause allows.
    Exhausted(FailureCause),
    /// Recovery stopped making progress on this cause.
    Stalled(FailureCause),
}

/// What a failed attempt leaves a person looking at, once the runtime has given up on it.
#[derive(Debug, Clone)]
pub struct TerminalFailure {
    /// Why the runtime gave up.
    pub ending: TerminalEnding,
    /// Whether the transport said what happened to the request.
    pub transport_diagnosed: bool,
    /// Whether asking again would repeat nothing that already happened.
    pub replay_safe: bool,
    /// How far the answer got before the failure.
    pub progress: StreamProgress,
    /// The attempt that failed, and how many the turn was allowed.
    pub attempt: Attempt,
    /// The provider's own words, when it had any.
    pub diagnostic: Option<ModelFailureDiagnostic>,
}

/// The line a turn shows once an attempt failed and the runtime will not ask again.
///
/// It is an absent line here.
///
/// A failure the transport could not diagnose shows nothing on the turn's first
/// attempt unless it carries a diagnostic. Nothing was retried, so there is no
/// retrying to report the end of, but the diagnostic (a provider's in-stream
/// `error` the gateway could not classify, say) is the only account of why the
/// turn stopped, and dropping it leaves a run that ended for no stated reason.
/// Past that the question is whether asking again would have repeated something
/// a person has already seen, and if it would, they are told which half of the
/// turn is the reason the runtime stopped instead.
#[must_use]
pub fn terminal_failure_line(failure: &TerminalFailure) -> Option<RouteRecoveryStatus> {
    if let TerminalEnding::Stalled(cause) = failure.ending {
        return Some(RouteRecoveryStatus::requiring(
            RouteRecoveryKind::TerminalProviderError(PausedRecovery {
                attempt: failure.attempt,
                cause: cause.into(),
                action: None,
                diagnostic: failure.diagnostic.clone(),
            }),
            ModelRecoveryRequiredAction::SurfaceStall,
        ));
    }
    if let TerminalEnding::Exhausted(cause) = failure.ending {
        return Some(terminal_route_failure(
            failure.attempt,
            cause.into(),
            failure.diagnostic.clone(),
        ));
    }
    if !failure.transport_diagnosed {
        return (failure.attempt.number() > 1 || failure.diagnostic.is_some())
            .then(|| terminal_route_failure(failure.attempt, UNNAMED_PAUSED_CAUSE, failure.diagnostic.clone()));
    }
    let nothing_to_repeat = failure.progress.text_bytes == 0 && !failure.progress.saw_provider_tool_start;
    if failure.replay_safe || (nothing_to_repeat && !failure.attempt.has_attempts_left()) {
        return Some(terminal_route_failure(
            failure.attempt,
            UNNAMED_PAUSED_CAUSE,
            failure.diagnostic.clone(),
        ));
    }
    Some(unsafe_no_retry(
        if failure.progress.saw_tool_start {
            RouteRecoveryUnsafeReason::ToolStart
        } else {
            RouteRecoveryUnsafeReason::AssistantOutput
        },
        failure.diagnostic.clone(),
    ))
}

/// The runtime has stopped retrying and is waiting for the person.
#[must_use]
pub fn recovery_paused(
    attempt: Attempt,
    cause: FailureCause,
    required_action: ModelRecoveryRequiredAction,
    diagnostic: Option<ModelFailureDiagnostic>,
) -> RouteRecoveryStatus {
    RouteRecoveryStatus::requiring(
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt,
            cause: cause.into(),
            action: Some(ModelRecoveryAction::Paused),
            diagnostic: Some(diagnostic.unwrap_or_else(|| default_recovery_diagnostic(cause))),
        }),
        required_action,
    )
}

/// Asking again would repeat something that already happened.
#[must_use]
pub fn unsafe_no_retry(
    reason: RouteRecoveryUnsafeReason,
    diagnostic: Option<ModelFailureDiagnostic>,
) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::Unsafe { reason, diagnostic })
}

/// Which half of the turn had already committed when the failure arrived.
#[must_use]
pub fn unsafe_no_retry_reason(completion: &ProviderCompletion, progress: StreamProgress) -> RouteRecoveryUnsafeReason {
    if progress.saw_tool_start || !completion.tool_calls.is_empty() {
        RouteRecoveryUnsafeReason::ToolStart
    } else {
        RouteRecoveryUnsafeReason::AssistantOutput
    }
}

/// What the runtime says about a failure the provider did not explain.
#[must_use]
pub fn default_recovery_diagnostic(cause: FailureCause) -> ModelFailureDiagnostic {
    ModelFailureDiagnostic::new(default_recovery_diagnostic_text(cause))
}

/// The same stand-in text, for a caller that is writing a line of its own.
#[must_use]
pub fn default_recovery_diagnostic_text(cause: FailureCause) -> &'static str {
    if matches!(cause, FailureCause::ContentFilter) {
        return "content_filter";
    }
    ModelFailureDiagnostic::default_text_for_cause(cause.into())
}

/// What a retry line says the runtime is doing next.
///
/// Stopping is announced by a terminal line rather than this one.
const fn retry_action(strategy: Strategy) -> ModelRecoveryAction {
    match strategy {
        Strategy::Stop => ModelRecoveryAction::RetryingRequest,
        other => checkpoint_action(Some(other)),
    }
}

/// What a provider's own failure knows about the turn it ended.
#[derive(Debug, Clone, Copy)]
pub struct ProviderFailureInput {
    /// How far the answer got before the provider gave up on it.
    pub progress: StreamProgress,
    /// The attempt that failed, and how many the turn was allowed.
    pub attempt: Attempt,
}

/// What a turn shows and records when the provider reported its own failure.
///
/// It is asked once here, and the three answers travel together, because showing a person a
/// content-filter line while telling the trace the provider errored is exactly the sort of
/// disagreement a person cannot debug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    line: RouteRecoveryStatus,
    diagnostic: ModelFailureDiagnostic,
    content_filtered: bool,
    replay_safe: bool,
}

impl ProviderFailure {
    /// What `answer` leaves the turn with, when the provider failed it.
    ///
    /// The diagnostic the recovery pass already settled on is kept when there is
    /// one, so a person is not shown two different accounts of one failure. With
    /// nothing settled, the provider's own words stand, under the finish reason
    /// it gave as the fallback.
    ///
    /// There is no answer here for an answer the provider did not fail.
    #[must_use]
    pub fn of(
        answer: &ProviderCompletion,
        settled: Option<ModelFailureDiagnostic>,
        seen: ProviderFailureInput,
    ) -> Option<Self> {
        let finish_reason = answer.finish_reason?;
        if !matches!(finish_reason, FinishReason::ProviderError | FinishReason::ContentFilter) {
            return None;
        }
        let diagnostic = settled.unwrap_or_else(|| provider_completion_diagnostic(answer, finish_reason.label()));
        let content_filtered = finish_reason == FinishReason::ContentFilter;
        let replay_safe = provider_failure_replay_safe(answer, seen.progress);
        let line = if content_filtered || replay_safe {
            terminal_provider_failure(seen.attempt, answer, Some(diagnostic.clone()))?
        } else {
            unsafe_no_retry(unsafe_no_retry_reason(answer, seen.progress), Some(diagnostic.clone()))
        };
        Some(Self {
            line,
            diagnostic,
            content_filtered,
            replay_safe,
        })
    }

    /// The line a person is left looking at.
    #[must_use]
    pub const fn line(&self) -> &RouteRecoveryStatus {
        &self.line
    }

    /// The provider's own words about what went wrong.
    #[must_use]
    pub const fn diagnostic(&self) -> &ModelFailureDiagnostic {
        &self.diagnostic
    }

    /// Whether the route is worth asking about before the turn ends.
    ///
    /// A provider that refused to write is one a different route may still
    /// answer, so that failure and only that one is put to whoever decides
    /// routes. A provider that broke will break the same way on the same route.
    #[must_use]
    pub const fn consults_route_recovery(&self) -> bool {
        self.content_filtered
    }

    /// Whether asking again would repeat nothing that already happened.
    #[must_use]
    pub const fn replay_safe(&self) -> bool {
        self.replay_safe
    }

    /// What the trace records the turn as having finished as.
    #[must_use]
    pub const fn outcome(&self) -> PromptOutcome {
        if self.content_filtered {
            PromptOutcome::ContentFilter
        } else {
            PromptOutcome::ProviderError
        }
    }
}

#[cfg(test)]
mod tests;
