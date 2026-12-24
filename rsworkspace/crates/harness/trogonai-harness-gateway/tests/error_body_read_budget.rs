//! Error diagnostics stop consuming transport once their admitted bytes arrive.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use futures_util::task::noop_waker;
use trogonai_harness_contracts::provider::{EventStream, ProviderError};
use trogonai_harness_gateway::{openai_codex, read_error_body, xai_grok};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};

#[derive(Clone, Copy)]
enum Route {
    Codex,
    Grok,
}

impl Route {
    fn limit(self) -> usize {
        match self {
            Self::Codex => openai_codex::MAX_ERROR_BODY_BYTES,
            Self::Grok => xai_grok::MAX_ERROR_BODY_BYTES,
        }
    }
}

struct Body {
    chunks: VecDeque<Result<Bytes, HttpError>>,
    eof: bool,
    polls: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
}

impl Stream for Body {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        match self.chunks.pop_front() {
            Some(chunk) => Poll::Ready(Some(chunk)),
            None if self.eof => Poll::Ready(None),
            None => Poll::Pending,
        }
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

struct Transport {
    prefix: Bytes,
    eof: bool,
    polls: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
}

#[async_trait]
impl HttpTransport for Transport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 401,
            headers: BTreeMap::new(),
            body: Box::pin(Body {
                chunks: VecDeque::from([Ok(self.prefix.clone())]),
                eof: self.eof,
                polls: Arc::clone(&self.polls),
                released: Arc::clone(&self.released),
            }),
        })
    }
}

async fn start(route: Route, transport: &Transport) -> Result<EventStream, ProviderError> {
    let cancel = CancelToken::new();
    match route {
        Route::Codex => {
            openai_codex::stream_prepared(
                transport,
                "{}",
                &openai_codex::CodexRequestAuth::default(),
                None,
                None,
                &cancel,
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
                &cancel,
                None,
            )
            .await
        }
    }
}

fn bounded_refusal(route: Route) {
    for extra in [0, 127] {
        let transport = Transport {
            prefix: Bytes::from(vec![b'x'; route.limit() + extra]),
            eof: false,
            polls: Arc::new(AtomicUsize::new(0)),
            released: Arc::new(AtomicBool::new(false)),
        };
        let mut request = Box::pin(start(route, &transport));
        let waker = noop_waker();
        let mut context = Context::from_waker(&waker);
        assert!(
            matches!(
                request.as_mut().poll(&mut context),
                Poll::Ready(Err(ProviderError::Unauthorized(_)))
            ),
            "a filled diagnostic budget must settle without another body read"
        );
        assert_eq!(transport.polls.load(Ordering::SeqCst), 1);
        assert!(transport.released.load(Ordering::SeqCst));
    }
}

#[test]
fn codex_error_body_limit_finishes_without_another_transport_poll() {
    bounded_refusal(Route::Codex);
}

#[test]
fn grok_error_body_limit_finishes_without_another_transport_poll() {
    bounded_refusal(Route::Grok);
}

fn body(chunks: &[&'static [u8]], eof: bool) -> Body {
    Body {
        chunks: chunks.iter().map(|chunk| Ok(Bytes::from_static(chunk))).collect(),
        eof,
        polls: Arc::new(AtomicUsize::new(0)),
        released: Arc::new(AtomicBool::new(false)),
    }
}

#[test]
fn zero_error_body_budget_releases_stream_without_polling() {
    let body = body(&[], false);
    let polls = Arc::clone(&body.polls);
    let released = Arc::clone(&body.released);
    let mut read = Box::pin(read_error_body(Box::pin(body), 0));
    let waker = noop_waker();
    let mut context = Context::from_waker(&waker);
    assert!(matches!(read.as_mut().poll(&mut context), Poll::Ready(text) if text.is_empty()));
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn split_error_body_stops_exactly_at_budget() {
    let body = body(&[b"abc", b"def"], false);
    let polls = Arc::clone(&body.polls);
    let released = Arc::clone(&body.released);
    let mut read = Box::pin(read_error_body(Box::pin(body), 6));
    let waker = noop_waker();
    let mut context = Context::from_waker(&waker);
    assert!(matches!(read.as_mut().poll(&mut context), Poll::Ready(text) if text == "abcdef"));
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn short_error_body_preserves_diagnostic_and_http_classification() {
    for route in [Route::Codex, Route::Grok] {
        let transport = Transport {
            prefix: Bytes::from_static(br#"{"error":{"message":"bounded diagnostic"}}"#),
            eof: true,
            polls: Arc::new(AtomicUsize::new(0)),
            released: Arc::new(AtomicBool::new(false)),
        };
        let mut request = Box::pin(start(route, &transport));
        let waker = noop_waker();
        let mut context = Context::from_waker(&waker);
        assert!(matches!(
            request.as_mut().poll(&mut context),
            Poll::Ready(Err(ProviderError::Unauthorized(text))) if text.contains("bounded diagnostic")
        ));
        assert_eq!(transport.polls.load(Ordering::SeqCst), 2);
        assert!(transport.released.load(Ordering::SeqCst));
    }
}

#[test]
fn body_transport_failure_preserves_collected_prefix() {
    let mut body = body(&[b"partial diagnostic"], true);
    body.chunks.push_back(Err(HttpError::StreamStalled));
    let polls = Arc::clone(&body.polls);
    let released = Arc::clone(&body.released);
    assert_eq!(
        futures_executor::block_on(read_error_body(Box::pin(body), 128)),
        "partial diagnostic"
    );
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    assert!(released.load(Ordering::SeqCst));
}
