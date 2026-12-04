use super::*;
use crate::web_search_contract::{ResultItem, SearchBudget};
use trogonai_harness_host::cancel::CancelToken;

struct Unavailable {
    policy: WebSearchPolicy,
}

#[async_trait]
impl SearchProvider for Unavailable {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}

struct Talkative {
    policy: WebSearchPolicy,
    order: Vec<SearchBackendId>,
}

#[async_trait]
impl SearchProvider for Talkative {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    fn input_overhead_bytes(&self) -> usize {
        512
    }

    fn preferred_backends(&self) -> Option<Vec<SearchBackendId>> {
        Some(self.order.clone())
    }

    async fn execute(
        &self,
        request: ProviderRequest,
        progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        progress(Progress::QueryUpdate(&request.query));
        progress(Progress::ResultsReceived {
            query: &request.query,
            result_count: 2,
        });
        Ok(ProviderResponse {
            content: vec![ResultItem::Commentary(String::from("found two"))],
            stop_reason: Some(String::from("end_turn")),
            usage: None,
        })
    }
}

fn request(query: &str) -> ProviderRequest {
    ProviderRequest {
        backend: SearchBackendId::new("test-backend"),
        query: String::from(query),
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        budget: SearchBudget::default(),
        cancel: CancelToken::new(),
    }
}

#[test]
fn a_provider_that_adds_nothing_of_its_own_leaves_the_policy_alone() {
    let provider = Unavailable {
        policy: WebSearchPolicy::default(),
    };

    assert_eq!(provider.input_overhead_bytes(), 0);
    assert_eq!(provider.preferred_backends(), None);
    assert_eq!(provider.policy().max_input_bytes, 16 * 1024);
}

#[test]
fn a_build_that_cannot_search_says_so_rather_than_answering_nothing() {
    let provider = Unavailable {
        policy: WebSearchPolicy::default(),
    };

    let refusal = futures_executor::block_on(async { provider.execute(request("anything"), &mut |_| {}).await });

    assert_eq!(refusal, Err(SearchProviderError::Unavailable));
    assert_eq!(
        SearchProviderError::Unavailable.to_string(),
        "this build cannot search the web"
    );
}

#[test]
fn a_provider_reports_what_it_finds_before_it_is_finished() {
    let provider = Talkative {
        policy: WebSearchPolicy::default(),
        order: vec![SearchBackendId::new("first"), SearchBackendId::new("second")],
    };
    let mut seen = Vec::new();

    let response = futures_executor::block_on(async {
        provider
            .execute(request("rust async traits"), &mut |progress| match progress {
                Progress::QueryUpdate(query) => seen.push(format!("asking {query}")),
                Progress::ResultsReceived { query, result_count } => seen.push(format!("{result_count} for {query}")),
            })
            .await
    })
    .expect("a provider that answers");

    assert_eq!(
        seen,
        vec![
            String::from("asking rust async traits"),
            String::from("2 for rust async traits"),
        ]
    );
    assert_eq!(response.stop_reason.as_deref(), Some("end_turn"));
}

#[test]
fn a_provider_with_its_own_order_of_backends_overrules_the_policy() {
    let provider = Talkative {
        policy: WebSearchPolicy::default(),
        order: vec![SearchBackendId::new("first")],
    };

    assert_eq!(provider.preferred_backends(), Some(vec![SearchBackendId::new("first")]));
    assert_eq!(provider.input_overhead_bytes(), 512);
}

#[test]
fn a_provider_that_cannot_reach_a_backend_is_named_apart_from_a_missing_provider() {
    assert_eq!(SearchProviderError::Unavailable.name(), "MissingWebSearchProvider");
    assert_eq!(SearchProviderError::ProviderUnavailable.name(), "WebSearchUnavailable");
    assert_eq!(
        SearchProviderError::ProviderUnavailable.to_string(),
        "this provider cannot reach a search backend"
    );
}

#[test]
fn every_refusal_says_which_one_it_was() {
    assert_eq!(
        SearchProviderError::Unconfigured.to_string(),
        "searching the web is not configured"
    );
    assert_eq!(SearchProviderError::Cancelled.to_string(), "the search was stopped");
    assert_eq!(SearchProviderError::TimedOut.to_string(), "the search ran out of time");
    assert_eq!(
        SearchProviderError::Backend(String::from("502 from upstream")).to_string(),
        "the search backend failed: 502 from upstream"
    );
}
