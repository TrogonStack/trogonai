//! What a web search asks a provider for, and what it hands back.
//!
//! Results arrive as an ordered list rather than a summary, because the order a
//! provider found things in is part of its answer, and the commentary between
//! the searches is what makes a run of them readable afterwards.

use std::time::Duration;

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::ToolUsage;

/// How far a single search may go before it has to stop.
///
/// They are one thing: what one search is allowed to spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchBudget {
    /// How many times the provider may search.
    pub max_uses: u8,
    /// How many results one search may come back with.
    pub max_results: u8,
    /// How many tokens the provider may generate.
    pub max_output_tokens: u32,
    /// How many characters of answer are kept.
    pub max_output_chars: usize,
    /// How long the whole search may take.
    pub timeout: Duration,
}

impl Default for SearchBudget {
    fn default() -> Self {
        Self {
            max_uses: 8,
            max_results: 10,
            max_output_tokens: 4096,
            max_output_chars: 100_000,
            timeout: Duration::from_secs(30),
        }
    }
}

/// Which search backend an answer is being asked of.
///
/// The value belongs to whoever registered the backend and means nothing here
/// beyond being the same string or a different one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SearchBackendId(String);

impl SearchBackendId {
    /// The backend a provider registered under `value`.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The registered value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How well a backend supports one thing a search can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackendFeatureMode {
    /// The backend cannot do it at all.
    #[default]
    Unsupported,
    /// The backend tries, and may not manage it.
    BestEffort,
    /// The backend does it itself, exactly as asked.
    PassThrough,
    /// The backend does not do it, and it is done to the results afterwards.
    PostFilter,
}

/// What a backend can be asked for.
///
/// Every answer starts at [`BackendFeatureMode::Unsupported`] and at `false`, so
/// a backend that says nothing about a feature is treated as unable to do it
/// rather than as able to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BackendCapabilities {
    /// Whether a cap on how many searches to run is honoured.
    pub max_uses: BackendFeatureMode,
    /// Whether searching only certain domains is honoured.
    pub allowed_domains: BackendFeatureMode,
    /// Whether skipping certain domains is honoured.
    pub blocked_domains: BackendFeatureMode,
    /// Whether sources come back in the order they were found.
    pub ordered_sources: bool,
    /// Whether the backend reports what the search cost.
    pub usage: bool,
    /// Whether the backend says when it stopped short.
    pub terminal_incomplete: bool,
    /// Whether the backend honours a time limit.
    pub timeout: bool,
    /// Whether a search in progress can be stopped.
    pub cancellation: bool,
    /// Whether a cap on how many results to keep is honoured.
    pub result_bounds: BackendFeatureMode,
}

/// What somebody asked to have searched for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Request {
    /// What to search for.
    pub query: String,
    /// Search nowhere but these domains.
    pub allowed_domains: Vec<String>,
    /// Search anywhere but these domains.
    pub blocked_domains: Vec<String>,
}

impl Request {
    /// Which domain filters this request carries.
    #[must_use]
    pub fn filters(&self) -> RequestedFilters {
        RequestedFilters {
            allowed_domains: !self.allowed_domains.is_empty(),
            blocked_domains: !self.blocked_domains.is_empty(),
        }
    }
}

/// Which domain filters a request carries, without saying what they hold.
///
/// A backend is chosen by what it can honour rather than by what was asked for,
/// so the choice needs the shape of the request and not its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RequestedFilters {
    /// Whether the request names domains to search.
    pub allowed_domains: bool,
    /// Whether the request names domains to skip.
    pub blocked_domains: bool,
}

/// One search, addressed to the backend that will run it.
#[derive(Debug, Clone)]
pub struct ProviderRequest {
    /// Which backend is being asked.
    pub backend: SearchBackendId,
    /// What to search for.
    pub query: String,
    /// Search nowhere but these domains.
    pub allowed_domains: Vec<String>,
    /// Search anywhere but these domains.
    pub blocked_domains: Vec<String>,
    /// What this search is allowed to spend.
    pub budget: SearchBudget,
    /// The flag that says somebody asked the search to stop.
    pub cancel: CancelToken,
}

/// Something worth saying while a search is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Progress<'search> {
    /// The provider decided to search for something else.
    QueryUpdate(&'search str),
    /// A search came back.
    ResultsReceived {
        /// What was searched for.
        query: &'search str,
        /// How many results it found.
        result_count: usize,
    },
}

/// One page a search found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Source {
    /// What the page calls itself.
    pub title: String,
    /// Where the page is.
    pub url: String,
}

/// The pages one search found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchBlock {
    /// The tool call the search belongs to.
    pub tool_use_id: String,
    /// The pages, in the order the provider found them.
    pub content: Vec<Source>,
}

/// Why a provider stopped before it was finished.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TerminalIncomplete {
    /// What the provider called the reason.
    pub stop_reason: String,
    /// What to say to the person about it.
    pub message: String,
}

/// One thing that happened during a search, in the order it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultItem {
    /// What the provider said between searches.
    Commentary(String),
    /// A search and what it found.
    Search(SearchBlock),
    /// Something went wrong, in words.
    ErrorText(String),
    /// The provider stopped short.
    TerminalIncomplete(TerminalIncomplete),
}

/// Everything a provider handed back.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderResponse {
    /// What happened, in order.
    pub content: Vec<ResultItem>,
    /// Why the provider stopped, when it said.
    pub stop_reason: Option<String>,
    /// What the search cost, when the backend reports it.
    pub usage: Option<ToolUsage>,
}

impl ProviderResponse {
    /// Takes the results out, leaving the response holding none.
    ///
    /// The results move on to an [`Output`] rather than being copied into one,
    /// which is what keeps a long answer from existing twice.
    pub fn take_content(&mut self) -> Vec<ResultItem> {
        std::mem::take(&mut self.content)
    }
}

/// What one search turned out to be, once it was over.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Output {
    /// What was searched for.
    pub query: String,
    /// What happened, in order.
    pub results: Vec<ResultItem>,
    /// Whether the provider stopped before it was finished.
    pub incomplete: bool,
    /// How long the search took.
    pub duration: Duration,
    /// How many searches the provider billed for.
    pub web_search_requests: u32,
}

/// A finished search, and what running it cost.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecutionOutput {
    /// What the search found.
    pub output: Output,
    /// What the provider's own model spent, when it reports it.
    pub inner_usage: Option<ToolUsage>,
}

#[cfg(test)]
mod tests;
