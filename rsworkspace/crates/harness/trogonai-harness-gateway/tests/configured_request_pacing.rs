#![allow(clippy::expect_used)]
//! A configured provider spaces the requests a process sends it, however many provider instances the process built
//! for it: by the interval its settings declare, and by what it learned from the provider's own rate limits.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestOptions, StreamProvider, ToolChoice,
};
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming, ToolChoiceMode, bundle,
};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::{Message, ModelId};

const INTERVAL: Duration = Duration::from_secs(3);

/// The longest wait this timer completes. A request races its response head
/// against a two-minute bound; completing that sleep would time the request
/// out, so only waits as short as a pacing interval move the clock.
const SHORT_WAIT: Duration = Duration::from_secs(10);

const ANSWER: &str = concat!(
    "data: {\"id\":\"gen\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"gen\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

/// Completes a short wait by moving the clock, and leaves a long one pending.
struct ShortWaits(FixedClock);

#[async_trait]
impl Timer for ShortWaits {
    async fn sleep(&self, duration: Duration) {
        if duration > SHORT_WAIT {
            futures_util::future::pending::<()>().await;
        }
        self.0.advance(duration);
    }
}

/// One scripted response head.
#[derive(Clone)]
struct Head {
    status: u16,
    retry_after: Option<&'static str>,
}

impl Head {
    const OK: Self = Self {
        status: 200,
        retry_after: None,
    };
    const TOO_SOON: Self = Self {
        status: 429,
        retry_after: None,
    };
}

/// Answers each request with the next scripted head, then with 200s, and
/// records the wall-clock time each was sent at.
#[derive(Clone)]
struct Recording {
    clock: FixedClock,
    sent_at: Arc<Mutex<Vec<SystemTime>>>,
    script: Arc<Mutex<Vec<Head>>>,
}

#[async_trait]
impl HttpTransport for Recording {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.sent_at.lock().expect("sent").push(self.clock.now());
        let head = {
            let mut script = self.script.lock().expect("script");
            if script.is_empty() { Head::OK } else { script.remove(0) }
        };
        let mut headers = BTreeMap::new();
        if let Some(seconds) = head.retry_after {
            headers.insert("retry-after".to_owned(), seconds.to_owned());
        }
        let body: &'static str = if head.status == 200 {
            ANSWER
        } else {
            r#"{"error":{"message":"Rate limit exceeded"}}"#
        };
        Ok(HttpResponse {
            status: head.status,
            headers,
            body: Box::pin(stream::iter([Ok(Bytes::from_static(body.as_bytes()))])),
        })
    }
}

/// A provider spec with its own binding identity: the schedule is shared by
/// the whole process, so tests that shared one would pace each other.
fn spec(identity: u8, interval: Option<Duration>) -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: interval,
        session_header: None,
        id: "router".to_owned(),
        base_url: "https://router.example/api/v1".to_owned(),
        auth: ConfiguredAuth::None,
        protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [identity; 32],
        model_metadata: Vec::new(),
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("router/free").expect("model"),
        messages: vec![Message::system("instructions"), Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

struct Harness {
    clock: FixedClock,
    transport: Recording,
}

impl Harness {
    fn new() -> Self {
        Self::scripted(Vec::new())
    }

    fn scripted(script: Vec<Head>) -> Self {
        let clock = FixedClock::new();
        clock.advance(Duration::from_secs(1_800_000_000));
        let transport = Recording {
            clock: clock.clone(),
            sent_at: Arc::default(),
            script: Arc::new(Mutex::new(script)),
        };
        Self { clock, transport }
    }

    /// Sends one request and reports whether the provider accepted it.
    fn attempt(&self, spec: &ConfiguredProviderSpec) -> Result<(), ProviderError> {
        futures_executor::block_on(async {
            let mut events = self.provider(spec).stream(request()).await?;
            while let Some(event) = events.next().await {
                event?;
            }
            Ok(())
        })
    }

    /// A fresh provider instance for `spec`, as each part of a process builds
    /// its own.
    fn provider(&self, spec: &ConfiguredProviderSpec) -> ConfiguredStreamProvider<Recording> {
        let timing =
            ConfiguredStreamTiming::new(Arc::new(self.clock.clone()), Arc::new(ShortWaits(self.clock.clone())));
        ConfiguredStreamProvider::new(bundle(spec), self.transport.clone(), None, timing)
    }

    fn complete_one(&self, spec: &ConfiguredProviderSpec) {
        futures_executor::block_on(async {
            let mut events = self.provider(spec).stream(request()).await.expect("stream opens");
            while let Some(event) = events.next().await {
                event.expect("event");
            }
        });
    }

    fn gaps(&self) -> Vec<Duration> {
        let sent = self.transport.sent_at.lock().expect("sent");
        sent.windows(2)
            .map(|pair| pair[1].duration_since(pair[0]).expect("in order"))
            .collect()
    }
}

#[test]
fn requests_to_a_paced_provider_are_sent_one_interval_apart_across_provider_instances() {
    let harness = Harness::new();
    let paced = spec(101, Some(INTERVAL));
    for _ in 0..3 {
        harness.complete_one(&paced);
    }
    assert_eq!(harness.gaps(), [INTERVAL, INTERVAL]);
}

#[test]
fn a_request_after_the_interval_has_passed_is_sent_at_once() {
    let harness = Harness::new();
    let paced = spec(102, Some(INTERVAL));
    harness.complete_one(&paced);
    harness.clock.advance(INTERVAL * 2);
    harness.complete_one(&paced);
    assert_eq!(harness.gaps(), [INTERVAL * 2]);
}

#[test]
fn an_unpaced_provider_sends_without_waiting() {
    let harness = Harness::new();
    let unpaced = spec(103, None);
    harness.complete_one(&unpaced);
    harness.complete_one(&unpaced);
    assert_eq!(harness.gaps(), [Duration::ZERO]);
}

#[test]
fn a_request_cancelled_while_it_waits_its_turn_is_never_sent() {
    let harness = Harness::new();
    let paced = spec(104, Some(INTERVAL));
    harness.complete_one(&paced);

    // A timer that never completes holds the second request in its wait.
    let cancel = CancelToken::new();
    let timing = ConfiguredStreamTiming::new(
        Arc::new(harness.clock.clone()),
        Arc::new(ShortWaits(harness.clock.clone())),
    );
    let waiting = ConfiguredStreamTiming::new(Arc::clone(&timing.clock), Arc::new(Never));
    let provider = ConfiguredStreamProvider::new(bundle(&paced), harness.transport.clone(), None, waiting)
        .stopped_by(cancel.clone());
    let mut opening = Box::pin(provider.stream(request()));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(opening.as_mut().poll(&mut context).is_pending());
    cancel.cancel();
    assert!(matches!(
        opening.as_mut().poll(&mut context),
        Poll::Ready(Err(ProviderError::Cancelled))
    ));
    assert_eq!(harness.transport.sent_at.lock().expect("sent").len(), 1);
}

struct Never;

#[async_trait]
impl Timer for Never {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending::<()>().await;
    }
}

#[test]
fn a_429_head_paces_the_next_request_without_any_setting() {
    let harness = Harness::scripted(vec![Head::TOO_SOON]);
    let unconfigured = spec(105, None);
    assert!(matches!(
        harness.attempt(&unconfigured),
        Err(ProviderError::RateLimited { .. })
    ));
    for _ in 0..3 {
        harness.attempt(&unconfigured).expect("accepted");
    }
    let gaps = harness.gaps();
    assert!(
        gaps.iter().all(|gap| !gap.is_zero()),
        "after a refusal every request waits its turn: {gaps:?}"
    );
    // Each reservation fixes the slot after it with the spacing in force at
    // the time, so an acceptance relaxes the gap one request later.
    assert!(
        gaps[2] < gaps[1],
        "each acceptance relaxes the spacing it learned: {gaps:?}"
    );
}

#[test]
fn a_quota_window_refusal_does_not_teach_pacing() {
    let harness = Harness::scripted(vec![Head {
        status: 429,
        retry_after: Some("86400"),
    }]);
    let unconfigured = spec(106, None);
    assert!(harness.attempt(&unconfigured).is_err());
    harness.attempt(&unconfigured).expect("accepted");
    harness.attempt(&unconfigured).expect("accepted");
    assert_eq!(harness.gaps(), [Duration::ZERO, Duration::ZERO]);
}
