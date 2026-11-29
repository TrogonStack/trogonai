//! Pure source observations independent of terminal presentation.

use trogonai_harness_output::session_event::{SessionEvent, TextOrigin};
use trogonai_harness_types::history::{HistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::lifecycle::{ToolLifecycleEvent, TurnPresentationOutcome};

use crate::runtime_deps::TextEmission;
use crate::worker_event::WorkerEvent;

/// Projects original text; rendered duplicates and UI boundaries carry no data.
#[must_use]
pub fn project_text(emission: &TextEmission) -> Option<SessionEvent> {
    let (origin, text) = match emission {
        TextEmission::AssistantSource(text) => (TextOrigin::Assistant, text),
        TextEmission::Operational(text) => (TextOrigin::Operational, text),
        TextEmission::AssistantStarted | TextEmission::AssistantRendered(_) => return None,
    };
    (!text.is_empty()).then(|| SessionEvent::TextChunk {
        origin,
        text: text.clone(),
    })
}

/// Projects worker observations while dropping commands and rendered copies.
///
/// Assistant source must be observed through [`project_text`] before its
/// Markdown renderer runs. Reconstructing source from `AssistantPresentation`
/// loses formatting and repeats chunks already observed at the source seam.
#[must_use]
pub fn project_worker_event(event: &WorkerEvent) -> Option<SessionEvent> {
    match event {
        WorkerEvent::ToolLifecycle(event) => project_lifecycle(event),
        WorkerEvent::CommandOutput(output) => Some(SessionEvent::ToolOutput {
            call_id: output.lifecycle_id.as_ref().map(|id| id.call.clone()),
            text: Some(output.text.clone()),
        }),
        WorkerEvent::TurnTokenUpdate(tokens) => Some(SessionEvent::TokenUsage { tokens: *tokens }),
        WorkerEvent::TurnPhaseUpdate(update) => Some(SessionEvent::TurnPhase {
            step_id: update.step_id,
            phase: update.phase,
        }),
        WorkerEvent::ContextCompaction(compaction) => Some(SessionEvent::Compaction {
            summary: compaction.summary.summary.clone(),
            removed_turn_count: compaction.summary.removed_turn_count as u64,
            compaction_count: compaction.summary.compaction_count as u64,
        }),
        WorkerEvent::FinishPrompt(finished) => {
            let outcome = finished.terminal_outcome.unwrap_or(match &finished.turn {
                HistoryTurn::Interrupted(turn) => match turn.terminal_reason {
                    InterruptedTerminalReason::Cancelled => TurnPresentationOutcome::Interrupted,
                    InterruptedTerminalReason::Failed => TurnPresentationOutcome::Failed,
                },
                _ => TurnPresentationOutcome::Completed,
            });
            Some(SessionEvent::TurnFinished { outcome })
        }
        WorkerEvent::ErrorText(notice) => Some(SessionEvent::Error {
            message: notice.body.clone(),
        }),
        _ => None,
    }
}

/// Projects a tool lifecycle without introducing presentation-only entries.
#[must_use]
pub fn project_lifecycle(event: &ToolLifecycleEvent) -> Option<SessionEvent> {
    match event {
        ToolLifecycleEvent::AuthoritativeStarted(tool) => Some(SessionEvent::ToolStarted {
            call_id: tool.id.call.clone(),
            tool_name: tool.tool_name.clone(),
            arguments_json: tool.arguments_json.clone(),
        }),
        ToolLifecycleEvent::Progress { id, text } => Some(SessionEvent::ToolOutput {
            call_id: Some(id.call.clone()),
            text: Some(text.clone()),
        }),
        ToolLifecycleEvent::Terminal(tool) => Some(SessionEvent::ToolFinished {
            call_id: tool.id.call.clone(),
            outcome: tool.outcome.kind,
            result: tool.result.clone(),
        }),
        ToolLifecycleEvent::TurnFinished(turn) => Some(SessionEvent::TurnFinished { outcome: turn.outcome }),
        ToolLifecycleEvent::Provisional(_) => None,
    }
}

#[cfg(test)]
mod tests;
