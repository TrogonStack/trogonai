#![allow(clippy::expect_used)]
//! Configured routes deliver events and stop without waiting for HTTP EOF.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestData, RequestOptions, StreamEvent, StreamProvider, ToolChoice, ToolSelection,
};
use trogonai_harness_contracts::tool::{ToolRisk, ToolSpec};
use trogonai_harness_gateway::{
    ChatCompletionsStreamSink, ChatStreamError, ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamProvider,
    ConfiguredStreamTiming, ToolChoiceMode, bundle,
};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{CancelToken, Timer};
use trogonai_harness_types::{Credential, Message, ModelId, ToolName};

const FIRST_EVENT: &[u8] =
    b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\",\"reasoning\":\"thinking\"}}]}\n\n";

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

fn timing() -> ConfiguredStreamTiming {
    ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer))
}

#[derive(Clone)]
struct StalledTransport {
    status: u16,
    body_started: Arc<AtomicBool>,
    body_dropped: Arc<AtomicBool>,
}

impl StalledTransport {
    fn new(status: u16) -> Self {
        Self {
            status,
            body_started: Arc::new(AtomicBool::new(false)),
            body_dropped: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[async_trait]
impl HttpTransport for StalledTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: self.status,
            headers: BTreeMap::new(),
            body: Box::pin(StalledBody {
                prefix: Some(Bytes::from_static(FIRST_EVENT)),
                started: Arc::clone(&self.body_started),
                dropped: Arc::clone(&self.body_dropped),
            }),
        })
    }
}

struct StalledBody {
    prefix: Option<Bytes>,
    started: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

impl Stream for StalledBody {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.started.store(true, Ordering::SeqCst);
        match self.prefix.take() {
            Some(prefix) => Poll::Ready(Some(Ok(prefix))),
            None => Poll::Pending,
        }
    }
}

impl Drop for StalledBody {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Observed(Arc<Mutex<Vec<String>>>);

impl ChatCompletionsStreamSink for Observed {
    fn content_delta(&mut self, chunk: &str) {
        self.0.lock().expect("events").push(format!("content:{chunk}"));
    }

    fn reasoning_delta(&mut self, chunk: &str) {
        self.0.lock().expect("events").push(format!("reasoning:{chunk}"));
    }
}

fn spec() -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "local".to_owned(),
        base_url: "http://localhost:1234/v1".to_owned(),
        auth: ConfiguredAuth::None,
        protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Send,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [1; 32],
        model_metadata: Vec::new(),
    }
}

fn request() -> RequestData {
    RequestData {
        model: ModelId::new("model").expect("model"),
        instructions: vec![Message::system("instructions")],
        messages: vec![Message::user("hello")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

fn provider_request() -> ProviderRequest {
    let input = request();
    ProviderRequest {
        model: input.model,
        messages: input.instructions.into_iter().chain(input.messages).collect(),
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: input.tool_choice,
        options: input.options,
        images: input.images,
    }
}

struct WakeTimer(CancelToken);

#[async_trait]
impl Timer for WakeTimer {
    async fn sleep(&self, _: Duration) {
        self.0.cancelled().await;
    }
}

fn wake_timing() -> (ConfiguredStreamTiming, Arc<FixedClock>, CancelToken) {
    let clock = Arc::new(FixedClock::new());
    let wake = CancelToken::new();
    let timing = ConfiguredStreamTiming::new(clock.clone(), Arc::new(WakeTimer(wake.clone())));
    (timing, clock, wake)
}

#[test]
fn the_production_configured_provider_emits_live_deltas_and_cancels_pending_reads() {
    let transport = StalledTransport::new(200);
    let cancel = CancelToken::new();
    let provider =
        ConfiguredStreamProvider::new(bundle(&spec()), transport.clone(), None, timing()).stopped_by(cancel.clone());
    let mut events = futures_executor::block_on(provider.stream(provider_request())).expect("accepted");
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(
        matches!(events.as_mut().poll_next(&mut context), Poll::Ready(Some(Ok(StreamEvent::Reasoning(text)))) if text == "thinking")
    );
    assert!(
        matches!(events.as_mut().poll_next(&mut context), Poll::Ready(Some(Ok(StreamEvent::Content(text)))) if text == "first")
    );
    assert!(events.as_mut().poll_next(&mut context).is_pending());
    cancel.cancel();
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Err(ProviderError::Cancelled)))
    ));
    assert!(transport.body_dropped.load(Ordering::SeqCst));
    assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
}

#[test]
fn dropping_the_production_configured_stream_releases_its_http_body() {
    let transport = StalledTransport::new(200);
    let provider = ConfiguredStreamProvider::new(bundle(&spec()), transport.clone(), None, timing());
    let events = futures_executor::block_on(provider.stream(provider_request())).expect("accepted");
    assert!(!transport.body_dropped.load(Ordering::SeqCst));
    drop(events);
    assert!(transport.body_dropped.load(Ordering::SeqCst));
}

fn assert_body_timeout(status: u16, budget: Option<Duration>, elapsed: Duration) {
    let provider = bundle(&spec());
    let transport = StalledTransport::new(status);
    let mut input = request();
    input.options.deadline = budget;
    let cancel = CancelToken::new();
    let (timing, clock, wake) = wake_timing();
    let mut sink = Observed::default();
    let mut stream = Box::pin(provider.stream(&transport, &timing, &input, None, None, &cancel, None, &mut sink));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(stream.as_mut().poll(&mut context).is_pending());
    assert!(transport.body_started.load(Ordering::SeqCst));
    clock.advance(elapsed);
    wake.cancel();
    assert_eq!(
        stream.as_mut().poll(&mut context),
        Poll::Ready(Err(ChatStreamError::TimedOut))
    );
    assert!(transport.body_dropped.load(Ordering::SeqCst));
}

#[test]
fn a_configured_successful_body_obeys_the_callers_total_budget() {
    assert_body_timeout(200, Some(Duration::from_secs(10)), Duration::from_secs(10));
}

#[test]
fn a_configured_error_body_has_its_own_finite_budget() {
    assert_body_timeout(503, None, Duration::from_secs(30));
}

#[derive(Clone)]
struct FragmentedTransport(Vec<Bytes>);

#[async_trait]
impl HttpTransport for FragmentedTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(
                futures_util::stream::iter(self.0.clone().into_iter().map(Ok)).chain(futures_util::stream::pending()),
            ),
        })
    }
}

fn fragmented(wire: &str) -> FragmentedTransport {
    FragmentedTransport(
        wire.as_bytes()
            .iter()
            .map(|byte| Bytes::copy_from_slice(&[*byte]))
            .collect(),
    )
}

#[test]
fn configured_sse_preserves_bom_crlf_and_utf8_across_arbitrary_http_chunks() {
    let transport = fragmented(
        "\u{feff}: heartbeat\r\n\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"café\"}}]}\r\n\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n",
    );
    let provider = ConfiguredStreamProvider::new(bundle(&spec()), transport, None, timing());
    let mut events = futures_executor::block_on(provider.stream(provider_request())).expect("accepted");
    let observed = futures_executor::block_on(async move {
        let mut observed = Vec::new();
        while let Some(event) = events.next().await {
            observed.push(event.expect("valid SSE"));
        }
        observed
    });
    assert!(matches!(&observed[0], StreamEvent::Content(text) if text == "café"));
    assert!(matches!(&observed[1], StreamEvent::Finished(completion) if completion.content.as_deref() == Some("café")));
    assert_eq!(observed.len(), 2);
}

#[test]
fn configured_tool_id_name_and_argument_fragments_arrive_before_completion() {
    let transport = fragmented(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"q-call\",\"type\":\"function\",\"function\":{\"name\":\"read_\"}}]}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"file\",\"arguments\":\"{\"}}]}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"}\"}}]}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
    );
    let provider = ConfiguredStreamProvider::new(bundle(&spec()), transport, None, timing());
    let mut input = provider_request();
    input.tools.push(ToolSpec {
        name: ToolName::new("read_file").expect("tool"),
        description: "Read".to_owned(),
        input_schema: serde_json::json!({"type":"object"}),
        risk: ToolRisk::ReadOnly,
        permission_target: Default::default(),
        permission_category: None,
    });
    let mut events = futures_executor::block_on(provider.stream(input)).expect("accepted");
    let observed = futures_executor::block_on(async move {
        let mut observed = Vec::new();
        while let Some(event) = events.next().await {
            observed.push(event.expect("valid streamed tool"));
        }
        observed
    });
    assert!(
        matches!(&observed[0], StreamEvent::ToolCallStarted {id, name} if id.as_str() == "q-call" && name.as_str() == "read_file")
    );
    assert!(matches!(&observed[1], StreamEvent::ToolArguments {chunk, ..} if chunk == "{"));
    assert!(matches!(&observed[2], StreamEvent::ToolArguments {chunk, ..} if chunk == "}"));
    assert!(
        matches!(&observed[3], StreamEvent::Finished(completion) if completion.tool_calls[0].arguments_json == "{}")
    );
}

#[test]
fn an_empty_configured_credential_keeps_no_auth_routes_on_the_production_stream() {
    let transport = StalledTransport::new(200);
    let provider =
        ConfiguredStreamProvider::new(bundle(&spec()), transport.clone(), Some(Credential::empty()), timing());
    let events = futures_executor::block_on(provider.stream(provider_request())).expect("no-auth route");
    drop(events);
    assert!(transport.body_dropped.load(Ordering::SeqCst));
}

#[derive(Clone, Default)]
struct PendingHeadTransport {
    entered: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl HttpTransport for PendingHeadTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.entered.store(true, Ordering::SeqCst);
        let _guard = DropFlag(Arc::clone(&self.dropped));
        futures_util::future::pending().await
    }
}

fn assert_pending_head_settles(cancelled: bool, budget: Option<Duration>, elapsed: Duration) {
    let provider = bundle(&spec());
    let transport = PendingHeadTransport::default();
    let mut input = request();
    input.options.deadline = budget;
    let cancel = CancelToken::new();
    let (timing, clock, wake) = wake_timing();
    let mut sink = Observed::default();
    let mut stream = Box::pin(provider.stream(&transport, &timing, &input, None, None, &cancel, None, &mut sink));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(stream.as_mut().poll(&mut context).is_pending());
    assert!(transport.entered.load(Ordering::SeqCst));
    clock.advance(elapsed);
    wake.cancel();
    let expected = if cancelled {
        cancel.cancel();
        ChatStreamError::Cancelled
    } else {
        ChatStreamError::TimedOut
    };
    assert_eq!(stream.as_mut().poll(&mut context), Poll::Ready(Err(expected)));
    assert!(transport.dropped.load(Ordering::SeqCst));
}

#[test]
fn a_configured_response_head_has_a_finite_host_budget() {
    assert_pending_head_settles(false, None, Duration::from_secs(120));
}

#[test]
fn the_callers_budget_can_shorten_the_configured_response_head_wait() {
    assert_pending_head_settles(false, Some(Duration::from_secs(5)), Duration::from_secs(5));
}

#[test]
fn configured_cancellation_wins_when_the_response_head_deadline_also_expires() {
    assert_pending_head_settles(true, Some(Duration::from_secs(5)), Duration::from_secs(5));
}

#[test]
fn a_configured_stream_delivers_text_before_the_body_finishes() {
    let provider = bundle(&spec());
    let transport = StalledTransport::new(200);
    let input = request();
    let cancel = CancelToken::new();
    let timing = timing();
    let mut sink = Observed::default();
    let observed = Arc::clone(&sink.0);
    let mut stream = Box::pin(provider.stream(&transport, &timing, &input, None, None, &cancel, None, &mut sink));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(stream.as_mut().poll(&mut context).is_pending());
    assert!(transport.body_started.load(Ordering::SeqCst));
    assert_eq!(
        *observed.lock().expect("events"),
        ["reasoning:thinking", "content:first"],
        "complete SSE events must be delivered while the next HTTP chunk is pending"
    );
}

fn assert_cancelled_pending_body(status: u16) {
    let provider = bundle(&spec());
    let transport = StalledTransport::new(status);
    let input = request();
    let cancel = CancelToken::new();
    let timing = timing();
    let mut sink = Observed::default();
    let mut stream = Box::pin(provider.stream(&transport, &timing, &input, None, None, &cancel, None, &mut sink));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(stream.as_mut().poll(&mut context).is_pending());
    assert!(transport.body_started.load(Ordering::SeqCst));
    cancel.cancel();
    assert_eq!(
        stream.as_mut().poll(&mut context),
        Poll::Ready(Err(ChatStreamError::Cancelled)),
        "configured requests must stop even when their HTTP body cannot wake"
    );
    assert!(transport.body_dropped.load(Ordering::SeqCst));
}

#[test]
fn a_configured_stream_cancels_while_its_body_is_pending() {
    assert_cancelled_pending_body(200);
}

#[test]
fn a_configured_error_body_cancels_while_its_body_is_pending() {
    assert_cancelled_pending_body(503);
}
