//! What an attempt leaves the turn holding once its stream is over.

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_types::{Disposition, ModelFailureDiagnostic, ModelRecoveryRequiredAction};

use crate::checkpoint::{
    RecoveryAttempts, RecoveryDecision, RecoveryRoute, StreamProgress, effective_recovery_tool_evidence,
};
use crate::credential_renewal::{RenewedCredential, RunningCredential, renew_running_credential};
use crate::loop_state::TurnRecoveryPlan;
use crate::recovery::{Strategy, ToolEvidence};
use crate::runtime_deps::GatewayCredentialRefresher;
use crate::turn_pause::PausedTurn;
use trogonai_harness_auth::CredentialRefreshMode;
use trogonai_harness_types::ProviderCompletion;

use crate::constants::{AGENT_TRACE_SCOPE, UNEXPECTED_TOOL_CALL};

/// Where an attempt stood when its stream ended.
pub struct SettledStream<'a> {
    /// What the provider answered, when it answered at all.
    pub answer: Option<&'a ProviderCompletion>,
    /// How far the stream got.
    pub progress: StreamProgress,
    /// The route the request went out on.
    pub route: RecoveryRoute,
    /// Everything the turn had said by then.
    pub assistant_source: String,
}

/// Where the turn stands, written down so it can be taken up again.
///
/// The budget is the one the attempt just settled: an attempt that has ended
/// has been spent, whatever it ended as.
#[must_use]
pub fn settled_checkpoint(plan: &TurnRecoveryPlan, settled: SettledStream<'_>) -> RecoveryDecision {
    RecoveryDecision {
        cause: plan.cause,
        strategy: plan.strategy,
        tool_state: effective_recovery_tool_evidence(plan.tool_evidence, settled.answer, settled.progress),
        assistant_source: settled.assistant_source,
        route: settled.route,
        attempts: RecoveryAttempts::new(plan.attempt_limit, plan.attempt + 1),
    }
}

/// Whether the provider's own tool work still has to be written down.
///
/// A turn that ended mid-answer or on the provider's own failure may be holding
/// results the provider produced and the transcript never saw. Anything else
/// either has no such results or is going on to run its calls itself.
#[must_use]
pub const fn materializes_provider_tools(disposition: Disposition) -> bool {
    matches!(disposition, Disposition::Interrupted | Disposition::ProviderFailure)
}

/// The pause a turn takes when the attempt sent to account for a tool asked for
/// another one.
///
/// An attempt that goes out to find out what a call did is sent with no tools
/// offered. One that comes back asking for a call anyway has not been reconciled
/// and cannot be: nothing here can say whether the call it is asking about ran,
/// so the turn stops and a person looks.
///
/// Answers with nothing whenever the attempt was not that attempt, or was and
/// came back without asking for anything.
#[must_use]
pub fn uncertain_tool_pause(
    plan: &TurnRecoveryPlan,
    settled: SettledStream<'_>,
    tracer: &Tracer,
    context: TraceContext,
) -> Option<PausedTurn> {
    if plan.strategy != Some(Strategy::ReconcileTool) {
        return None;
    }
    let answer = settled.answer?;
    if answer.tool_calls.is_empty() && !settled.progress.saw_tool_start {
        return None;
    }
    let tool_call_count = answer.tool_calls.len();
    trace_event!(
        tracer,
        AGENT_TRACE_SCOPE,
        "uncertain_provider_tool_rejected",
        context,
        "tool_call_count={tool_call_count} tool_choice=none"
    );
    Some(PausedTurn {
        cause: plan.cause,
        tool_state: ToolEvidence::Uncertain,
        assistant_source: settled.assistant_source,
        route: settled.route,
        attempts: RecoveryAttempts::new(plan.attempt_limit, plan.attempt + 1),
        required_action: ModelRecoveryRequiredAction::InspectUncertainTool,
        diagnostic: Some(ModelFailureDiagnostic::new(UNEXPECTED_TOOL_CALL)),
    })
}

/// What the assistant had written by the time the attempt settled.
///
/// Whatever reached the stream is the answer, because that is what a person has
/// already read. A provider that sent its whole answer in one piece streamed
/// nothing, and its text arrives only on the answer itself, which is what the
/// fallback is for. An attempt that produced neither wrote nothing.
#[must_use]
pub fn assistant_so_far<'a>(streamed: &'a str, answer: Option<&'a ProviderCompletion>) -> &'a str {
    if !streamed.is_empty() {
        return streamed;
    }
    answer.and_then(|answer| answer.content.as_deref()).unwrap_or_default()
}

/// Renews the credential a refused attempt went out with, and carries the turn
/// into the attempt that follows.
///
/// A credential is renewed once a turn. A second refusal after a renewal is the
/// provider saying no to the credential the runtime just fetched, and fetching it again
/// would ask the same question twice. A turn with no request left to spend does
/// not renew either, because there would be nothing to spend the new credential
/// on.
///
/// Answers with nothing when the turn keeps going on the credential it has,
/// which leaves the refusal to be settled as any other.
pub async fn renew_after_refusal(
    plan: &mut TurnRecoveryPlan,
    refresher: Option<&dyn GatewayCredentialRefresher>,
    running: RunningCredential<'_>,
    already_renewed: bool,
    tracer: &Tracer,
    context: TraceContext,
) -> Option<RenewedCredential> {
    if already_renewed || plan.attempt + 1 >= plan.attempt_limit {
        return None;
    }
    let renewed = renew_running_credential(refresher, running, CredentialRefreshMode::Force, tracer, context).await?;
    plan.renewing();
    Some(renewed)
}

#[cfg(test)]
mod tests;
