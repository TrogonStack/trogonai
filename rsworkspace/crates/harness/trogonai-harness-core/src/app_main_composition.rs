//! Ordering-sensitive runtime assembly at the application composition root.
//!
//! Shared runtime modules expose typed contracts; this module coordinates their application-level
//! ordering without moving those decisions into a lower crate.

use trogonai_harness_tui::assistant_pacer::FinishResult;
use trogonai_harness_types::{FinishedPrompt, ProviderId, ToolCall};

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
