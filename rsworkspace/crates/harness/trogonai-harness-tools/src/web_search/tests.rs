use crate::test_support::failure_text;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_tooling::web_search_contract::{
    BackendCapabilities, BackendFeatureMode, ProviderRequest, ProviderResponse, ResultItem, SearchBackendId,
    SearchBlock, Source,
};
use trogonai_harness_tooling::web_search_policy::{BackendPolicy, WebSearchPolicy};
use trogonai_harness_tooling::web_search_provider::{SearchProvider, SearchProviderError};
use trogonai_harness_types::{SessionId, ToolUsage};

use super::*;

const BACKEND: &str = "test.backend";

fn policy() -> WebSearchPolicy {
    WebSearchPolicy {
        preferred_backends: vec![SearchBackendId::new(BACKEND)],
        backend_policies: vec![BackendPolicy {
            id: SearchBackendId::new(BACKEND),
            features: BackendCapabilities {
                max_uses: BackendFeatureMode::BestEffort,
                allowed_domains: BackendFeatureMode::PassThrough,
                blocked_domains: BackendFeatureMode::PassThrough,
                ordered_sources: true,
                usage: true,
                terminal_incomplete: true,
                timeout: true,
                cancellation: true,
                result_bounds: BackendFeatureMode::PostFilter,
            },
        }],
        ..WebSearchPolicy::default()
    }
}

struct Scripted {
    policy: WebSearchPolicy,
    answer: Mutex<Option<Result<ProviderResponse, SearchProviderError>>>,
}

impl Scripted {
    fn answering(answer: Result<ProviderResponse, SearchProviderError>) -> Arc<Self> {
        Arc::new(Self {
            policy: policy(),
            answer: Mutex::new(Some(answer)),
        })
    }
}

#[async_trait]
impl SearchProvider for Scripted {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        request: ProviderRequest,
        progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        progress(Progress::QueryUpdate(&request.query));
        progress(Progress::ResultsReceived {
            query: &request.query,
            result_count: 1,
        });
        self.answer
            .lock()
            .expect("a test lock is never poisoned")
            .take()
            .expect("one answer per search")
    }
}

#[derive(Default)]
struct Watched {
    seen: Mutex<Vec<String>>,
}

impl WebSearchProgressSink for Watched {
    fn report(&self, call: &ToolCallId, progress: WebSearchProgress) {
        let told = match progress {
            WebSearchProgress::QueryStarted(query) => format!("{call} asking {query}"),
            WebSearchProgress::ResultsReceived { query, result_count } => {
                format!("{call} got {result_count} for {query}")
            }
        };
        self.seen.lock().expect("a test lock is never poisoned").push(told);
    }
}

fn found() -> Result<ProviderResponse, SearchProviderError> {
    Ok(ProviderResponse {
        content: vec![ResultItem::Search(SearchBlock {
            tool_use_id: String::from("srvtoolu_1"),
            content: vec![Source {
                title: String::from("Ziglang"),
                url: String::from("https://ziglang.org"),
            }],
        })],
        stop_reason: Some(String::from("end_turn")),
        usage: Some(ToolUsage {
            input_tokens: 12,
            output_tokens: 3,
            web_search_requests: 1,
        }),
    })
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn searching(answer: Result<ProviderResponse, SearchProviderError>) -> WebSearchTool {
    WebSearchTool::new().searching_with(Arc::new(WebSearchRuntime::new(
        Scripted::answering(answer),
        Arc::new(Tracer::disabled()),
    )))
}

#[test]
fn a_build_with_no_way_to_search_says_which_runtime_is_missing() {
    let tool = WebSearchTool::new();
    let host = memory_host(MemoryFileSystem::new());

    assert!(!tool.is_available(&host));
    assert_eq!(tool.unavailable_reason(&host), WEB_SEARCH_UNAVAILABLE);

    let refusal = block_on(tool.call(serde_json::json!({"query": "zig"}), &context()));
    let reason = failure_text(refusal, "a build that cannot search says so");
    assert_eq!(reason, WEB_SEARCH_UNAVAILABLE);
}

#[test]
fn a_search_puts_what_it_found_in_front_of_the_model_and_says_what_it_cost() {
    let tool = searching(found());

    let outcome = block_on(tool.call(serde_json::json!({"query": "zig allocators"}), &context()))
        .expect("a provider that answers");

    assert!(outcome.content.contains("Web search results for query: zig allocators"));
    assert!(outcome.content.contains("[Ziglang](https://ziglang.org)"));
    let observations = outcome.observations.expect("a search reports what it cost");
    assert_eq!(observations.web_search.map(|search| search.searches), Some(1));
    assert_eq!(observations.usage.map(|usage| usage.input_tokens), Some(12));
}

#[test]
fn a_search_says_how_it_is_going_while_it_is_still_going() {
    let watching = Arc::new(Watched::default());
    let tool = searching(found()).reporting_progress(watching.clone());

    block_on(tool.call(serde_json::json!({"query": "zig"}), &context())).expect("an answer");

    assert_eq!(
        *watching.seen.lock().expect("a test lock is never poisoned"),
        vec![String::from("c1 asking zig"), String::from("c1 got 1 for zig"),]
    );
}

#[test]
fn a_search_that_failed_says_which_way_it_failed() {
    let tool = searching(Err(SearchProviderError::TimedOut));

    let refusal = block_on(tool.call(serde_json::json!({"query": "zig"}), &context()));

    let Err(ToolError::Failed(body) | ToolError::Reported { message: body, .. }) = refusal else {
        panic!("a backend that failed is a failure, got {refusal:?}")
    };
    let reported: serde_json::Value = serde_json::from_str(&body).expect("a failure body");
    assert_eq!(reported["error"]["type"], "tool_execution_failed");
    assert_eq!(reported["error"]["tool_name"], "web_search");
    assert_eq!(reported["error"]["message"], "web_search failed");
    assert_eq!(reported["error"]["details"]["error"], "TimeoutExpired");
}

#[test]
fn arguments_that_were_never_going_to_be_searched_are_refused_before_the_provider() {
    let tool = searching(found());

    let refusal = block_on(tool.call(
        serde_json::json!({"query": "zig", "allowed_domains": ["a"], "blocked_domains": ["b"]}),
        &context(),
    ));

    let Err(ToolError::InvalidArguments(reason)) = refusal else {
        panic!("two filters is a refusal")
    };
    assert_eq!(reason, "web_search accepts only one non-empty domain filter");
}

#[test]
fn the_model_is_told_a_search_reads_and_who_runs_it() {
    let tool = searching(found());

    assert_eq!(tool.spec().name.as_str(), "web_search");
    assert!(tool.is_provider_executed());
    assert!(!tool.requires_approval());
    assert_eq!(tool.spec().permission_target, PermissionTarget::ToolName);
    assert_eq!(tool.guidance(), Some(WEB_SEARCH_DESCRIPTION));
    assert!(tool.call_reads_only(&serde_json::json!({"query": "zig"})));
    assert!(!tool.call_reads_only(&serde_json::json!({"query": "z"})));
}
