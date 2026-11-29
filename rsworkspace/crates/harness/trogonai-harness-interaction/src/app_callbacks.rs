//! Application callback behavior at the interaction boundary.

use trogonai_harness_text::{
    DiffEntryPayload, DiffStatOverflowError, FileChangeFullView, FileChangePreview, FormatStyles, format_change_payload,
};
use trogonai_harness_types::{
    NoticeTone, ProviderUsage, SemanticNotice, ToolCallId, ToolLifecycleEvent, ToolLifecycleId, ToolUsage, TurnId,
    WebFetchProgress, WebSearchProgress, context_notice_body,
};

use crate::app_worker_runtime::{format_web_fetch_progress, format_web_search_progress};

/// The application-level counters updated by provider callbacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallbackUsage {
    /// Latest provider-reported input-token total.
    pub input_tokens: u64,
    /// Latest provider-reported output-token total.
    pub output_tokens: u64,
    /// Number of provider-side searches reported by the web-search tool.
    pub web_search_requests: u64,
}

/// Callback behavior supplied by an application embedding the interaction core.
///
/// Each callback is a trait method rather than a function pointer sharing an erased context.
pub trait AppCallbackHandler {
    /// Error returned when the application cannot accept an effect.
    type Error;
    /// Identity of stdout or stderr in the application's command transport.
    type CommandStream;

    /// Whether the worker has rejected further command-output chunks.
    fn command_output_cancelled(&self) -> bool;

    /// Queues one accepted command-output chunk.
    fn push_command_output(
        &mut self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Self::CommandStream,
        chunk: &str,
    ) -> Result<(), Self::Error>;

    /// Gives mutable access to callback-owned usage counters.
    fn callback_usage(&mut self) -> &mut CallbackUsage;

    /// Queues one semantic notice.
    fn push_semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Returns the turn currently owning tool progress.
    fn active_turn_id(&self) -> Option<TurnId>;

    /// Queues one typed tool-lifecycle event.
    fn push_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<(), Self::Error>;

    /// Handles a callback delivery failure that cannot be returned to its producer.
    fn handle_delivery_error(&mut self, error: Self::Error);

    /// Forwards command output unless cancellation has already been requested.
    fn on_command_output_chunk(
        &mut self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Self::CommandStream,
        chunk: &str,
    ) -> Result<(), Self::Error> {
        if self.command_output_cancelled() {
            return Ok(());
        }
        self.push_command_output(lifecycle_id, stream, chunk)
    }

    /// Replaces whichever outer provider totals were reported.
    fn on_usage(&mut self, usage: ProviderUsage) {
        let totals = self.callback_usage();
        if let Some(input) = usage.input_tokens {
            totals.input_tokens = input;
        }
        if let Some(output) = usage.output_tokens {
            totals.output_tokens = output;
        }
    }

    /// Adds billable searches without replacing outer provider token totals.
    fn on_inner_tool_usage(&mut self, tool_name: &str, usage: ToolUsage) {
        if tool_name == "web_search" {
            let totals = self.callback_usage();
            totals.web_search_requests = totals
                .web_search_requests
                .saturating_add(u64::from(usage.web_search_requests));
        }
    }

    /// Publishes MCP progress against the lifecycle supplied by the MCP bridge.
    fn on_mcp_progress(&mut self, lifecycle_id: ToolLifecycleId, text: &str) {
        let event = ToolLifecycleEvent::Progress {
            id: lifecycle_id,
            text: format!("\x1b[1m● {text}\x1b[0m"),
        };
        if let Err(error) = self.push_tool_lifecycle(event) {
            self.handle_delivery_error(error);
        }
    }

    /// Publishes subagent progress against the lifecycle row it belongs to.
    fn on_tool_progress(&mut self, lifecycle_id: ToolLifecycleId, text: &str) {
        let event = ToolLifecycleEvent::Progress {
            id: lifecycle_id,
            text: text.to_owned(),
        };
        if let Err(error) = self.push_tool_lifecycle(event) {
            self.handle_delivery_error(error);
        }
    }

    /// Publishes web-search progress against the currently active turn.
    fn on_web_search_progress(&mut self, call_id: &ToolCallId, progress: &WebSearchProgress) {
        let Some(turn) = self.active_turn_id() else {
            return;
        };
        let event = ToolLifecycleEvent::Progress {
            id: ToolLifecycleId::new(turn, call_id.clone()),
            text: format_web_search_progress(progress),
        };
        if let Err(error) = self.push_tool_lifecycle(event) {
            self.handle_delivery_error(error);
        }
    }

    /// Publishes web-fetch progress against the currently active turn.
    fn on_web_fetch_progress(&mut self, call_id: &ToolCallId, progress: &WebFetchProgress) {
        let Some(turn) = self.active_turn_id() else {
            return;
        };
        let event = ToolLifecycleEvent::Progress {
            id: ToolLifecycleId::new(turn, call_id.clone()),
            text: format_web_fetch_progress(progress),
        };
        if let Err(error) = self.push_tool_lifecycle(event) {
            self.handle_delivery_error(error);
        }
    }

    /// Publishes an ordinary system notice.
    fn on_system_notice(&mut self, text: &str) -> Result<(), Self::Error> {
        self.push_semantic_notice(SemanticNotice::new("system", NoticeTone::Neutral, text))
    }

    /// Publishes an already-typed interactive notice unchanged.
    fn on_interactive_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.push_semantic_notice(notice)
    }

    /// Converts a legacy marked context message into a full-only warning.
    fn on_context_notice(&mut self, text: &str) -> Result<(), Self::Error> {
        self.push_semantic_notice(
            SemanticNotice::new("context", NoticeTone::Warning, context_notice_body(text)).only_in_full(),
        )
    }
}

/// Prepares the compact and optional full rendering of a committed file diff.
///
/// The caller passes the owned handoff's semantic fields rather than coupling
/// this crate to the concrete tooling handoff type.
///
/// # Errors
///
/// Returns [`DiffStatOverflow`] when either line count does not fit in the
/// payload's wire width.
pub fn prepared_diff_payload<T: AsRef<str>>(
    preview: &FileChangePreview<T>,
    previous_content: Option<&[u8]>,
    full_view: Option<FileChangeFullView<'_>>,
    styles: &FormatStyles<'_>,
) -> Result<DiffEntryPayload, DiffStatOverflowError> {
    format_change_payload(preview.lines(), preview.summary(), previous_content, full_view, styles)
}

#[cfg(test)]
mod tests;
