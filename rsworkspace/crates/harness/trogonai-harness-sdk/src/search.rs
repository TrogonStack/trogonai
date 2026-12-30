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
