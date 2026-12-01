//! Which search backend gets asked, and whether any of them may be.
//!
//! Domain filters are stricter still. A person who says to search only their
//! own documentation has said something the answer would be wrong without, so a
//! backend that cannot honour the filter is passed over rather than asked and
//! corrected afterwards.

use crate::web_search_contract::{
    BackendCapabilities, BackendFeatureMode, RequestedFilters, SearchBackendId, SearchBudget,
};

/// One backend, and what it says it can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendPolicy {
    /// Which backend this is.
    pub id: SearchBackendId,
    /// What it can be asked for.
    pub features: BackendCapabilities,
}

impl BackendPolicy {
    /// Whether this backend can answer a request carrying `filters`.
    #[must_use]
    pub fn can_satisfy(&self, filters: RequestedFilters) -> bool {
        if !self.is_admitted() {
            return false;
        }
        if filters.allowed_domains && !filter_is_honoured(self.features.allowed_domains) {
            return false;
        }
        if filters.blocked_domains && !filter_is_honoured(self.features.blocked_domains) {
            return false;
        }
        true
    }

    /// Whether the backend can do everything a search needs doing.
    fn is_admitted(&self) -> bool {
        let features = self.features;
        features.max_uses != BackendFeatureMode::Unsupported
            && features.ordered_sources
            && features.usage
            && features.terminal_incomplete
            && features.timeout
            && features.cancellation
            && matches!(
                features.result_bounds,
                BackendFeatureMode::PassThrough | BackendFeatureMode::PostFilter
            )
    }
}

/// What every web search is allowed to spend, and who may run one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchPolicy {
    /// What one search is allowed to spend.
    pub budget: SearchBudget,
    /// How large the question put to a backend may get.
    pub max_input_bytes: usize,
    /// Whether a domain filter must be honoured by the backend itself.
    pub strict_filters: bool,
    /// Which backends to try, in the order to try them.
    pub preferred_backends: Vec<SearchBackendId>,
    /// What each known backend can do.
    pub backend_policies: Vec<BackendPolicy>,
}

impl Default for WebSearchPolicy {
    fn default() -> Self {
        Self {
            budget: SearchBudget::default(),
            max_input_bytes: 16 * 1024,
            strict_filters: true,
            preferred_backends: Vec::new(),
            backend_policies: Vec::new(),
        }
    }
}

impl WebSearchPolicy {
    /// The first preferred backend that can answer a request with `filters`.
    ///
    /// A policy holding no backends answers `None`, which is what makes web
    /// search something a build has to be given rather than something it has.
    #[must_use]
    pub fn select_backend(&self, filters: RequestedFilters) -> Option<&BackendPolicy> {
        if !self.strict_filters && (filters.allowed_domains || filters.blocked_domains) {
            return None;
        }
        self.preferred_backends
            .iter()
            .filter_map(|id| self.backend(id))
            .find(|backend| backend.can_satisfy(filters))
    }

    fn backend(&self, id: &SearchBackendId) -> Option<&BackendPolicy> {
        self.backend_policies.iter().find(|backend| &backend.id == id)
    }
}

/// Whether any of `backends` can do everything a search needs doing.
#[must_use]
pub fn has_admitted_backend(backends: &[BackendPolicy]) -> bool {
    backends.iter().any(BackendPolicy::is_admitted)
}

/// Whether a backend honouring a filter this way is honouring it at all.
///
/// Filtering the results afterwards is not, until something actually does it.
fn filter_is_honoured(support: BackendFeatureMode) -> bool {
    support == BackendFeatureMode::PassThrough
}

#[cfg(test)]
mod tests;
