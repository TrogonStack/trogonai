#![allow(clippy::expect_used)]
//! Direct Responses routes finish and cancel without waiting for HTTP EOF.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use futures_util::task::{ArcWake, waker};
use trogonai_harness_contracts::provider::{Delivery, EventStream, NetworkFailureCause, ProviderError, StreamEvent};
use trogonai_harness_gateway::{openai_codex, xai_grok};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_types::FinishReason;

const TEXT: &str = "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hello\"}\n\n";
const COMPLETED: &str = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"message-a\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}]}}\n\n";

#[derive(Clone, Copy)]
enum Route {
    Codex,
    Grok,
}

struct Transport {
    prefix: &'static str,
    eof: bool,
    dropped: Arc<AtomicBool>,
}

#[async_trait]
impl HttpTransport for Transport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(Body {
                prefix: Some(Bytes::from_static(self.prefix.as_bytes())),
                eof: self.eof,
                dropped: Arc::clone(&self.dropped),
            }),
        })
    }
}

struct Body {
    prefix: Option<Bytes>,
    eof: bool,
    dropped: Arc<AtomicBool>,
}

impl Stream for Body {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.prefix.take() {
            Some(bytes) => Poll::Ready(Some(Ok(bytes))),
            None if self.eof => Poll::Ready(None),
            None => Poll::Pending,
        }
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

fn stream(route: Route, transport: &Transport, cancel: &CancelToken) -> EventStream {
    futures_executor::block_on(async {
        match route {
            Route::Codex => {
                openai_codex::stream_prepared(
                    transport,
                    "{}",
                    &openai_codex::CodexRequestAuth::default(),
                    None,
                    None,
                    cancel,
                    openai_codex::CodexLimits::default(),
                    None,
                )
                .await
            }
            Route::Grok => {
                xai_grok::stream_prepared(
                    transport,
                    "grok-test",
                    "{}",
                    &xai_grok::GrokRequestAuth::default(),
                    None,
                    None,
                    None,
                    cancel,
                    None,
                )
                .await
            }
        }
        .expect("accepted transport")
    })
}

#[derive(Default)]
struct WakeFlag(AtomicBool);

impl ArcWake for WakeFlag {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        arc_self.0.store(true, Ordering::SeqCst);
    }
}

fn cancellation_wakes_a_blocked_read(route: Route) {
    let dropped = Arc::new(AtomicBool::new(false));
    let transport = Transport {
        prefix: TEXT,
        eof: false,
        dropped: Arc::clone(&dropped),
    };
    let cancel = CancelToken::new();
    let mut events = stream(route, &transport, &cancel);
    let wake = Arc::new(WakeFlag::default());
    let task_waker = waker(Arc::clone(&wake));
    let mut context = Context::from_waker(&task_waker);
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Ok(StreamEvent::Content(text)))) if text == "hello"
    ));
    assert!(events.as_mut().poll_next(&mut context).is_pending());
    wake.0.store(false, Ordering::SeqCst);
    cancel.cancel();
    assert!(wake.0.load(Ordering::SeqCst), "cancellation must wake the read");
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Err(ProviderError::Cancelled)))
    ));
    assert!(dropped.load(Ordering::SeqCst));
    assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
}

fn terminal_output_finishes_before_eof(route: Route) {
    let dropped = Arc::new(AtomicBool::new(false));
    let transport = Transport {
        prefix: COMPLETED,
        eof: false,
        dropped: Arc::clone(&dropped),
    };
    let mut events = stream(route, &transport, &CancelToken::new());
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Ok(StreamEvent::Content(text)))) if text == "hello"
    ));
    assert!(
        matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Ok(StreamEvent::Finished(completion))))
                if completion.content.as_deref() == Some("hello")
        ),
        "terminal response must finish while the HTTP body stays open"
    );
    assert!(dropped.load(Ordering::SeqCst));
    assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
}

fn truncated_eof_is_not_success(route: Route) {
    let transport = Transport {
        prefix: TEXT,
        eof: true,
        dropped: Arc::new(AtomicBool::new(false)),
    };
    let mut events = stream(route, &transport, &CancelToken::new());
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Ok(StreamEvent::Content(_))))
    ));
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Err(ProviderError::Transport { failure, .. })))
            if failure.cause == NetworkFailureCause::TransportInterrupted && failure.delivery == Delivery::PossiblySent
    ));
    assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
}

#[test]
fn codex_cancellation_wakes_a_blocked_read() {
    cancellation_wakes_a_blocked_read(Route::Codex);
}

#[test]
fn grok_cancellation_wakes_a_blocked_read() {
    cancellation_wakes_a_blocked_read(Route::Grok);
}

#[test]
fn codex_terminal_output_finishes_before_eof() {
    terminal_output_finishes_before_eof(Route::Codex);
}

#[test]
fn grok_terminal_output_finishes_before_eof() {
    terminal_output_finishes_before_eof(Route::Grok);
}

#[test]
fn codex_truncated_eof_is_not_success() {
    truncated_eof_is_not_success(Route::Codex);
}

#[test]
fn grok_truncated_eof_is_not_success() {
    truncated_eof_is_not_success(Route::Grok);
}

#[test]
fn provider_failure_finishes_with_error_status_before_eof() {
    for route in [Route::Codex, Route::Grok] {
        let dropped = Arc::new(AtomicBool::new(false));
        let transport = Transport {
            prefix: "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"upstream failure\"}}}\n\n",
            eof: false,
            dropped: Arc::clone(&dropped),
        };
        let mut events = stream(route, &transport, &CancelToken::new());
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Ok(StreamEvent::Finished(completion))))
                if completion.finish_reason == Some(FinishReason::ProviderError)
        ));
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
    }
}

#[test]
fn a_done_sentinel_without_a_terminal_response_is_an_error_before_eof() {
    for route in [Route::Codex, Route::Grok] {
        let dropped = Arc::new(AtomicBool::new(false));
        let transport = Transport {
            prefix: "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hello\"}\n\ndata: [DONE]\n\n",
            eof: false,
            dropped: Arc::clone(&dropped),
        };
        let mut events = stream(route, &transport, &CancelToken::new());
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Ok(StreamEvent::Content(text)))) if text == "hello"
        ));
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Err(ProviderError::Transport { failure, .. })))
                if failure.cause == NetworkFailureCause::TransportInterrupted
        ));
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
    }
}

#[test]
fn cancellation_rejects_a_queued_completion() {
    for route in [Route::Codex, Route::Grok] {
        let transport = Transport {
            prefix: COMPLETED,
            eof: false,
            dropped: Arc::new(AtomicBool::new(false)),
        };
        let cancel = CancelToken::new();
        let mut events = stream(route, &transport, &cancel);
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Ok(StreamEvent::Content(_))))
        ));
        cancel.cancel();
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Err(ProviderError::Cancelled)))
        ));
        assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
    }
}

fn accepted_text_precedes_a_later_parser_error_in_the_same_chunk(route: Route) {
    let dropped = Arc::new(AtomicBool::new(false));
    let transport = Transport {
        prefix: "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hello\"}\n\ndata: not-json\n\n",
        eof: false,
        dropped: Arc::clone(&dropped),
    };
    let mut events = stream(route, &transport, &CancelToken::new());
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Ok(StreamEvent::Content(text)))) if text == "hello"
    ));
    assert!(matches!(
        events.as_mut().poll_next(&mut context),
        Poll::Ready(Some(Err(ProviderError::Malformed(_))))
    ));
    assert!(dropped.load(Ordering::SeqCst));
    assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
}

#[test]
fn codex_accepted_text_precedes_a_later_parser_error_in_the_same_chunk() {
    accepted_text_precedes_a_later_parser_error_in_the_same_chunk(Route::Codex);
}

#[test]
fn grok_accepted_text_precedes_a_later_parser_error_in_the_same_chunk() {
    accepted_text_precedes_a_later_parser_error_in_the_same_chunk(Route::Grok);
}

#[test]
fn malformed_terminal_callbacks_are_not_released_after_accepted_text() {
    for route in [Route::Codex, Route::Grok] {
        let dropped = Arc::new(AtomicBool::new(false));
        let transport = Transport {
            prefix: concat!(
                "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hello\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[",
                "{\"type\":\"message\",\"id\":\"message-a\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]},",
                "{\"type\":\"message\",\"id\":\"message-b\",\"content\":[{\"type\":\"output_text\",\"text\":\"unvalidated\"}]},{\"type\":\"function_call\"}]}}\n\n"
            ),
            eof: false,
            dropped: Arc::clone(&dropped),
        };
        let mut events = stream(route, &transport, &CancelToken::new());
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Ok(StreamEvent::Content(text)))) if text == "hello"
        ));
        assert!(matches!(
            events.as_mut().poll_next(&mut context),
            Poll::Ready(Some(Err(ProviderError::Malformed(_))))
        ));
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(events.as_mut().poll_next(&mut context), Poll::Ready(None)));
    }
}
