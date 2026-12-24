#![allow(clippy::expect_used, clippy::panic)]
//! A response body that goes silent ends as a stalled stream instead of waiting forever.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use trogonai_harness_contracts::provider::{
    Delivery, EventStream, NetworkFailure, NetworkFailureCause, ProviderError, ProviderRequest, RequestOptions,
    StreamEvent, StreamProvider, ToolChoice,
};
use trogonai_harness_gateway::openai_codex::CodexStreamProvider;
use trogonai_harness_gateway::xai_grok::GrokStreamProvider;
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming, StallWindow,
    ToolChoiceMode, bundle, openai_codex, xai_grok,
};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::{Credential, CredentialSource, Message, ModelId};

const CHAT_DELTA: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
const CHAT_FINISH: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
const RESPONSES_DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hi\"}\n\n";
const RESPONSES_FINISH: &str = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"message-a\",\"content\":[{\"type\":\"output_text\",\"text\":\"hihihihihihihihihihihihi\"}]}]}}\n\n";
const WINDOW: Duration = Duration::from_secs(600);
const TRICKLE_GAP: Duration = Duration::from_secs(100);
const TRICKLE_EVENTS: usize = 12;

/// Hands out `chunks`, moving the clock by `gap` before each, then stays silent.
struct SlowBody {
    chunks: std::vec::IntoIter<&'static str>,
    gap: Duration,
    clock: FixedClock,
}

impl Stream for SlowBody {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.chunks.next() {
            Some(chunk) => {
                self.clock.advance(self.gap);
                Poll::Ready(Some(Ok(Bytes::from_static(chunk.as_bytes()))))
            }
            None => Poll::Pending,
        }
    }
}

#[derive(Clone)]
struct SlowTransport {
    chunks: Vec<&'static str>,
    gap: Duration,
    clock: FixedClock,
}

#[async_trait]
impl HttpTransport for SlowTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(SlowBody {
                chunks: self.chunks.clone().into_iter(),
                gap: self.gap,
                clock: self.clock.clone(),
            }),
        })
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

fn provider_request(deadline: Option<Duration>) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("model").expect("model"),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions {
            deadline,
            ..RequestOptions::default()
        },
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

fn is_stalled(item: &Result<StreamEvent, ProviderError>) -> bool {
    matches!(
        item,
        Err(ProviderError::Transport {
            failure: NetworkFailure {
                cause: NetworkFailureCause::StreamStalled,
                delivery: Delivery::PossiblySent,
            },
            ..
        })
    )
}

/// Sleeps until the test wakes it, so time only moves when the test moves it.
struct WakeTimer(CancelToken);

#[async_trait]
impl Timer for WakeTimer {
    async fn sleep(&self, _: Duration) {
        self.0.cancelled().await;
    }
}

#[derive(Clone, Copy, Debug)]
enum Route {
    Configured,
    Codex,
    Grok,
}

const ROUTES: [Route; 3] = [Route::Configured, Route::Codex, Route::Grok];

impl Route {
    fn delta(self) -> &'static str {
        match self {
            Self::Configured => CHAT_DELTA,
            Self::Codex | Self::Grok => RESPONSES_DELTA,
        }
    }

    fn finish(self) -> &'static str {
        match self {
            Self::Configured => CHAT_FINISH,
            Self::Codex | Self::Grok => RESPONSES_FINISH,
        }
    }
}

struct Harness {
    events: EventStream,
    clock: FixedClock,
    wake: CancelToken,
    cancel: CancelToken,
}

impl Harness {
    fn open(route: Route, chunks: Vec<&'static str>, gap: Duration, deadline: Option<Duration>) -> Self {
        let clock = FixedClock::new();
        let wake = CancelToken::new();
        let cancel = CancelToken::new();
        let transport = SlowTransport {
            chunks,
            gap,
            clock: clock.clone(),
        };
        let events = match route {
            Route::Configured => {
                let timing = ConfiguredStreamTiming::new(Arc::new(clock.clone()), Arc::new(WakeTimer(wake.clone())));
                let provider =
                    ConfiguredStreamProvider::new(bundle(&spec()), transport, None, timing).stopped_by(cancel.clone());
                futures_executor::block_on(provider.stream(provider_request(deadline)))
            }
            Route::Codex => {
                let provider = CodexStreamProvider::new(
                    transport,
                    Credential::new("fixture").expect("credential"),
                    CredentialSource::HostManaged,
                )
                .with_stall_window(window(&clock, &wake));
                futures_executor::block_on(provider.stream(provider_request(deadline)))
            }
            Route::Grok => {
                let provider = GrokStreamProvider::new(
                    transport,
                    Credential::new("fixture").expect("credential"),
                    CredentialSource::HostManaged,
                )
                .with_stall_window(window(&clock, &wake));
                futures_executor::block_on(provider.stream(provider_request(deadline)))
            }
        }
        .expect("accepted");
        Self {
            events,
            clock,
            wake,
            cancel,
        }
    }

    fn poll(&mut self) -> Poll<Option<Result<StreamEvent, ProviderError>>> {
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        self.events.as_mut().poll_next(&mut context)
    }

    fn silence_passes(&self, elapsed: Duration) {
        self.clock.advance(elapsed);
        self.wake.cancel();
    }
}

fn window(clock: &FixedClock, wake: &CancelToken) -> StallWindow {
    StallWindow::for_agent_stream(Arc::new(clock.clone()), Arc::new(WakeTimer(wake.clone())))
}

#[test]
fn a_silent_body_without_a_caller_deadline_ends_as_a_stalled_stream() {
    for route in ROUTES {
        let mut harness = Harness::open(route, vec![route.delta()], Duration::ZERO, None);
        assert!(
            matches!(harness.poll(), Poll::Ready(Some(Ok(StreamEvent::Content(_))))),
            "{route:?}"
        );
        assert!(harness.poll().is_pending(), "{route:?}");
        harness.silence_passes(WINDOW);
        let Poll::Ready(Some(outcome)) = harness.poll() else {
            panic!("{route:?}: a silent body must end the stream once the window has passed");
        };
        assert!(is_stalled(&outcome), "{route:?}: {outcome:?}");
        assert!(matches!(harness.poll(), Poll::Ready(None)), "{route:?}");
    }
}

#[test]
fn a_steady_trickle_longer_than_the_window_is_not_a_stall() {
    for route in ROUTES {
        let mut chunks = vec![route.delta(); TRICKLE_EVENTS];
        chunks.push(route.finish());
        let mut harness = Harness::open(route, chunks, TRICKLE_GAP, None);
        let mut finished = false;
        for _ in 0..=TRICKLE_EVENTS {
            match harness.poll() {
                Poll::Ready(Some(Ok(StreamEvent::Finished(_)))) => finished = true,
                Poll::Ready(Some(Ok(_))) => {}
                other => panic!("{route:?}: the trickle must keep flowing, got {other:?}"),
            }
        }
        assert!(finished, "{route:?}");
        assert!(harness.clock.elapsed() > WINDOW * 2, "{route:?}");
    }
}

#[test]
fn cancellation_wins_over_the_stall_window_on_a_configured_route() {
    let mut harness = Harness::open(Route::Configured, vec![CHAT_DELTA], Duration::ZERO, None);
    assert!(matches!(harness.poll(), Poll::Ready(Some(Ok(_)))));
    assert!(harness.poll().is_pending());
    harness.cancel.cancel();
    harness.silence_passes(WINDOW);
    assert!(matches!(
        harness.poll(),
        Poll::Ready(Some(Err(ProviderError::Cancelled)))
    ));
}

#[test]
fn cancellation_wins_over_the_stall_window_on_direct_responses_routes() {
    for route in [Route::Codex, Route::Grok] {
        let clock = FixedClock::new();
        let wake = CancelToken::new();
        let cancel = CancelToken::new();
        let transport = SlowTransport {
            chunks: vec![RESPONSES_DELTA],
            gap: Duration::ZERO,
            clock: clock.clone(),
        };
        let stall = Some(window(&clock, &wake));
        let mut events = futures_executor::block_on(async {
            match route {
                Route::Codex => {
                    openai_codex::stream_prepared_watched(
                        &transport,
                        "{}",
                        &openai_codex::CodexRequestAuth::default(),
                        None,
                        None,
                        &cancel,
                        openai_codex::CodexLimits::default(),
                        None,
                        stall,
                    )
                    .await
                }
                _ => {
                    xai_grok::stream_prepared_watched(
                        &transport,
                        "grok-test",
                        "{}",
                        &xai_grok::GrokRequestAuth::default(),
                        None,
                        None,
                        None,
                        &cancel,
                        None,
                        stall,
                    )
                    .await
                }
            }
        })
        .expect("accepted");
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Ok(_)))
        ));
        assert!(events.as_mut().poll_next(&mut context).is_pending());
        cancel.cancel();
        clock.advance(WINDOW);
        wake.cancel();
        assert!(
            matches!(
                events.as_mut().poll_next(&mut context),
                Poll::Ready(Some(Err(ProviderError::Cancelled)))
            ),
            "{route:?}"
        );
    }
}

#[test]
fn a_caller_deadline_replaces_the_stall_window() {
    for route in ROUTES {
        let mut harness = Harness::open(
            route,
            vec![route.delta()],
            Duration::ZERO,
            Some(Duration::from_secs(10)),
        );
        assert!(matches!(harness.poll(), Poll::Ready(Some(Ok(_)))), "{route:?}");
        assert!(harness.poll().is_pending(), "{route:?}");
        harness.silence_passes(WINDOW);
        match (route, harness.poll()) {
            (Route::Configured, Poll::Ready(Some(Err(error)))) => {
                assert!(!is_stalled(&Err(error)), "the caller's deadline ends it first");
            }
            (Route::Codex | Route::Grok, Poll::Pending) => {}
            (route, other) => panic!("{route:?}: unexpected {other:?}"),
        }
    }
}

#[derive(Clone)]
struct SilentHeadTransport;

#[async_trait]
impl HttpTransport for SilentHeadTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        futures_util::future::pending().await
    }
}

#[test]
fn a_response_head_that_never_arrives_ends_the_direct_responses_request() {
    for route in [Route::Codex, Route::Grok] {
        let clock = FixedClock::new();
        let wake = CancelToken::new();
        let credential = Credential::new("fixture").expect("credential");
        let mut open: Pin<Box<dyn Future<Output = Result<EventStream, ProviderError>>>> = match route {
            Route::Codex => {
                let provider = Arc::new(
                    CodexStreamProvider::new(SilentHeadTransport, credential, CredentialSource::HostManaged)
                        .with_stall_window(window(&clock, &wake)),
                );
                Box::pin(async move { provider.stream(provider_request(None)).await })
            }
            _ => {
                let provider = Arc::new(
                    GrokStreamProvider::new(SilentHeadTransport, credential, CredentialSource::HostManaged)
                        .with_stall_window(window(&clock, &wake)),
                );
                Box::pin(async move { provider.stream(provider_request(None)).await })
            }
        };
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(open.as_mut().poll(&mut context).is_pending(), "{route:?}");
        wake.cancel();
        assert!(
            matches!(
                open.as_mut().poll(&mut context),
                Poll::Ready(Err(ProviderError::Transport {
                    failure: NetworkFailure {
                        cause: NetworkFailureCause::TransportInterrupted,
                        delivery: Delivery::PossiblySent,
                    },
                    ..
                }))
            ),
            "{route:?}"
        );
    }
}
