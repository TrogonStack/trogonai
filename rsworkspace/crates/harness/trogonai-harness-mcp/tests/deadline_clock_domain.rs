//! Operation deadlines must not be compared with credential wall time.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use futures_executor::block_on;
use std::future::Future as _;
use std::task::{Context, Poll};
use trogonai_harness_host::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_mcp::contract::PrecommitGuard;
use trogonai_harness_mcp::legacy_http_sse::{ConnectOptions, Connection, Control as SseControl};
use trogonai_harness_mcp::legacy_streamable_http::{Control, InitializeOptions, initialize};
use trogonai_harness_mcp::operation_control::OperationControl;
use trogonai_harness_mcp::streamable_http::{
    EventSinks, PostError, PostOptions, PostSeams, ResponseLimits, StatusAllowances, now_ms, post,
};

struct EpochClock(FixedClock);

impl Clock for EpochClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000) + self.elapsed()
    }

    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

struct NoPrecommit;

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for NoPrecommit {
    type Error = std::convert::Infallible;

    async fn acquire(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn release(&self) {}
}

fn limits() -> ResponseLimits {
    ResponseLimits {
        max_response_bytes: 4096,
        max_event_bytes: 4096,
    }
}

fn modern_options(body: &str) -> PostOptions<'_> {
    PostOptions {
        url: "https://example.test/mcp",
        static_headers: &[],
        request_body: body,
        input_schema_json: None,
        limits: limits(),
        allowances: StatusAllowances::default(),
        sinks: EventSinks {
            progress: None,
            notifications: None,
        },
        long_lived: false,
        control: OperationControl::until(1000, None),
    }
}

const MODERN_REQUEST: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"trogonai","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;

#[test]
fn modern_http_uses_elapsed_deadlines_without_changing_credential_wall_time() {
    let clock = EpochClock(FixedClock::new());
    let timer = FixedTimer::on(clock.0.clone());
    let http = ScriptedTransport::new().answering(ScriptedReply::json(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    assert_eq!(now_ms(&clock), 1_800_000_000_000);
    let response = block_on(post::<NoPrecommit>(
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
        modern_options(MODERN_REQUEST),
        None,
    ));
    assert!(response.is_ok(), "valid elapsed deadline: {response:?}");
    assert_eq!(http.sent().len(), 1);
}

#[test]
fn legacy_http_initialization_uses_the_runtime_elapsed_deadline() {
    let clock = EpochClock(FixedClock::new());
    let timer = FixedTimer::on(clock.0.clone());
    let http = ScriptedTransport::new().answering(
        ScriptedReply::json(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#)
            .header("mcp-session-id", "clock-domain-session"),
    );
    let response = block_on(initialize(
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
        InitializeOptions {
            url: "https://example.test/mcp",
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: limits(),
            control: Control::until(1000),
        },
    ));
    assert!(response.is_ok(), "valid elapsed deadline: {response:?}");
    assert_eq!(http.sent().len(), 1);
}

#[test]
fn legacy_sse_connection_uses_the_runtime_elapsed_deadline() {
    let clock = EpochClock(FixedClock::new());
    let timer = FixedTimer::on(clock.0.clone());
    let http = ScriptedTransport::new().answering(
        ScriptedReply::new(200)
            .header("content-type", "text/event-stream")
            .body(b"event: endpoint\ndata: /messages\n\n"),
    );
    let response = block_on(Connection::connect(
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 4096,
            control: SseControl::until(1000),
        },
    ));
    assert!(response.is_ok(), "valid elapsed deadline: {response:?}");
    assert_eq!(
        response.unwrap().message_endpoint(),
        Some("https://example.test/messages")
    );
}

#[test]
fn an_expired_elapsed_deadline_still_refuses_http_before_dialing() {
    let clock = EpochClock(FixedClock::new());
    clock.0.advance(Duration::from_millis(1000));
    let timer = FixedTimer::on(clock.0.clone());
    let http = ScriptedTransport::new();
    let response = block_on(post::<NoPrecommit>(
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
        modern_options(MODERN_REQUEST),
        None,
    ));
    assert_eq!(response, Err(PostError::McpRequestTimedOut));
    assert!(http.sent().is_empty());
}

#[test]
fn an_expired_sse_connection_never_opens_its_event_stream() {
    let clock = EpochClock(FixedClock::new());
    clock.0.advance(Duration::from_millis(1000));
    let timer = FixedTimer::on(clock.0.clone());
    let http = ScriptedTransport::new().answering(
        ScriptedReply::new(200)
            .header("content-type", "text/event-stream")
            .body(b"event: endpoint\ndata: /messages\n\n"),
    );
    let response = block_on(Connection::connect(
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 4096,
            control: SseControl::until(1000),
        },
    ));
    assert!(matches!(
        response,
        Err(trogonai_harness_mcp::legacy_http_sse::HttpSseError::McpRequestTimedOut)
    ));
    assert!(http.sent().is_empty(), "an expired startup must not dial");
}

struct StalledResponseHead;

#[async_trait::async_trait]
impl trogonai_harness_host::HttpTransport for StalledResponseHead {
    async fn send(
        &self,
        _: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        std::future::pending().await
    }
}

#[test]
fn sse_startup_still_times_out_while_waiting_for_response_headers() {
    assert_stalled_sse_startup_settles(false);
}

#[test]
fn sse_startup_still_cancels_while_waiting_for_response_headers() {
    assert_stalled_sse_startup_settles(true);
}

fn assert_stalled_sse_startup_settles(cancel: bool) {
    let clock = EpochClock(FixedClock::new());
    let timer = FixedTimer::on(clock.0.clone());
    let cancelled = AtomicBool::new(false);
    let http = StalledResponseHead;
    let control = SseControl {
        deadline_ms: 1000,
        cancel_flag: Some(&cancelled),
        lifecycle_cancel_flag: None,
    };
    let mut startup = Box::pin(Connection::connect(
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 4096,
            control,
        },
    ));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(startup.as_mut().poll(&mut context).is_pending());
    if cancel {
        cancelled.store(true, Ordering::Release);
    } else {
        clock.0.advance(Duration::from_millis(1000));
    }
    match startup.as_mut().poll(&mut context) {
        Poll::Ready(Err(trogonai_harness_mcp::legacy_http_sse::HttpSseError::Cancelled)) if cancel => {}
        Poll::Ready(Err(trogonai_harness_mcp::legacy_http_sse::HttpSseError::McpRequestTimedOut)) if !cancel => {}
        result => panic!("stalled startup did not honor its control: {result:?}"),
    }
}
