//! Direct Responses cancellation covers request setup and rejected response bodies.

use std::collections::BTreeMap;
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use futures_util::task::{ArcWake, waker};
use trogonai_harness_contracts::provider::{EventStream, ProviderError};
use trogonai_harness_gateway::{openai_codex, xai_grok};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};

#[derive(Clone, Copy)]
enum Route {
    Codex,
    Grok,
}

struct Release(Arc<AtomicBool>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct Transport {
    status: Option<u16>,
    eof: bool,
    started: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
}

#[async_trait]
impl HttpTransport for Transport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.started.store(true, Ordering::SeqCst);
        let release = Release(Arc::clone(&self.released));
        match self.status {
            Some(status) => Ok(HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: Box::pin(Body {
                    prefix: Some(Bytes::from_static(b"provider rejected request")),
                    eof: self.eof,
                    _release: release,
                }),
            }),
            None => {
                let _release = release;
                pending().await
            }
        }
    }
}

struct Body {
    prefix: Option<Bytes>,
    eof: bool,
    _release: Release,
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

async fn start(route: Route, transport: &Transport, cancel: &CancelToken) -> Result<EventStream, ProviderError> {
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
}

#[derive(Default)]
struct WakeFlag(AtomicBool);

impl ArcWake for WakeFlag {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        arc_self.0.store(true, Ordering::SeqCst);
    }
}

fn cancellation_wakes_and_releases_request(route: Route, status: Option<u16>) {
    let transport = Transport {
        status,
        eof: false,
        started: Arc::new(AtomicBool::new(false)),
        released: Arc::new(AtomicBool::new(false)),
    };
    let cancel = CancelToken::new();
    let mut request = Box::pin(start(route, &transport, &cancel));
    let wake = Arc::new(WakeFlag::default());
    let task_waker = waker(Arc::clone(&wake));
    let mut context = Context::from_waker(&task_waker);
    assert!(request.as_mut().poll(&mut context).is_pending());
    assert!(transport.started.load(Ordering::SeqCst));
    assert!(!transport.released.load(Ordering::SeqCst));
    wake.0.store(false, Ordering::SeqCst);
    cancel.cancel();
    assert!(
        wake.0.load(Ordering::SeqCst),
        "cancellation must wake a pending request"
    );
    assert!(matches!(
        request.as_mut().poll(&mut context),
        Poll::Ready(Err(ProviderError::Cancelled))
    ));
    assert!(
        transport.released.load(Ordering::SeqCst),
        "cancellation must release the pending send or response body"
    );
}

#[test]
fn codex_cancellation_wakes_a_pending_send() {
    cancellation_wakes_and_releases_request(Route::Codex, None);
}

#[test]
fn grok_cancellation_wakes_a_pending_send() {
    cancellation_wakes_and_releases_request(Route::Grok, None);
}

#[test]
fn codex_cancellation_wakes_a_stalled_error_body() {
    cancellation_wakes_and_releases_request(Route::Codex, Some(503));
}

#[test]
fn grok_cancellation_wakes_a_stalled_error_body() {
    cancellation_wakes_and_releases_request(Route::Grok, Some(503));
}

#[test]
fn already_cancelled_requests_do_not_start_transport_work() {
    for route in [Route::Codex, Route::Grok] {
        let transport = Transport {
            status: None,
            eof: false,
            started: Arc::new(AtomicBool::new(false)),
            released: Arc::new(AtomicBool::new(false)),
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut request = Box::pin(start(route, &transport, &cancel));
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(
            request.as_mut().poll(&mut context),
            Poll::Ready(Err(ProviderError::Cancelled))
        ));
        assert!(!transport.started.load(Ordering::SeqCst));
    }
}

#[test]
fn uncancelled_rejections_keep_their_failure_classification() {
    for route in [Route::Codex, Route::Grok] {
        for status in [400, 401, 429, 503] {
            let transport = Transport {
                status: Some(status),
                eof: true,
                started: Arc::new(AtomicBool::new(false)),
                released: Arc::new(AtomicBool::new(false)),
            };
            let result = futures_executor::block_on(start(route, &transport, &CancelToken::new()));
            match status {
                400 => assert!(matches!(result, Err(ProviderError::BadRequest(_)))),
                401 => assert!(matches!(result, Err(ProviderError::Unauthorized(_)))),
                429 => assert!(matches!(result, Err(ProviderError::RateLimited { .. }))),
                503 => assert!(matches!(result, Err(ProviderError::Upstream { .. }))),
                _ => unreachable!(),
            }
            assert!(transport.released.load(Ordering::SeqCst));
        }
    }
}
