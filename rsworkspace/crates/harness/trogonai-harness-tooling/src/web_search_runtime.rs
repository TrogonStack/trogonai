//! Running one web search, and saying what it cost.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::web::{ToolNetworkCall, ToolNetworkCallKind};

use crate::request_budget::search_worker_input_fits;
use crate::web_search_contract::{ExecutionOutput, Output, Progress, ProviderRequest, Request, ResultItem};
use crate::web_search_policy::WebSearchPolicy;
use crate::web_search_provider::{SearchProvider, SearchProviderError};

mod constants;
use constants::TRACE_SCOPE;

/// Why a search never reached the model.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebSearchError {
    /// No backend on offer can honour what was asked for.
    #[error("no available search backend can honour this request")]
    UnsupportedFeatures,
    /// The question is larger than a backend will accept.
    #[error("this search is too large to send")]
    RequestTooLarge,
    /// Somebody asked the search to stop.
    #[error("the search was stopped")]
    Cancelled,
    /// The provider itself failed.
    #[error(transparent)]
    Provider(SearchProviderError),
}

impl WebSearchError {
    /// The token a trace or a failure body records this under.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::UnsupportedFeatures => "UnsupportedWebSearchFeatures",
            Self::RequestTooLarge => "WebSearchRequestTooLarge",
            Self::Cancelled => "Cancelled",
            Self::Provider(error) => error.name(),
        }
    }
}

impl From<SearchProviderError> for WebSearchError {
    fn from(error: SearchProviderError) -> Self {
        match error {
            SearchProviderError::Cancelled => Self::Cancelled,
            other => Self::Provider(other),
        }
    }
}

/// Everything between a question and an answer the model can read.
pub struct WebSearchRuntime {
    provider: Arc<dyn SearchProvider>,
    tracer: Arc<Tracer>,
    policy: WebSearchPolicy,
}

impl WebSearchRuntime {
    /// A runtime that searches through `provider`.
    ///
    /// A build without one has no web search tool to advertise, so there is no later moment at
    /// which a runtime holding no provider could be asked anything.
    ///
    /// Time is read from the tracer's clock rather than from a second one, so
    /// the duration a search reports and the line the trace records it on belong
    /// to the same timeline.
    #[must_use]
    pub fn new(provider: Arc<dyn SearchProvider>, tracer: Arc<Tracer>) -> Self {
        let policy = provider.policy().clone();
        Self {
            provider,
            tracer,
            policy,
        }
    }

    /// The same runtime, held to `policy` rather than to the provider's own.
    #[must_use]
    pub fn with_policy(mut self, policy: WebSearchPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// What the model is told a search may cost before it asks for one.
    #[must_use]
    pub fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    /// Runs one search, adding every request it sends to `sent`, failed ones
    /// included, so whoever runs the session can count them either way.
    ///
    /// # Errors
    ///
    /// Returns [`WebSearchError`] when the request cannot be sent, was stopped,
    /// or the provider failed.
    pub async fn execute(
        &self,
        request: &Request,
        cancel: &CancelToken,
        progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
        sent: &mut Vec<ToolNetworkCall>,
    ) -> Result<ExecutionOutput, WebSearchError> {
        let started = self.tracer.clock().elapsed();
        if cancel.is_cancelled() {
            return Err(WebSearchError::Cancelled);
        }

        let backend = self.selected_backend(request)?;
        if !search_worker_input_fits(
            self.provider.input_overhead_bytes(),
            request,
            self.policy.max_input_bytes,
        ) {
            return Err(WebSearchError::RequestTooLarge);
        }
        if cancel.is_cancelled() {
            return Err(WebSearchError::Cancelled);
        }

        let asked = ProviderRequest {
            backend: backend.clone(),
            query: request.query.clone(),
            allowed_domains: request.allowed_domains.clone(),
            blocked_domains: request.blocked_domains.clone(),
            budget: self.policy.budget,
            cancel: cancel.clone(),
        };

        let transport_started_at = self.tracer.clock().now();
        let transport_started = self.tracer.clock().elapsed();
        let mut response = match self.provider.execute(asked, progress).await {
            Ok(response) => response,
            Err(error) => {
                if records_a_failed_call(&error) {
                    sent.push(ToolNetworkCall {
                        failure: Some(error.name().to_owned()),
                        ..self.sent(transport_started_at, self.elapsed_since(transport_started))
                    });
                }
                return Err(error.into());
            }
        };

        let usage = response.usage;
        let web_search_requests = usage.map_or(0, |usage| usage.web_search_requests);
        sent.push(ToolNetworkCall {
            status: Some(200),
            usage,
            stop_reason: response.stop_reason.clone(),
            ..self.sent(transport_started_at, self.elapsed_since(transport_started))
        });

        let results = response.take_content();
        let duration = self.elapsed_since(started);
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "complete backend={} model={} duration_ms={} requests={} stop_reason={}",
            backend.as_str(),
            self.provider.worker_model(),
            duration.as_millis(),
            web_search_requests,
            response.stop_reason.as_deref().unwrap_or("(none)")
        );
        Ok(ExecutionOutput {
            output: Output {
                query: request.query.clone(),
                incomplete: stopped_short(&results),
                results,
                duration,
                web_search_requests,
            },
            inner_usage: usage,
        })
    }

    /// The backend that will run `request`, when one of them can.
    fn selected_backend(
        &self,
        request: &Request,
    ) -> Result<crate::web_search_contract::SearchBackendId, WebSearchError> {
        let mut policy = self.policy.clone();
        if let Some(preferred) = self.provider.preferred_backends() {
            policy.preferred_backends = preferred;
        }
        policy
            .select_backend(request.filters())
            .map(|backend| backend.id.clone())
            .ok_or(WebSearchError::UnsupportedFeatures)
    }

    fn elapsed_since(&self, mark: Duration) -> Duration {
        self.tracer.clock().elapsed().saturating_sub(mark)
    }

    /// One round trip to the backend that went out at `started_at` and
    /// settled after `duration`, as the session is told it; the caller adds
    /// what came of it.
    fn sent(&self, started_at: SystemTime, duration: Duration) -> ToolNetworkCall {
        let model = self.provider.worker_model();
        ToolNetworkCall {
            // An empty name is a provider that runs no model.
            model: (!model.is_empty()).then(|| model.to_owned()),
            ..ToolNetworkCall::new(ToolNetworkCallKind::WebSearch, started_at, duration)
        }
    }
}

/// Whether a search that failed is worth a line on the trace.
///
/// A call that never left the machine is not a network call.
fn records_a_failed_call(error: &SearchProviderError) -> bool {
    !matches!(
        error,
        SearchProviderError::Cancelled | SearchProviderError::Unavailable | SearchProviderError::Unconfigured
    )
}

/// Whether the provider stopped before it was finished.
fn stopped_short(results: &[ResultItem]) -> bool {
    results
        .iter()
        .any(|item| matches!(item, ResultItem::TerminalIncomplete(_)))
}

#[cfg(test)]
mod tests;
