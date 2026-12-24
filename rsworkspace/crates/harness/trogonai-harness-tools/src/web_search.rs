//! The `web_search` tool.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::sync::Arc;

use async_trait::async_trait;

use trogonai_harness_contracts::{
    CallPresentation, Detail, ExecutionFailure, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError,
    ToolOutcome, ToolSpec,
};
use trogonai_harness_host::Host;
use trogonai_harness_tooling::web_search_contract::Progress;
use trogonai_harness_tooling::{WebSearchError, WebSearchRuntime};
use trogonai_harness_types::{ToolActivityKind, ToolCallId, ToolName, WebSearchCompletion, WebSearchProgress};

use crate::web_search_args::{WEB_SEARCH_RISK, decode};
use crate::web_search_output::format_output;

mod constants;
pub use constants::WEB_SEARCH_UNAVAILABLE;
use constants::{ALLOWED_DOMAINS_DESCRIPTION, BLOCKED_DOMAINS_DESCRIPTION, QUERY_DESCRIPTION, WEB_SEARCH_DESCRIPTION};

/// Whoever is told how a search is going while it is still going.
///
/// A search takes long enough that waiting for the end to say anything makes it look stalled.
pub trait WebSearchProgressSink: Send + Sync {
    /// Says how the search made under `call` is going.
    fn report(&self, call: &ToolCallId, progress: WebSearchProgress);
}

/// Searches the public web on the model's behalf.
pub struct WebSearchTool {
    spec: ToolSpec,
    runtime: Option<Arc<WebSearchRuntime>>,
    progress: Option<Arc<dyn WebSearchProgressSink>>,
}

impl Default for WebSearchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSearchTool {
    /// The tool as a build with no way to search offers it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("web_search"),
                description: WEB_SEARCH_DESCRIPTION.into(),
                input_schema: ObjectSchema::closed(
                    vec![
                        ("query", Property::string(QUERY_DESCRIPTION).min_length(2)),
                        (
                            "allowed_domains",
                            Property::array(Property::bare_string(), ALLOWED_DOMAINS_DESCRIPTION),
                        ),
                        (
                            "blocked_domains",
                            Property::array(Property::bare_string(), BLOCKED_DOMAINS_DESCRIPTION),
                        ),
                    ],
                    vec!["query"],
                )
                .to_value(),
                risk: WEB_SEARCH_RISK,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            runtime: None,
            progress: None,
        }
    }

    /// The same tool, searching through `runtime`.
    #[must_use]
    pub fn searching_with(mut self, runtime: Arc<WebSearchRuntime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// The same tool, saying how each search is going as it goes.
    #[must_use]
    pub fn reporting_progress(mut self, sink: Arc<dyn WebSearchProgressSink>) -> Self {
        self.progress = Some(sink);
        self
    }
}

#[async_trait(?Send)]
impl Tool for WebSearchTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, host: &Host) -> bool {
        let _ = host;
        self.runtime.is_some()
    }

    fn unavailable_reason(&self, host: &Host) -> String {
        let _ = host;
        WEB_SEARCH_UNAVAILABLE.to_owned()
    }

    fn is_provider_executed(&self) -> bool {
        true
    }

    fn guidance(&self) -> Option<&str> {
        Some(WEB_SEARCH_DESCRIPTION)
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Searching", "Searched")
            .naming(LabelArgKind::Query, "web")
    }

    fn call_reads_only(&self, arguments: &serde_json::Value) -> bool {
        decode(arguments).is_ok()
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let request = decode(&arguments)?;
        let Some(runtime) = self.runtime.as_ref() else {
            return Err(ToolError::Failed(WEB_SEARCH_UNAVAILABLE.to_owned()));
        };

        let mut forward = |progress: Progress<'_>| {
            if let Some(sink) = self.progress.as_ref() {
                sink.report(&context.call_id, reported(progress));
            }
        };
        let mut sent = Vec::new();
        let execution = match runtime
            .execute(&request, &context.cancel, &mut forward, &mut sent)
            .await
        {
            Ok(execution) => execution,
            Err(WebSearchError::Cancelled) => return Err(ToolError::Cancelled),
            Err(other) => {
                return Err(backend_failure(&self.spec.name, &other).with_network_calls(sent));
            }
        };

        let mut outcome = ToolOutcome::text(format_output(&execution.output))
            .reporting_web_search(WebSearchCompletion {
                searches: execution.output.web_search_requests,
                duration: execution.output.duration,
            })
            .reporting_network_calls(sent);
        if let Some(usage) = execution.inner_usage {
            outcome = outcome.reporting_usage(usage);
        }
        Ok(outcome)
    }
}

/// The same news, in the words a surface shows.
fn reported(progress: Progress<'_>) -> WebSearchProgress {
    match progress {
        Progress::QueryUpdate(query) => WebSearchProgress::QueryStarted(query.to_owned()),
        Progress::ResultsReceived { query, result_count } => WebSearchProgress::ResultsReceived {
            query: query.to_owned(),
            result_count,
        },
    }
}

/// The body a search that did not come back sends the model.
///
/// Structured rather than a sentence, for the same reason a failed read is: the
/// name says which of the ways a search can fail this was, and a model reading
/// "Cancelled" knows not to try the same query again.
fn backend_failure(tool: &ToolName, error: &WebSearchError) -> ToolError {
    ToolError::Failed(
        ExecutionFailure::new(tool.clone(), "web_search failed")
            .with_detail(Detail::text("error", error.name()))
            .to_json(),
    )
}

#[cfg(test)]
mod tests;
