//! Whatever is running children, as the one thing a tool call needs of it.
//!
//! A `subagent` tool call parses and checks a command and then has nothing left
//! to do with it: starting a child, queueing something for one, or reading one
//! back is the manager's, and the manager is a later phase's. This is the whole
//! of what the call asks of it.

use async_trait::async_trait;
use trogonai_harness_telemetry::SpanContext;
use trogonai_harness_types::ToolCallId;

use crate::command::Command;
use crate::model_contract::ModelRequest;
use crate::outcome::Outcome;

/// What runs one checked subagent command.
///
/// Not `Send + Sync`: its futures are `?Send` and every provider runs on the
/// dispatch thread that owns the turn, so a thread-safety bound would only be
/// met by asserting it.
#[async_trait(?Send)]
pub trait SubagentProvider {
    /// Runs the command and answers with what came of it.
    ///
    /// The command is borrowed for the call. `trace_parent` is the span of the
    /// tool call that asked, for a child the command starts to report its turns
    /// under; a provider that does not report telemetry ignores it.
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        trace_parent: Option<SpanContext>,
    ) -> Outcome;

    /// Runs a managed request, the model-facing `run` or `message` form, and
    /// answers with what came of it.
    ///
    /// A provider with no managed path refuses, as one with no host does.
    async fn execute_request(
        &self,
        _request: &ModelRequest,
        invocation_id: &ToolCallId,
        _trace_parent: Option<SpanContext>,
    ) -> Outcome {
        Outcome::refused(invocation_id.as_str(), "host_unavailable", false)
    }
}

#[cfg(test)]
mod tests;
