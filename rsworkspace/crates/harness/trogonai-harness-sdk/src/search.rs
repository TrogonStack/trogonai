//! Typed host-supplied web search providers for direct SDK profiles.
//!
//! Profiles expose no web search tool and grant no network search authority by
//! default. Callers that want `web_search` inject a [`SearchProvider`]
//! explicitly through [`crate::HostProfile::with_search_provider`]; the tool
//! remains governed by the profile's permission mode and rules.

pub use trogonai_harness_tooling::web_search_backends::default_policy;
pub use trogonai_harness_tooling::web_search_contract::{
    BackendCapabilities, BackendFeatureMode, ExecutionOutput, Output, Progress, ProviderRequest, ProviderResponse,
    Request, RequestedFilters, ResultItem, SearchBackendId, SearchBlock, SearchBudget, Source, TerminalIncomplete,
};
pub use trogonai_harness_tooling::web_search_policy::{BackendPolicy, WebSearchPolicy, has_admitted_backend};
pub use trogonai_harness_tooling::web_search_provider::{SearchProvider, SearchProviderError};

use async_trait::async_trait;
use trogonai_harness_contracts::{CallPresentation, Tool, ToolContext, ToolError, ToolOutcome, ToolSpec};
use trogonai_harness_tools::WebSearchTool;

// Direct SDK providers receive a local tool schema. The host can ask for
// permission before dispatch, unlike a search executed by the model provider.
pub(crate) struct HostSearchTool(pub(crate) WebSearchTool);

#[async_trait(?Send)]
impl Tool for HostSearchTool {
    fn spec(&self) -> &ToolSpec {
        self.0.spec()
    }

    fn is_available(&self, host: &trogonai_harness_host::Host) -> bool {
        self.0.is_available(host)
    }

    fn presentation(&self) -> CallPresentation {
        self.0.presentation()
    }

    fn call_reads_only(&self, arguments: &serde_json::Value) -> bool {
        self.0.call_reads_only(arguments)
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.0.call(arguments, context).await
    }
}
