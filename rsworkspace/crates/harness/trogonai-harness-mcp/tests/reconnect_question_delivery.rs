//! Human answers remain deliverable while a server reconnects its event stream.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method};
use trogonai_harness_mcp::legacy_streamable_http::{
    Control, InitializeOptions, RequestOptions, RequestSinks, ServerRequestRouter, initialize,
};
use trogonai_harness_mcp::streamable_http::{PostSeams, ResponseLimits};

struct ReconnectingServer {
    transport: ScriptedTransport,
    reconnecting: AtomicBool,
    answered: AtomicBool,
}

#[async_trait]
impl HttpTransport for ReconnectingServer {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        if request.method == Method::Get {
            self.reconnecting.store(true, Ordering::SeqCst);
            futures_util::future::poll_fn(|cx| {
                if self.answered.load(Ordering::SeqCst) {
                    std::task::Poll::Ready(())
                } else {
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
        } else if request
            .body
            .as_deref()
            .is_some_and(|body| String::from_utf8_lossy(body).contains("question-answer"))
        {
            self.answered.store(true, Ordering::SeqCst);
        }
        self.transport.send(request).await
    }
}

#[async_trait(?Send)]
impl ServerRequestRouter for ReconnectingServer {
    fn ready(&self, _frame: &str) -> Result<(), String> {
        Ok(())
    }

    async fn route(&self, _frame: &str) -> Result<Option<String>, String> {
        futures_util::future::poll_fn(|cx| {
            if self.reconnecting.load(Ordering::SeqCst) {
                std::task::Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        })
        .await;
        Ok(Some(
            r#"{"jsonrpc":"2.0","id":"question","result":{"action":"accept","content":{"answer":"question-answer"}}}"#
                .to_owned(),
        ))
    }
}

#[test]
fn the_human_answer_can_unblock_the_resumed_stream_headers() {
    let streamed = |body: &str| {
        ScriptedReply::new(200)
            .header("content-type", "text/event-stream")
            .body(body.as_bytes())
    };
    let server = ReconnectingServer {
        transport: ScriptedTransport::new()
            .answering(ScriptedReply::json(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#).header("mcp-session-id", "session"))
            .answering(streamed("id: reconnect-1\ndata: {\"jsonrpc\":\"2.0\",\"id\":\"question\",\"method\":\"elicitation/create\",\"params\":{}}\n\n"))
            .answering(ScriptedReply::new(202))
            .answering(streamed("data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n")),
        reconnecting: AtomicBool::new(false),
        answered: AtomicBool::new(false),
    };
    let timer = FixedTimer::on(FixedClock::new());
    let seams = PostSeams {
        http: &server,
        clock: timer.clock(),
        timer: &timer,
    };
    let limits = ResponseLimits {
        max_response_bytes: 64 * 1024,
        max_event_bytes: 8 * 1024,
    };
    let client = futures_executor::block_on(initialize(
        seams,
        InitializeOptions {
            url: "https://example.test/mcp",
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits,
            control: Control::until(1_000),
        },
    ))
    .unwrap()
    .client;
    let result = futures_executor::block_on(client.request(
        seams,
        RequestOptions {
            request_id: 7,
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
            limits,
            sinks: RequestSinks {
                server_requests: Some(&server),
                ..RequestSinks::default()
            },
            control: Control::until(1_000),
            committed: None,
            precommit: None,
        },
    ));
    assert_eq!(result, Ok(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#.to_owned()));
    let sent = server.transport.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[2].method, Method::Post);
    assert_eq!(sent[3].method, Method::Get);
    assert_eq!(
        sent[3].headers.get("Last-Event-ID").map(String::as_str),
        Some("reconnect-1")
    );
    assert!(server.answered.load(Ordering::SeqCst));
}
