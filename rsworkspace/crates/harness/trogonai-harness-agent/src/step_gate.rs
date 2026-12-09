//! Putting a step's calls through the lifecycle before any of them runs.

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_types::{Message, StepId, ToolCall, TurnId};

use crate::cancelled_rows::{CancelledCall, cancelled_prepared_calls, finish_cancelled_calls};
use crate::context_contract::{ContextScope, DeliveryState, Registry as ContextRegistry};
use crate::context_gate::{ContextDeferral, DeferralQuestion, candidate_has_applicable_context_delta};
use crate::lifecycle::{
    LifecycleContext, PreToolUseCheckpoint, PreparedToolCall, TurnCancelledError, prepare_tool_call,
};
use crate::loop_state::SettledAttempt;
use crate::parallel_execution::{ParallelAdmission, StepConditions, leading_parallel_group, only_reads};
use crate::runtime_deps::NoticeSink;
use crate::runtime_preparation::batch_targets_fresh;
use crate::tool_batch::OutputPreparation;
use crate::tool_preparation::{Preparation, PreparationConfig, PrepareError, PreparedCalls};
use crate::tool_presentation::{LifecycleDeliveryFailedError, ProvisionalToolStatuses, StatusRowContext};
use crate::vision::VisionRefusal;

/// Everything putting a step's calls through the lifecycle needs.
pub struct StepPreparationSeams<'a, 'turn> {
    /// The handlers a call is offered to before it runs.
    pub lifecycle: &'a LifecycleContext<'a>,
    /// Whether the turn is still running.
    pub cancel: &'a CancelToken,
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// Where those rows go, and what they say.
    pub rows: &'a StatusRowContext<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// The turn the calls belong to.
    pub turn: TurnId,
    /// The step that asked for them.
    pub step: StepId,
}

/// What became of a step's calls on their way to being run.
#[derive(Debug)]
pub enum StepCalls {
    /// Every call went through, in the order the model asked for them.
    Prepared(Vec<PreparedToolCall>),
    /// A person stopped the turn, and this is the call it stopped on.
    ///
    /// Every row the step had open is closed by the time this comes back, so
    /// what is left is the ending, which the turn writes rather than the step.
    Stopped(Box<ToolCall>),
}

/// Offers a step's calls to the lifecycle, in order.
///
/// A stop is noticed between calls as well as during one, because the handlers are the slow
/// part of a step and a person who stops a turn is stopping the calls that have not been
/// offered yet.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when a row of a stopped step could not
/// be closed, leaving the remaining rows standing: the turn is over either way.
pub async fn prepare_step_calls(
    seams: StepPreparationSeams<'_, '_>,
    attempt: &SettledAttempt,
    calls: &[ToolCall],
) -> Result<StepCalls, LifecycleDeliveryFailedError> {
    let mut prepared: Vec<PreparedToolCall> = Vec::with_capacity(calls.len());
    for (index, call) in calls.iter().enumerate() {
        if let Some(refusal) = VisionRefusal::of(call, attempt.vision_mode, attempt.vision_route) {
            prepared.push(refusal.refusing(call.clone()));
            continue;
        }
        let checkpoint = PreToolUseCheckpoint {
            turn: seams.turn,
            step: seams.step,
            call: call.clone(),
        };
        match prepare_tool_call(seams.lifecycle, seams.cancel, checkpoint).await {
            Ok(one) => prepared.push(one),
            Err(TurnCancelledError) => {
                finish_cancelled_calls(
                    seams.statuses,
                    seams.rows,
                    seams.output,
                    &cancelled_prepared_calls(&prepared, None),
                )?;
                let untried: Vec<CancelledCall> = calls[index..].iter().map(CancelledCall::pending).collect();
                finish_cancelled_calls(seams.statuses, seams.rows, seams.output, &untried)?;
                return Ok(StepCalls::Stopped(Box::new(call.clone())));
            }
        }
    }
    Ok(StepCalls::Prepared(prepared))
}

/// Everything settling what a step's calls are about needs.
pub struct StepContextSeams<'a, 'turn> {
    /// Whether this build gathers project context at all.
    pub enabled: bool,
    /// What the project has to say about the entries a call is about.
    ///
    /// A runtime with nowhere to ask has no gate, which is what `enabled` already says, so
    /// there is one way to say it here rather than two that can disagree.
    pub context: &'a ContextRegistry,
    /// The scope those rules are read within.
    pub scope: ContextScope<'a>,
    /// What the model has already been shown, so it is not shown twice.
    pub delivery_state: &'a mut DeliveryState,
    /// The conversation's opening, which delivered context is added to.
    pub stable_prefix: &'a mut Vec<Message>,
    /// Where a notice about the gathering goes.
    pub notices: &'a dyn NoticeSink,
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// Where those rows go, and what they say.
    pub rows: &'a StatusRowContext<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// Where a row that would not close is written down.
    pub tracer: &'a Tracer,
    /// Where the rules a step's calls brought in are reported, when the turn
    /// reports anything.
    pub telemetry: Option<&'a crate::turn_telemetry::TurnTelemetry>,
    /// Which turn and step this is.
    pub trace_context: trogonai_harness_host::TraceContext,
}

/// Why a step could not be told what its calls are about.
#[derive(Debug, thiserror::Error)]
pub enum ContextGateError {
    /// A call could not be classified, so what it is about is unknown.
    #[error(transparent)]
    Classification(#[from] PrepareError),
    /// A row of a stopped step could not be closed.
    #[error(transparent)]
    Rows(#[from] LifecycleDeliveryFailedError),
    /// The host refused to commit the context selected for this step.
    #[error(transparent)]
    Delivery(#[from] crate::context_contract::ContextDeliveryError),
}

/// What a step's calls were classified as, and which of them wait.
#[derive(Debug, Default)]
pub struct DeliveredContext {
    preparations: PreparedCalls,
    deferred: Vec<bool>,
    delta: bool,
}

impl DeliveredContext {
    /// How each call of the step was classified.
    #[must_use]
    pub const fn preparations(&self) -> &PreparedCalls {
        &self.preparations
    }

    /// Whether the gate put anything in front of the model the step will run
    /// against.
    ///
    /// A step that changed what the model is reading is not a step whose calls
    /// are independent of each other, so this is what a run of calls asks
    /// before it forms.
    #[must_use]
    pub const fn delivered_anything(&self) -> bool {
        self.delta
    }

    /// Whether the call at one position waits for what was just delivered.
    #[must_use]
    pub fn waits(&self, index: usize) -> bool {
        self.deferred.get(index).copied().unwrap_or(false)
    }
}

/// What became of a step at the gate its calls pass before running.
#[derive(Debug)]
pub enum StepContext {
    /// The step may run, knowing which of its calls wait for what was delivered.
    Delivered(DeliveredContext),
    /// A person stopped the turn, and this is the call it stopped on.
    ///
    /// Every row the step had open is closed by the time this comes back.
    Stopped(Box<ToolCall>),
}

/// Puts what a step's calls are about in front of the model before they run.
///
/// A call that only reads never waits, whatever the gate found: nothing it does
/// can be what a rule was about. A step carrying one call does not ask the
/// registry anything, because the selection was made for that call; a step
/// carrying several asks per call, and stops asking the moment a person stops
/// the turn.
///
/// # Errors
///
/// Returns [`ContextGateError`] when a call could not be classified, having
/// closed the rows the step left standing first, or when one of those rows
/// would not close. A stopped turn is not an error: it comes back as
/// [`StepContext::Stopped`], because the turn still has an ending to write.
pub async fn deliver_step_context(
    mut seams: StepContextSeams<'_, '_>,
    config: &PreparationConfig<'_>,
    prepared: &[PreparedToolCall],
) -> Result<StepContext, ContextGateError> {
    let mut preparations = PreparedCalls::of(prepared.len());
    let mut deferred = vec![false; prepared.len()];
    if !seams.enabled {
        return Ok(delivered(preparations, deferred, false));
    }

    for (index, one) in prepared.iter().enumerate() {
        let PreparedToolCall::Ready(call) = one else {
            continue;
        };
        match preparations.prepare(index, call, config).await {
            Ok(()) => {}
            Err(PrepareError::Cancelled) => {
                return stopped(&mut seams, prepared, &preparations, call.clone());
            }
            Err(failure) => {
                settle_failed_gate(&mut seams, prepared, &failure);
                return Err(failure.into());
            }
        }
    }

    if preparations.applicable_targets().is_empty() {
        return Ok(delivered(preparations, deferred, false));
    }

    let mut selected = seams
        .context
        .select_default_applicable_context(
            &seams
                .scope
                .later_input(preparations.applicable_targets(), seams.delivery_state),
        )
        .await;
    for notice in &selected.notices {
        seams.notices.push_context(notice).await;
    }
    let delta = selected.content.is_some() || !selected.unavailable_sources.is_empty();
    if delta {
        settle_deferrals(&seams, config, prepared, &preparations, &mut deferred).await;
    }

    if config.cancel.is_cancelled() {
        #[expect(clippy::expect_used, reason = "a batch with entries has a call they came from")]
        let scoped = scoped_candidate(prepared, &preparations)
            .expect("a batch with entries has a call they came from")
            .clone();
        return stopped(&mut seams, prepared, &preparations, scoped);
    }

    if let Err(error) = seams
        .context
        .commit_default_selection(seams.stable_prefix, seams.delivery_state, &mut selected)
    {
        let calls: Vec<ToolCall> = prepared.iter().map(|one| one.call().clone()).collect();
        seams
            .statuses
            .settle_failed_step(seams.rows, seams.tracer, &calls, &error.to_string());
        return Err(error.into());
    }
    if let Some(telemetry) = seams.telemetry {
        telemetry.context_rules(
            &selected.rule_reports,
            trogonai_harness_telemetry::ContextRuleLoadReason::ToolTarget,
            seams.trace_context,
        );
    }
    Ok(delivered(preparations, deferred, delta))
}

fn delivered(preparations: PreparedCalls, deferred: Vec<bool>, delta: bool) -> StepContext {
    StepContext::Delivered(DeliveredContext {
        preparations,
        deferred,
        delta,
    })
}

/// How many of a step's calls, starting at one of them, run at once.
///
/// Zero means the call at `from` runs by itself.
///
/// A run is refused outright when a call's entries have moved since it was
/// classified: the context the step was gathered for was gathered for entries
/// that are no longer the ones being touched.
pub async fn parallel_run_length(
    conditions: StepConditions,
    preparations: &PreparedCalls,
    calls: &[ToolCall],
    from: usize,
    config: &PreparationConfig<'_>,
) -> usize {
    let group = leading_parallel_group(config.judgement.registry, &calls[from..]);
    let candidate = ParallelAdmission::of(conditions, group.kind).run_length(group.len);
    if candidate == 0 {
        return 0;
    }
    let run = &calls[from..from + candidate];
    if batch_targets_fresh(run, preparations, from, config).await {
        candidate
    } else {
        0
    }
}

/// Closes the rows of a step a person stopped at the gate.
fn stopped(
    seams: &mut StepContextSeams<'_, '_>,
    prepared: &[PreparedToolCall],
    preparations: &PreparedCalls,
    call: ToolCall,
) -> Result<StepContext, ContextGateError> {
    finish_cancelled_calls(
        seams.statuses,
        seams.rows,
        seams.output,
        &cancelled_prepared_calls(prepared, Some(preparations)),
    )?;
    Ok(StepContext::Stopped(Box::new(call)))
}

/// Closes the rows of a step whose calls could not be classified.
fn settle_failed_gate(seams: &mut StepContextSeams<'_, '_>, prepared: &[PreparedToolCall], failure: &PrepareError) {
    let calls: Vec<ToolCall> = prepared.iter().map(|one| one.call().clone()).collect();
    seams
        .statuses
        .settle_failed_step(seams.rows, seams.tracer, &calls, &failure.to_string());
}

/// Which of a step's calls wait for the context it just settled.
async fn settle_deferrals(
    seams: &StepContextSeams<'_, '_>,
    config: &PreparationConfig<'_>,
    prepared: &[PreparedToolCall],
    preparations: &PreparedCalls,
    deferred: &mut [bool],
) {
    let only_call = prepared.len() == 1;
    for (index, one) in prepared.iter().enumerate() {
        if !only_call && config.cancel.is_cancelled() {
            return;
        }
        let preparation = preparations.get(index);
        let question = DeferralQuestion {
            preparation,
            read_only: only_reads(config.judgement.registry, one.call()),
            only_call,
        };
        deferred[index] = match ContextDeferral::of(question) {
            ContextDeferral::Runs => false,
            ContextDeferral::Waits => true,
            ContextDeferral::AsksTheRegistry => {
                let Some(Preparation::Candidate(candidate)) = preparation else {
                    continue;
                };
                candidate_has_applicable_context_delta(seams.context, seams.scope, seams.delivery_state, candidate)
                    .await
            }
        };
    }
}

/// The call a stopped gate names, being one the delivered context was about.
fn scoped_candidate<'calls>(
    prepared: &'calls [PreparedToolCall],
    preparations: &PreparedCalls,
) -> Option<&'calls ToolCall> {
    prepared
        .iter()
        .enumerate()
        .find_map(|(index, one)| match preparations.get(index) {
            Some(Preparation::Candidate(candidate)) if !candidate.applicable_targets.is_empty() => Some(one.call()),
            _ => None,
        })
}

#[cfg(test)]
mod tests;
