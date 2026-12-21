use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_host::memory::FixedClock;

use crate::web_search_contract::{
    BackendCapabilities, BackendFeatureMode, ProviderResponse, SearchBackendId, SearchBlock, TerminalIncomplete,
};
use crate::web_search_policy::BackendPolicy;

use trogonai_harness_types::ToolUsage;

use super::*;

const BACKEND: &str = "test.backend";

fn admitted() -> BackendCapabilities {
    BackendCapabilities {
        max_uses: BackendFeatureMode::BestEffort,
        allowed_domains: BackendFeatureMode::PassThrough,
        blocked_domains: BackendFeatureMode::PassThrough,
        ordered_sources: true,
        usage: true,
        terminal_incomplete: true,
        timeout: true,
        cancellation: true,
        result_bounds: BackendFeatureMode::PostFilter,
    }
}

fn policy_with_a_backend() -> WebSearchPolicy {
    WebSearchPolicy {
        preferred_backends: vec![SearchBackendId::new(BACKEND)],
        backend_policies: vec![BackendPolicy {
            id: SearchBackendId::new(BACKEND),
            features: admitted(),
        }],
        ..WebSearchPolicy::default()
    }
}

/// A provider whose answer the test chooses, and which takes time to give it.
struct Scripted {
    policy: WebSearchPolicy,
    clock: FixedClock,
    answer: Mutex<Option<Result<ProviderResponse, SearchProviderError>>>,
    asked: Mutex<Vec<String>>,
}

impl Scripted {
    fn answering(answer: Result<ProviderResponse, SearchProviderError>) -> Self {
        Self {
            policy: policy_with_a_backend(),
            clock: FixedClock::new(),
            answer: Mutex::new(Some(answer)),
            asked: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SearchProvider for Scripted {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    fn worker_model(&self) -> &str {
        "search-worker-1"
    }

    async fn execute(
        &self,
        request: ProviderRequest,
        progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        self.asked
            .lock()
            .expect("a test lock is never poisoned")
            .push(request.query.clone());
        self.clock.advance(Duration::from_millis(250));
        progress(Progress::ResultsReceived {
            query: &request.query,
            result_count: 3,
        });
        self.answer
            .lock()
            .expect("a test lock is never poisoned")
            .take()
            .expect("one answer per search")
    }
}

/// A runtime, and whatever it said went out.
struct Built {
    runtime: WebSearchRuntime,
    sent: std::cell::RefCell<Vec<ToolNetworkCall>>,
}

impl Built {
    fn search(&self, request: &Request, cancel: &CancelToken) -> Result<ExecutionOutput, WebSearchError> {
        futures_executor::block_on(
            self.runtime
                .execute(request, cancel, &mut |_| {}, &mut self.sent.borrow_mut()),
        )
    }
}

fn runtime_answering(answer: Result<ProviderResponse, SearchProviderError>) -> Built {
    let provider = Arc::new(Scripted::answering(answer));
    let tracer = Arc::new(Tracer::new(Arc::new(provider.clock.clone())));
    Built {
        runtime: WebSearchRuntime::new(provider, tracer),
        sent: std::cell::RefCell::default(),
    }
}

fn found(items: Vec<ResultItem>) -> Result<ProviderResponse, SearchProviderError> {
    Ok(ProviderResponse {
        content: items,
        stop_reason: Some(String::from("end_turn")),
        usage: Some(ToolUsage {
            input_tokens: 40,
            output_tokens: 9,
            web_search_requests: 2,
        }),
    })
}

fn asking(query: &str) -> Request {
    Request {
        query: String::from(query),
        ..Request::default()
    }
}

fn search(
    runtime: &WebSearchRuntime,
    request: &Request,
    cancel: &CancelToken,
) -> Result<ExecutionOutput, WebSearchError> {
    futures_executor::block_on(runtime.execute(request, cancel, &mut |_| {}, &mut Vec::new()))
}

#[test]
fn a_search_that_came_back_says_what_it_found_and_what_it_cost() {
    let built = runtime_answering(found(vec![ResultItem::Search(SearchBlock::default())]));

    let execution = built
        .search(&asking("zig allocators"), &CancelToken::new())
        .expect("a provider that answers");

    assert_eq!(execution.output.query, "zig allocators");
    assert_eq!(execution.output.results.len(), 1);
    assert!(!execution.output.incomplete);
    assert_eq!(execution.output.web_search_requests, 2);
    assert_eq!(execution.output.duration, Duration::from_millis(250));
    assert_eq!(execution.inner_usage.map(|usage| usage.input_tokens), Some(40));
}

#[test]
fn a_provider_that_stopped_short_says_the_answer_is_not_the_whole_answer() {
    let built = runtime_answering(found(vec![ResultItem::TerminalIncomplete(
        TerminalIncomplete::default(),
    )]));

    let execution = built
        .search(&asking("anything"), &CancelToken::new())
        .expect("an answer");

    assert!(execution.output.incomplete);
}

#[test]
fn a_search_that_went_out_leaves_a_record_of_what_it_spent() {
    let built = runtime_answering(found(Vec::new()));

    built
        .search(&asking("anything"), &CancelToken::new())
        .expect("an answer");

    let calls = built.sent.borrow();
    let [call] = calls.as_slice() else {
        panic!("one search is one call, got {}", calls.len())
    };
    assert_eq!(call.kind, ToolNetworkCallKind::WebSearch);
    assert_eq!(call.model.as_deref(), Some("search-worker-1"));
    assert_eq!(call.status, Some(200));
    assert_eq!(call.usage.map(|usage| usage.web_search_requests), Some(2));
    assert_eq!(call.usage.map(|usage| usage.input_tokens), Some(40));
    assert_eq!(call.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(call.failure, None);
    assert_eq!(call.duration, Duration::from_millis(250));
}

#[test]
fn a_backend_that_failed_is_a_call_that_went_out_and_did_not_come_back() {
    let built = runtime_answering(Err(SearchProviderError::Backend(String::from("502"))));

    let refusal = built.search(&asking("anything"), &CancelToken::new());

    assert_eq!(
        refusal,
        Err(WebSearchError::Provider(SearchProviderError::Backend(String::from(
            "502"
        ))))
    );
    let calls = built.sent.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].failure.as_deref(), Some("WebSearchBackendFailed"));
    assert_eq!(calls[0].status, None);
}

#[test]
fn a_search_that_never_left_the_machine_is_not_a_network_call() {
    for error in [
        SearchProviderError::Cancelled,
        SearchProviderError::Unavailable,
        SearchProviderError::Unconfigured,
    ] {
        let built = runtime_answering(Err(error.clone()));

        let refusal = built.search(&asking("anything"), &CancelToken::new());

        assert!(refusal.is_err());
        assert!(
            built.sent.borrow().is_empty(),
            "{error:?} was recorded as a network call"
        );
    }
}

#[test]
fn a_search_the_provider_stopped_is_the_stop_rather_than_a_failure() {
    let built = runtime_answering(Err(SearchProviderError::Cancelled));

    assert_eq!(
        built.search(&asking("anything"), &CancelToken::new()),
        Err(WebSearchError::Cancelled)
    );
}

#[test]
fn a_request_no_backend_can_honour_is_refused_before_anything_is_sent() {
    let request = Request {
        query: String::from("zig"),
        allowed_domains: vec![String::from("ziglang.org")],
        blocked_domains: Vec::new(),
    };
    let runtime = WebSearchRuntime::new(
        Arc::new(Scripted::answering(found(Vec::new()))),
        Arc::new(Tracer::disabled()),
    )
    .with_policy(WebSearchPolicy {
        strict_filters: false,
        ..policy_with_a_backend()
    });

    let built = Built {
        runtime,
        sent: std::cell::RefCell::default(),
    };
    assert_eq!(
        built.search(&request, &CancelToken::new()),
        Err(WebSearchError::UnsupportedFeatures)
    );
    assert!(built.sent.borrow().is_empty());
}

#[test]
fn a_question_larger_than_a_backend_accepts_is_refused_rather_than_truncated() {
    let provider = Arc::new(Scripted::answering(found(Vec::new())));
    let runtime = WebSearchRuntime::new(provider, Arc::new(Tracer::disabled())).with_policy(WebSearchPolicy {
        max_input_bytes: 8,
        ..policy_with_a_backend()
    });

    assert_eq!(
        search(
            &runtime,
            &asking("a query far longer than eight bytes"),
            &CancelToken::new()
        ),
        Err(WebSearchError::RequestTooLarge)
    );
}

#[test]
fn a_search_stopped_before_it_started_never_reaches_the_provider() {
    let built = runtime_answering(found(Vec::new()));
    let cancel = CancelToken::new();
    cancel.cancel();

    assert_eq!(
        built.search(&asking("anything"), &cancel),
        Err(WebSearchError::Cancelled)
    );
    assert!(built.sent.borrow().is_empty());
}

#[test]
fn a_runtime_with_nowhere_to_record_still_searches() {
    let provider = Arc::new(Scripted::answering(found(Vec::new())));
    let clock = provider.clock.clone();
    let runtime = WebSearchRuntime::new(provider, Arc::new(Tracer::new(Arc::new(clock))));

    assert!(search(&runtime, &asking("anything"), &CancelToken::new()).is_ok());
}

#[test]
fn every_way_a_search_can_fail_has_a_word_of_its_own() {
    assert_eq!(
        WebSearchError::UnsupportedFeatures.name(),
        "UnsupportedWebSearchFeatures"
    );
    assert_eq!(WebSearchError::RequestTooLarge.name(), "WebSearchRequestTooLarge");
    assert_eq!(WebSearchError::Cancelled.name(), "Cancelled");
    assert_eq!(
        WebSearchError::Provider(SearchProviderError::TimedOut).name(),
        "TimeoutExpired"
    );
}
