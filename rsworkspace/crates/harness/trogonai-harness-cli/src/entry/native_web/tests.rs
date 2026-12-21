//! Unit tests for the `entry::native_web` module.

use super::super::UnavailableSearchProvider;
use super::{
    ChatUrl, Credential, DEFAULT_MODEL, HostLookup, ModelId, NativeDnsResolver, NativeGatewaySearchProvider,
    SearchWorker, WorkerConfig, WorkerStream, WorkerTurn, register_native_web_tools,
    register_native_web_tools_fetching,
};
use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use async_trait::async_trait;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use trogonai_harness_contracts::{PermissionMode, Tool, ToolContext, ToolError};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{
    FixedClock, FixedTimer, MemoryFileSystem, ScriptedReply, ScriptedTransport, memory_host,
};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, ResultItem, SearchBackendId, SearchBlock, SearchBudget,
    SearchProvider, SearchProviderError, Source, WebSearchPolicy, default_policy,
};
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_tools::http_fetch::{
    AddressResolver, ConnectorResponse, Deadline, FetchOptions, PinnedConnector, PinnedTarget, TransportFailureError,
};
use trogonai_harness_tools::web_fetch::FetchTransport;
use trogonai_harness_types::{HttpStatus, SessionId, ToolCallId, ToolName, ToolUsage};

#[test]
fn native_web_tools_join_the_builtin_registry() {
    let mut registry = builtin_registry("/managed/skills");
    register_native_web_tools(
        &mut registry,
        Arc::new(UnavailableSearchProvider::default()),
        Arc::new(Tracer::disabled()),
        Arc::new(FixedClock::new()),
        Arc::new(FixedTimer::default()),
    );
    let names: Vec<_> = registry.tools().map(|tool| tool.spec().name.as_str()).collect();
    assert!(names.contains(&"web_search"));
    assert!(names.contains(&"web_fetch"));
}

#[test]
fn a_search_without_credentials_is_unconfigured_rather_than_a_missing_tool() {
    let provider = NativeGatewaySearchProvider::new(None, None, NativeHttpTransport::new());
    let request = ProviderRequest {
        backend: SearchBackendId::new("ai_gateway_exa_search"),
        query: "trogonai".to_owned(),
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        budget: SearchBudget::default(),
        cancel: CancelToken::new(),
    };
    let mut progress = |_: Progress<'_>| {};
    let error = futures_executor::block_on(provider.execute(request, &mut progress))
        .expect_err("missing credentials are not a successful search");
    assert_eq!(error, trogonai_harness_tooling::SearchProviderError::Unconfigured);
}

/// A search turn carries the team, so an `trogonai-agent login` credential is served.
///
/// The gateway scopes an `trogonai-agent login` token to an account rather than to a
/// team and refuses a turn that does not name one with HTTP 401, which is
/// what the search worker sent before it was billed to the seam's team.
/// An API key names its own team and leaves the header off.
#[test]
fn a_search_names_the_team_its_credential_bills_to() {
    for (team, expected) in [
        (Some("rust-fixture-team".to_owned()), Some("rust-fixture-team")),
        (None, None),
    ] {
        let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200)));
        let worker = SearchWorker {
            transport: Arc::clone(&transport),
            gateway_team: team,
        };
        let config = WorkerConfig::new(
            Credential::new("token").expect("a static credential"),
            ModelId::new(DEFAULT_MODEL).expect("the default model is a valid name"),
            ChatUrl::default(),
            1,
        );

        futures_executor::block_on(worker.stream(WorkerTurn {
            config: &config,
            payload: "{}",
            expected_tool: "exa_search",
            deadline: std::time::Duration::from_secs(30),
            cancel: &CancelToken::new(),
        }))
        .expect("a scripted gateway answers the turn");

        let sent = transport.sent();
        let request = sent.first().expect("the worker sent one turn");
        assert_eq!(
            request.headers.get("x-vercel-ai-gateway-team").map(String::as_str),
            expected
        );
    }
}

struct ScriptedSearch {
    policy: WebSearchPolicy,
    answer: Mutex<Option<Result<ProviderResponse, SearchProviderError>>>,
}

impl ScriptedSearch {
    fn answering(answer: Result<ProviderResponse, SearchProviderError>) -> Arc<Self> {
        Arc::new(Self {
            policy: default_policy(),
            answer: Mutex::new(Some(answer)),
        })
    }
}

#[async_trait]
impl SearchProvider for ScriptedSearch {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        request: ProviderRequest,
        progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        progress(Progress::QueryUpdate(&request.query));
        self.answer
            .lock()
            .expect("a test lock is never poisoned")
            .take()
            .expect("one answer per search")
    }
}

struct Anywhere;

#[async_trait]
impl AddressResolver for Anywhere {
    async fn resolve(
        &self,
        _host: &str,
        _port: u16,
        _options: &FetchOptions,
    ) -> Result<Vec<IpAddr>, TransportFailureError> {
        Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
    }
}

struct ScriptedFetch {
    responses: Mutex<Vec<ConnectorResponse>>,
}

impl ScriptedFetch {
    fn answering(responses: Vec<ConnectorResponse>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses),
        })
    }
}

#[async_trait]
impl PinnedConnector for ScriptedFetch {
    async fn get(
        &self,
        _target: &PinnedTarget<'_>,
        _options: &FetchOptions,
    ) -> Result<ConnectorResponse, TransportFailureError> {
        let mut responses = self.responses.lock().expect("a test lock is never poisoned");
        if responses.is_empty() {
            return Err(TransportFailureError::Network(String::from("ConnectionRefused")));
        }
        Ok(responses.remove(0))
    }
}

fn tool_context() -> ToolContext {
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

fn registry_tool<'a>(registry: &'a trogonai_harness_tooling::Registry, name: &str) -> &'a Arc<dyn Tool> {
    registry
        .get(&ToolName::new(name).expect("a shipped tool name"))
        .expect("the native registry advertises this tool")
}

#[test]
fn a_native_search_dispatches_against_a_controlled_provider() {
    let search = ScriptedSearch::answering(Ok(ProviderResponse {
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
    }));
    let mut registry = builtin_registry("/managed/skills");
    register_native_web_tools(
        &mut registry,
        search,
        Arc::new(Tracer::disabled()),
        Arc::new(FixedClock::new()),
        Arc::new(FixedTimer::default()),
    );
    let tool = registry_tool(&registry, "web_search");
    let outcome =
        futures_executor::block_on(tool.call(serde_json::json!({"query": "zig allocators"}), &tool_context()))
            .expect("a controlled provider answers");
    assert!(outcome.content.contains("[Ziglang](https://ziglang.org)"));
}

/// The claim under test: a search provider's own failure reaches the
/// caller as a `ToolError`, through the same production wiring
/// [`a_native_search_dispatches_against_a_controlled_provider`] drives to
/// a success. Both existing dispatch tests here only ever script a
/// success; `NativeGatewaySearchProvider`'s own `map_worker_failure`
/// (this module, above) has no test anywhere that reaches it through
/// `tool.call`, so this pins the shape of what a caller actually gets
/// when the backend itself fails, not merely that `SearchProvider::execute`
/// can return an `Err` in isolation.
///
/// What actually survives to that caller is narrower than the provider's own words: `SearchProviderError::Backend`'s `String` is discarded by `SearchProviderError::name`, which reports only the static token `"WebSearchBackendFailed"` for every backend failure regardless of what the backend said.
#[test]
fn a_native_search_dispatch_failure_reaches_the_caller_as_a_tool_error() {
    let search = ScriptedSearch::answering(Err(SearchProviderError::Backend(String::from("exa returned 503"))));
    let mut registry = builtin_registry("/managed/skills");
    register_native_web_tools(
        &mut registry,
        search,
        Arc::new(Tracer::disabled()),
        Arc::new(FixedClock::new()),
        Arc::new(FixedTimer::default()),
    );
    let tool = registry_tool(&registry, "web_search");
    let error = futures_executor::block_on(tool.call(serde_json::json!({"query": "zig allocators"}), &tool_context()))
        .expect_err("a controlled provider failure must not be reported as a success");
    let (ToolError::Failed(body) | ToolError::Reported { message: body, .. }) = error else {
        panic!("a backend failure must surface as ToolError::Failed, not {error:?}");
    };
    assert!(
        body.contains("WebSearchBackendFailed"),
        "the failure body must name what kind of failure this was: {body}"
    );
}

#[test]
fn a_native_fetch_dispatches_against_a_controlled_transport() {
    let fetch = FetchTransport::new(
        Arc::new(Anywhere),
        ScriptedFetch::answering(vec![ConnectorResponse {
            status: HttpStatus::new(200),
            body: b"<html><body><h1>Zig</h1></body></html>".to_vec(),
            location: None,
            content_encoding: None,
            content_encoding_count: 0,
            content_type: Some(b"text/html".to_vec()),
        }]),
    );
    let mut registry = builtin_registry("/managed/skills");
    register_native_web_tools_fetching(
        &mut registry,
        Arc::new(UnavailableSearchProvider::default()),
        Arc::new(Tracer::disabled()),
        fetch,
    );
    let tool = registry_tool(&registry, "web_fetch");
    let outcome =
        futures_executor::block_on(tool.call(serde_json::json!({"url": "https://example.com/page"}), &tool_context()))
            .expect("a controlled transport answers");
    assert!(outcome.content.contains("Zig"));
}

/// The claim under test: a transport's own failure reaches the caller as
/// a `ToolError`, through the same production wiring
/// [`a_native_fetch_dispatches_against_a_controlled_transport`] drives to
/// a success. `ScriptedFetch::get` already returns
/// `TransportFailureError::Network("ConnectionRefused")` once its scripted
/// responses run out (above); no test before this one ever drained it to
/// find out where that error goes. Unlike the search failure above, the
/// transport's own text survives: `TransportFailureError::name` for `Network`
/// returns the wrapped string itself, so the detail this test checks for
/// is not a static token but the message `ScriptedFetch` produced.
#[test]
fn a_native_fetch_dispatch_failure_reaches_the_caller_as_a_tool_error() {
    let fetch = FetchTransport::new(Arc::new(Anywhere), ScriptedFetch::answering(Vec::new()));
    let mut registry = builtin_registry("/managed/skills");
    register_native_web_tools_fetching(
        &mut registry,
        Arc::new(UnavailableSearchProvider::default()),
        Arc::new(Tracer::disabled()),
        fetch,
    );
    let tool = registry_tool(&registry, "web_fetch");
    let error =
        futures_executor::block_on(tool.call(serde_json::json!({"url": "https://example.com/page"}), &tool_context()))
            .expect_err("a controlled transport failure must not be reported as a success");
    let (ToolError::Failed(body) | ToolError::Reported { message: body, .. }) = error else {
        panic!("a transport failure must surface as ToolError::Failed, not {error:?}");
    };
    assert!(
        body.contains("ConnectionRefused"),
        "the failure body must carry the transport's own words: {body}"
    );
}

/// A lookup that holds its thread the way a hung `getaddrinfo` does.
///
/// It says when it has started and then waits for its release, giving up on
/// its own after a few seconds so a resolver that waits on it inline still
/// finishes, with an answer that came too late.
fn hung_lookup() -> (HostLookup, futures_channel::oneshot::Receiver<()>, mpsc::Sender<()>) {
    let (started, lookup_started) = futures_channel::oneshot::channel();
    let (release, released) = mpsc::channel::<()>();
    let started = Mutex::new(Some(started));
    let released = Mutex::new(released);
    let lookup: HostLookup = Arc::new(move |_target: &str| {
        if let Some(started) = started.lock().expect("the start signal is not poisoned").take() {
            let _ = started.send(());
        }
        let _ = released
            .lock()
            .expect("the release is not poisoned")
            .recv_timeout(Duration::from_secs(3));
        Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
    });
    (lookup, lookup_started, release)
}

/// A cancelled fetch stops waiting on a name lookup that never answers.
///
/// The lookup runs off the caller's executor, so the cancellation, which
/// shares that executor, is seen while the lookup still hangs.
#[test]
fn a_hung_name_lookup_ends_when_the_fetch_is_cancelled() {
    let (lookup, lookup_started, release) = hung_lookup();
    let resolver = NativeDnsResolver {
        lookup,
        clock: Arc::new(SystemClock::new()),
        timer: Arc::new(BlockingTimer),
    };
    let cancel = CancelToken::new();
    let options = FetchOptions {
        cancel: Some(cancel.clone()),
        ..FetchOptions::default()
    };
    let (resolved, ()) = futures_executor::block_on(futures_util::future::join(
        resolver.resolve("example.com", 443, &options),
        async {
            let _ = lookup_started.await;
            cancel.cancel();
        },
    ));
    drop(release);
    assert_eq!(resolved, Err(TransportFailureError::Cancelled));
}

/// A name lookup that never answers gives up once the fetch's deadline passes.
#[test]
fn a_hung_name_lookup_ends_when_the_fetch_deadline_passes() {
    let (lookup, _lookup_started, release) = hung_lookup();
    let clock = Arc::new(SystemClock::new());
    let options = FetchOptions {
        deadline: Some(Deadline::after(clock.as_ref(), Duration::from_millis(20))),
        ..FetchOptions::default()
    };
    let resolver = NativeDnsResolver {
        lookup,
        clock,
        timer: Arc::new(BlockingTimer),
    };
    let resolved = futures_executor::block_on(resolver.resolve("example.com", 443, &options));
    drop(release);
    assert_eq!(resolved, Err(TransportFailureError::Timeout));
}

/// Only the public addresses a lookup answers reach the fetch, and an answer
/// with none of them is a failure.
#[test]
fn a_name_lookup_keeps_only_public_addresses() {
    let resolve = |answer: Vec<IpAddr>| {
        let resolver = NativeDnsResolver {
            lookup: Arc::new(move |_target: &str| Ok(answer.clone())),
            clock: Arc::new(SystemClock::new()),
            timer: Arc::new(BlockingTimer),
        };
        futures_executor::block_on(resolver.resolve("example.com", 443, &FetchOptions::default()))
    };
    let public = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert_eq!(resolve(vec![loopback, public]), Ok(vec![public]));
    assert_eq!(
        resolve(vec![loopback]),
        Err(TransportFailureError::Network(
            "the name did not resolve to a public address".to_owned()
        ))
    );
}
