//! What a stopped turn leaves behind.

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{Clock, trace_event, trace_log};
use trogonai_harness_types::CancelledCommandPresentation;
use trogonai_harness_types::Message;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{
    CancellationOrigin, FinishedPrompt, FinishedPromptProjection, HistoryTurn, InterruptedHistoryTurn,
    InterruptedTerminalReason,
};
use trogonai_harness_types::{ToolCall, ToolName, TurnPresentationOutcome};

use crate::execution_memory::persisted_tool_call;
use crate::finalization::{FinalizationError, TurnFinalizationGuard, stop_terminal_text};
use crate::runtime_execution_memory::build_interrupted_execution_memory;
use crate::telemetry::completed_tool_names_compact;

use crate::constants::{AGENT_TRACE_SCOPE, GATEWAY_TRACE_SCOPE, INTERRUPT_TRACE_SCOPE};

/// What the runtime a stop is recorded against can reach.
pub struct InterruptionRuntime<'a> {
    /// The clock the leftover work is timed against.
    pub clock: &'a dyn Clock,
    /// Where the stop is written down.
    pub tracer: &'a Tracer,
    /// Which turn and step the stop belongs to.
    pub trace_context: TraceContext,
}

/// What a stop found in progress.
pub struct InterruptedTurn<'a> {
    /// What the user asked, which the record keeps beside what came of it.
    pub user: &'a UserTurn,
    /// Whatever the model had said by the time the stop arrived.
    pub partial_assistant: Option<&'a str>,
    /// The call that was still running, when one was.
    pub active_tool_call: Option<&'a ToolCall>,
    /// The calls that had already come back.
    pub completed_tool_names: &'a [ToolName],
    /// The turn so far, which is where the record of what ran comes from.
    pub current_turn_messages: &'a [Message],
    /// The answer the turn had settled on before the stop, when it had one.
    pub retained_candidate: Option<&'a str>,
}

/// Why a stop was worth writing down at all.
///
/// It is a closed set, and a trace that cannot be grouped by it is a trace nobody can count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterruptReason {
    /// A call was still running.
    ActiveToolCall,
    /// Calls had come back, even though none was running.
    CompletedTools,
    /// Only the model's unfinished sentence was left.
    PartialAssistantOnly,
    /// The turn had produced nothing at all.
    NoAssistantOutput,
}

impl InterruptReason {
    fn of(turn: &InterruptedTurn<'_>, partial_assistant: Option<&str>) -> Self {
        if turn.active_tool_call.is_some() {
            Self::ActiveToolCall
        } else if !turn.completed_tool_names.is_empty() {
            Self::CompletedTools
        } else if partial_assistant.is_some_and(|text| !text.is_empty()) {
            Self::PartialAssistantOnly
        } else {
            Self::NoAssistantOutput
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::ActiveToolCall => "active_tool_call_present",
            Self::CompletedTools => "completed_tools_present",
            Self::PartialAssistantOnly => "partial_assistant_only",
            Self::NoAssistantOutput => "no_assistant_output",
        }
    }
}

/// Writes down what a stop found, once.
///
/// A stop is noticed by whichever path gets there first: the stream that was
/// reading, the tool that was running, or the loop that checks between steps.
/// They all record the same stop, so this remembers that it has been recorded
/// and answers the rest with `false`.
#[derive(Debug, Default)]
pub struct InterruptionRecord {
    persisted: bool,
}

impl InterruptionRecord {
    /// Nothing written down yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { persisted: false }
    }

    /// Whether the stop has already been written down.
    #[must_use]
    pub const fn persisted(&self) -> bool {
        self.persisted
    }

    /// Records a stopped turn, unless one has been recorded already.
    ///
    /// Answers whether this call is the one that materialized the turn's ending,
    /// which is what tells the caller not to end the turn some other way as well.
    ///
    /// # Errors
    ///
    /// [`FinalizationError`] when what ran could not be read back, when the turn
    /// could not be ended, or when the history would not take it. A history that
    /// refuses is reported only after the turn has been ended, because the turn
    /// stopped either way.
    pub async fn persist_interrupted_once(
        &mut self,
        finalization: &mut TurnFinalizationGuard<'_>,
        runtime: &InterruptionRuntime<'_>,
        turn: InterruptedTurn<'_>,
    ) -> Result<bool, FinalizationError> {
        self.persist_with_presentation(finalization, runtime, turn, None, CancellationOrigin::Turn)
            .await
    }

    async fn persist_with_presentation(
        &mut self,
        finalization: &mut TurnFinalizationGuard<'_>,
        runtime: &InterruptionRuntime<'_>,
        turn: InterruptedTurn<'_>,
        cancelled_command: Option<CancelledCommandPresentation>,
        cancellation_origin: CancellationOrigin,
    ) -> Result<bool, FinalizationError> {
        if self.persisted {
            return Ok(false);
        }

        let execution = build_interrupted_execution_memory(
            runtime.clock,
            turn.current_turn_messages,
            turn.active_tool_call.map(|call| &call.id),
        )?;

        let (assistant, finished) = if let Some(candidate) = turn.retained_candidate {
            let terminal = stop_terminal_text(Some(candidate), turn.partial_assistant);
            let assistant = (!terminal.history.is_empty()).then_some(terminal.history);
            let history = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
                definition: finalization.definition(),
                user: turn.user.clone(),
                assistant: assistant.clone(),
                tool_call: turn.active_tool_call.map(persisted_tool_call),
                completed_tool_names: turn.completed_tool_names.to_vec(),
                execution,
                cancelled_command,
                cancellation_origin,
                terminal_reason: InterruptedTerminalReason::Cancelled,
            }));
            let finished = FinishedPrompt {
                terminal_projection: FinishedPromptProjection::AssistantText,
                presentation_text: terminal.presentation,
                ..FinishedPrompt::new(history.clone())
            };
            (assistant, (history, finished))
        } else {
            let assistant = turn
                .partial_assistant
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            let history = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
                definition: finalization.definition(),
                user: turn.user.clone(),
                assistant: assistant.clone(),
                tool_call: turn.active_tool_call.map(persisted_tool_call),
                completed_tool_names: turn.completed_tool_names.to_vec(),
                execution,
                cancelled_command,
                cancellation_origin,
                terminal_reason: InterruptedTerminalReason::Cancelled,
            }));
            let finished = FinishedPrompt::new(history.clone());
            (assistant, (history, finished))
        };

        self.persisted = true;
        finalization
            .closing()
            .note_ending(TurnPresentationOutcome::Interrupted, None);
        let propagated = finalization.closing().propagate_history_turn(finished.0.clone()).await;
        trace_interrupted_persistence(runtime, &turn, assistant.as_deref());
        finalization
            .finish(TurnPresentationOutcome::Interrupted, None, Some(finished.1))
            .await?;
        trace_event!(
            runtime.tracer,
            INTERRUPT_TRACE_SCOPE,
            "finish_event_emitted",
            runtime.trace_context,
            "outcome_kind=interrupted"
        );
        propagated?;
        Ok(true)
    }

    /// Records a turn whose stream died partway through an answer, once.
    ///
    /// A stream that died having said nothing leaves nothing worth keeping, and
    /// the caller ends that turn its own way, which is what the `false` says.
    ///
    /// # Errors
    ///
    /// [`FinalizationError`] on the same terms as
    /// [`Self::persist_interrupted_once`].
    pub async fn persist_failed_partial_once(
        &mut self,
        finalization: &mut TurnFinalizationGuard<'_>,
        runtime: &InterruptionRuntime<'_>,
        user: &UserTurn,
        partial_assistant: &str,
        current_turn_messages: &[Message],
    ) -> Result<bool, FinalizationError> {
        if self.persisted || partial_assistant.is_empty() {
            return Ok(false);
        }

        let execution = build_interrupted_execution_memory(runtime.clock, current_turn_messages, None)?;
        let history = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
            definition: finalization.definition(),
            user: user.clone(),
            assistant: Some(partial_assistant.to_owned()),
            tool_call: None,
            completed_tool_names: Vec::new(),
            execution,
            cancelled_command: None,
            cancellation_origin: CancellationOrigin::Turn,
            terminal_reason: InterruptedTerminalReason::Failed,
        }));
        let finished = FinishedPrompt {
            terminal_projection: FinishedPromptProjection::AssistantText,
            ..FinishedPrompt::new(history.clone())
        };

        self.persisted = true;
        finalization
            .closing()
            .note_ending(TurnPresentationOutcome::Failed, None);
        let propagated = finalization.closing().propagate_history_turn(history).await;
        let prompt_bytes = user.text.len();
        let partial_assistant_bytes = partial_assistant.len();
        trace_event!(
            runtime.tracer,
            GATEWAY_TRACE_SCOPE,
            "stream_failure_history_persisted",
            runtime.trace_context,
            "prompt_bytes={prompt_bytes} partial_assistant_bytes={partial_assistant_bytes}"
        );
        finalization
            .finish(TurnPresentationOutcome::Failed, None, Some(finished))
            .await?;
        trace_event!(
            runtime.tracer,
            GATEWAY_TRACE_SCOPE,
            "stream_failure_finish_event_emitted",
            runtime.trace_context,
            "outcome_kind=failed"
        );
        propagated?;
        Ok(true)
    }
}

fn trace_interrupted_persistence(
    runtime: &InterruptionRuntime<'_>,
    turn: &InterruptedTurn<'_>,
    partial_assistant: Option<&str>,
) {
    if !runtime.tracer.scope_enabled(AGENT_TRACE_SCOPE) && !runtime.tracer.scope_enabled(INTERRUPT_TRACE_SCOPE) {
        return;
    }

    let names = completed_tool_names_compact(turn.completed_tool_names);
    let prompt_bytes = turn.user.text.len();
    let partial_assistant_bytes = partial_assistant.map_or(0, str::len);
    let active_tool = if turn.active_tool_call.is_some() {
        "true"
    } else {
        "false"
    };
    let completed_tool_count = turn.completed_tool_names.len();

    trace_log!(
        runtime.tracer,
        AGENT_TRACE_SCOPE,
        "interrupted marker persisted prompt_bytes={prompt_bytes} partial_assistant_bytes={partial_assistant_bytes} active_tool={active_tool} completed_tool_count={completed_tool_count} completed_tool_names={names}"
    );
    trace_event!(
        runtime.tracer,
        INTERRUPT_TRACE_SCOPE,
        "interrupted_history_persisted",
        runtime.trace_context,
        "prompt_bytes={prompt_bytes} partial_assistant_bytes={partial_assistant_bytes} active_tool_known={active_tool} completed_tool_count={completed_tool_count} completed_tool_names={names}"
    );
    let reason = InterruptReason::of(turn, partial_assistant).label();
    trace_event!(
        runtime.tracer,
        INTERRUPT_TRACE_SCOPE,
        "interrupt_persisted",
        runtime.trace_context,
        "prompt_bytes={prompt_bytes} partial_assistant_bytes={partial_assistant_bytes} active_tool={active_tool} completed_tool_count={completed_tool_count} completed_tool_names={names} active_tool_reason={reason}"
    );

    if let Some(call) = turn.active_tool_call {
        let durable = persisted_tool_call(call);
        let call_id = durable.id.as_str();
        let name = durable.name.as_str();
        trace_log!(
            runtime.tracer,
            AGENT_TRACE_SCOPE,
            "aborted tool output persisted call_id={call_id} name={name}"
        );
        trace_event!(
            runtime.tracer,
            INTERRUPT_TRACE_SCOPE,
            "aborted_tool_persisted",
            runtime.trace_context,
            "call_id={call_id} name={name}"
        );
    }
}

/// How many turns in a history were stopped partway through.
#[must_use]
pub fn interrupted_history_count(history: &[HistoryTurn]) -> usize {
    history
        .iter()
        .filter(|turn| matches!(turn, HistoryTurn::Interrupted(_)))
        .count()
}

/// How many stopped turns hold nothing but an unfinished sentence.
///
/// A stop that caught no call and left text behind is the one shape that reads
/// as a whole answer to anybody skimming the history, so it is counted apart.
#[must_use]
pub fn partial_text_interrupted_closures(history: &[HistoryTurn]) -> usize {
    history
        .iter()
        .filter_map(|turn| match turn {
            HistoryTurn::Interrupted(entry) => Some(entry),
            _ => None,
        })
        .filter(|entry| {
            entry.tool_call.is_none()
                && entry.completed_tool_names.is_empty()
                && entry.assistant.as_ref().is_some_and(|text| !text.is_empty())
        })
        .count()
}

#[cfg(test)]
mod tests;
