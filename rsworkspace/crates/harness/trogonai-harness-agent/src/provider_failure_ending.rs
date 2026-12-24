//! Where a turn ends because the provider itself failed the answer.

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion};

use crate::checkpoint::RecoveryRoute;
use crate::finalization::{PromptFinishTrace, PromptOutcome};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::ProviderFailure;
use crate::runtime_deps::{RouteRecoveryAdvisor, RouteRecoveryDecision, RouteRecoveryRequest, RouteRecoverySink};
use crate::telemetry::{trace_provider_completion_failed, trace_route_recovery_decision};

/// Everything ending a turn on the provider's own failure needs.
pub struct ProviderFailureSeams<'a, 'trace> {
    /// Where the failure is written down.
    pub tracer: &'a Tracer,
    /// The trace context it is written under.
    pub context: TraceContext,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Whoever decides routes, when there is anybody to ask.
    pub advisor: Option<&'a dyn RouteRecoveryAdvisor>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
}

/// The route the failed answer came back on.
pub struct FailedRoute<'a> {
    /// The model the person chose.
    pub selected_model: &'a ModelId,
    /// The route the request actually took.
    pub route: &'a RecoveryRoute,
    /// How many requests this turn had spent by then.
    pub attempts: usize,
    /// The answer the provider failed.
    pub completion: &'a ProviderCompletion,
}

/// How a turn the provider failed is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProviderFailureEndError {
    /// The provider failed the answer and the runtime has nothing else to try.
    #[error("the provider failed the answer")]
    ModelFailed,
    /// Whoever decides routes said to stop rather than try another one.
    #[error("the route this turn was on was given up on")]
    RouteAbandoned,
}

/// Former name of [`ProviderFailureEndError`].
pub type ProviderFailureEnd = ProviderFailureEndError;

/// Ends the turn on a failure the provider reported about itself.
///
/// The person is shown the one line first, because a turn that is over should
/// not leave them reading a line about a retry that is not coming.
///
/// Only a refused response is put to whoever decides routes: a provider that broke will break
/// the same way on the same route, which is why the reason reported is the one that reaches
/// this at all rather than a field read back off the answer. Both are settled once, before
/// anything is shown.
pub async fn end_on_provider_failure(
    seams: ProviderFailureSeams<'_, '_>,
    failure: &ProviderFailure,
    route: FailedRoute<'_>,
) -> ProviderFailureEndError {
    trace_provider_completion_failed(seams.tracer, seams.context, route.completion);
    seams.recovery_line.show(seams.statuses, failure.line().clone()).await;

    if failure.consults_route_recovery()
        && let Some(advisor) = seams.advisor
    {
        let mut request = RouteRecoveryRequest::new(
            route.selected_model.clone(),
            route.route.model.clone(),
            route.route.fast_mode,
            false,
            FinishReason::ContentFilter,
            route.attempts,
        );
        request.provider_failure_detail = route.completion.provider_failure_detail.clone();
        let decision = advisor.advise(request).await;
        trace_route_recovery_decision(seams.tracer, seams.context, decision, false);
        if matches!(
            decision,
            RouteRecoveryDecision::SwitchModel | RouteRecoveryDecision::Cancel
        ) {
            seams.finish_trace.finish(PromptOutcome::RouteRecoveryStopped);
            return ProviderFailureEndError::RouteAbandoned;
        }
    }

    seams.finish_trace.finish(failure.outcome());
    ProviderFailureEndError::ModelFailed
}

#[cfg(test)]
mod tests;
