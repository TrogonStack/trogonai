//! Whoever actually searches the web, and what the runtime asks of them.

use async_trait::async_trait;

use crate::web_search_contract::{Progress, ProviderRequest, ProviderResponse, SearchBackendId};
use crate::web_search_policy::WebSearchPolicy;

/// Why a search never came back with an answer.
///
/// These are the answers a caller can actually do something different about.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchProviderError {
    /// The runtime was never given a provider to ask.
    ///
    /// A runtime here always holds a provider, so nothing constructs this variant; it stays for
    /// the name it still owns in a trace from either build.
    #[error("this build cannot search the web")]
    Unavailable,
    /// The provider itself has no way to reach a search backend.
    #[error("this provider cannot reach a search backend")]
    ProviderUnavailable,
    /// The provider is there but has not been told how to reach its backend.
    #[error("searching the web is not configured")]
    Unconfigured,
    /// Somebody asked the search to stop.
    #[error("the search was stopped")]
    Cancelled,
    /// The search spent all the time it was allowed.
    #[error("the search ran out of time")]
    TimedOut,
    /// The backend refused or failed, in its own words.
    #[error("the search backend failed: {0}")]
    Backend(String),
}

impl SearchProviderError {
    /// The token a trace or a failure body records this under.
    ///
    /// The spellings are its own, so a person reading a trace from either build is reading the
    /// same word.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Unavailable => "MissingWebSearchProvider",
            Self::ProviderUnavailable => "WebSearchUnavailable",
            Self::Unconfigured => "MissingGatewaySearchConfiguration",
            Self::Cancelled => "Cancelled",
            Self::TimedOut => "TimeoutExpired",
            Self::Backend(_) => "WebSearchBackendFailed",
        }
    }
}

/// Whatever it is that answers a web search.
#[async_trait]
pub trait SearchProvider: Send + Sync {
    /// What this provider can do, and what one search of it may spend.
    fn policy(&self) -> &WebSearchPolicy;

    /// How much of the room for a question the provider spends on itself.
    ///
    /// A provider that wraps the question in a system prompt of its own has
    /// that much less room for the question, and the caller checking whether a
    /// search fits has to know it before it asks.
    fn input_overhead_bytes(&self) -> usize {
        0
    }

    /// The model the provider runs the search on, when it runs one.
    ///
    /// It reaches the trace, which is the one place a person asking why a search was slow or
    /// expensive can see what actually ran.
    fn worker_model(&self) -> &str {
        ""
    }

    /// The backends to try, in order, when the provider knows better than the
    /// policy it was built with.
    ///
    /// Answering `None` leaves the policy's own order in place, which is what a
    /// provider that has nothing to add says.
    fn preferred_backends(&self) -> Option<Vec<SearchBackendId>> {
        None
    }

    /// Runs one search, saying what it finds as it finds it.
    ///
    /// `progress` is called from inside the search rather than after it,
    /// because a search worth reporting on takes long enough that waiting for
    /// the end to say anything makes it look stalled.
    async fn execute(
        &self,
        request: ProviderRequest,
        progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError>;
}

#[cfg(test)]
mod tests;
