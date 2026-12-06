//! Ordering-sensitive runtime assembly at the application composition root.
//!
//! Shared runtime modules expose typed contracts; this module coordinates their application-level
//! ordering without moving those decisions into a lower crate.

use trogonai_harness_agent::app_process_runtime::CooperativeWork;
use trogonai_harness_agent::prompt_queue::QueuedPrompt;
use trogonai_harness_output::compaction_activity::OperationId;
use trogonai_harness_tui::assistant_pacer::FinishResult;
use trogonai_harness_types::{FinishedPrompt, ProviderId, ToolCall};

/// One queued worker item admitted by the interactive process driver.
#[allow(clippy::large_enum_variant)]
pub enum WorkItem {
    /// A prompt waiting behind the worker queue.
    Prompt(QueuedPrompt),
    /// Manual context compaction waiting behind the queue.
    CompactContext {
        /// Owning turn id.
        turn_id: trogonai_harness_types::TurnId,
        /// Compaction identity, when one was assigned.
        operation_id: Option<OperationId>,
    },
}

impl WorkItem {
    /// Converts this item into the cooperative driver shape.
    #[must_use]
    pub fn as_cooperative_work(&self) -> CooperativeWork<'_> {
        match self {
            Self::Prompt(prompt) => CooperativeWork::Prompt(prompt),
            Self::CompactContext { turn_id, operation_id } => CooperativeWork::CompactContext {
                turn_id: *turn_id,
                operation_id: *operation_id,
            },
        }
    }
}

/// Resolves the display target for one tool action.
#[must_use]
pub fn resolve_tool_action_display_target(call: &ToolCall, file_display_path: Option<&str>) -> Option<String> {
    if let Some(path) = file_display_path {
        return Some(path.to_owned());
    }
    let value = serde_json::from_str::<serde_json::Value>(&call.arguments_json).ok()?;
    value.get("path").and_then(serde_json::Value::as_str).map(str::to_owned)
}

/// Finishes one paced prompt and releases queued notification presentation.
pub fn finish_prompt_presentation(
    append_finished: impl FnOnce(FinishedPrompt) -> Result<(), String>,
    notify_presentation_finished: impl FnOnce(),
    finished: FinishedPrompt,
) -> Result<FinishResult<String>, String> {
    append_finished(finished)?;
    notify_presentation_finished();
    Ok(FinishResult::Committed)
}

/// Whether fast mode is bound to the active model selection.
#[must_use]
pub fn fast_mode_model_bound(fast_mode: bool, model_bound: bool) -> bool {
    !fast_mode || model_bound
}

/// Releases one agent terminal lease held for `session_id`.
pub async fn release_agent_terminal_lease(
    release: impl std::future::Future<Output = Result<(), String>>,
) -> Result<(), String> {
    release.await
}

/// Returns one provider catalog label from the active route table.
#[must_use]
pub fn provider_catalog<'routes>(
    routes: &'routes trogonai_harness_types::ByProvider<Option<&'routes str>>,
    provider: ProviderId,
) -> Option<&'routes str> {
    routes.get(provider).and_then(|slot| *slot)
}

#[cfg(test)]
#[path = "app_main_composition_tests.rs"]
mod tests;
