use super::*;
use std::cell::Cell;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::{HttpResponse, Tracer};

use crate::stdio::build_cancellation;

const DEADLINE_MS: i64 = 1_000;
const HANDSHAKE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#;

fn handshake() -> ScriptedReply {
    ScriptedReply::json(HANDSHAKE).header("mcp-session-id", "rust-session-123")
}

fn sse(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "text/event-stream")
        .body(body.as_bytes())
}

fn limits() -> ResponseLimits {
    ResponseLimits {
        max_response_bytes: 64 * 1024,
        max_event_bytes: 8 * 1024,
    }
}

struct Harness {
    transport: ScriptedTransport,
    timer: FixedTimer,
}

impl Harness {
    fn scripted(transport: ScriptedTransport) -> Self {
        Self {
            transport,
            timer: FixedTimer::on(FixedClock::new()),
        }
    }

    fn seams(&self) -> PostSeams<'_> {
        PostSeams {
            http: &self.transport,
            clock: self.timer.clock(),
            timer: &self.timer,
        }
    }

    fn initialize(&self) -> Result<Initialized, LegacyError> {
        futures_executor::block_on(initialize(
            self.seams(),
            InitializeOptions {
                url: "https://example.test/mcp",
                static_headers: &[],
                request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
                request_id: 1,
                limits: limits(),
                control: Control::until(DEADLINE_MS),
            },
        ))
    }

    fn client(&self) -> Client {
        self.initialize().expect("the handshake succeeds").client
    }

    fn ask(&self, client: &Client) -> Result<String, LegacyError> {
        futures_executor::block_on(client.request(
            self.seams(),
            RequestOptions {
                request_id: 7,
                request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#,
                limits: limits(),
                sinks: RequestSinks::default(),
                control: Control::until(DEADLINE_MS),
                committed: None,
                precommit: None,
            },
        ))
    }
}

#[test]
fn a_handshake_hands_back_a_client_carrying_its_session() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(handshake()));
    let initialized = harness.initialize().expect("the handshake succeeds");
    assert_eq!(initialized.response_body, HANDSHAKE);
    assert_eq!(initialized.client.version(), Version::V20250618);
    assert_eq!(initialized.client.session_id(), Some("rust-session-123".to_owned()));
    assert_eq!(initialized.client.url(), "https://example.test/mcp");

    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, Method::Post);
    assert_eq!(
        sent[0].headers.get("Accept").map(String::as_str),
        Some("application/json, text/event-stream")
    );
    assert_eq!(sent[0].headers.get("MCP-Session-Id"), None);
}

struct WaitingQuestion;

#[async_trait::async_trait(?Send)]
impl ServerRequestRouter for WaitingQuestion {
    fn ready(&self, _frame: &str) -> Result<(), String> {
        Ok(())
    }

    async fn route(&self, _frame: &str) -> Result<Option<String>, String> {
        std::future::pending().await
    }
}

#[test]
fn a_question_wait_accepts_only_its_exact_cancellation_notification() {
    let waiting = ServerRequestWait::new(
        &WaitingQuestion,
        r#"{"jsonrpc":"2.0","id":"question","method":"elicitation/create"}"#.to_owned(),
    )
    .unwrap();
    for frame in [
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"another-question"}}"#,
        r#"{"jsonrpc":"1.0","method":"notifications/cancelled","params":{"requestId":"question"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"notifications/cancelled","params":{"requestId":"question"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#,
    ] {
        assert!(!waiting.cancel_from(frame));
        assert!(!waiting.was_cancelled());
    }
    assert!(
        waiting
            .cancel_from(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"question"}}"#)
    );
    assert!(waiting.was_cancelled());
    let replacement = ServerRequestWait::new(
        &WaitingQuestion,
        r#"{"jsonrpc":"2.0","id":"question","method":"elicitation/create"}"#.to_owned(),
    )
    .unwrap();
    assert!(!replacement.was_cancelled());
}

#[test]
fn an_abandoned_streamed_question_does_not_park_the_http_call() {
    let body = concat!(
        "data: {\"jsonrpc\":\"2.0\",\"id\":\"question\",\"method\":\"elicitation/create\",\"params\":{}}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"another-question\"}}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"question\"}}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n",
    );
    let harness = Harness::scripted(ScriptedTransport::new().answering(handshake()).answering(sse(body)));
    let client = harness.client();
    let result = block_on(client.request(
        harness.seams(),
        RequestOptions {
            request_id: 7,
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
            limits: limits(),
            sinks: RequestSinks {
                server_requests: Some(&WaitingQuestion),
                ..RequestSinks::default()
            },
            control: Control::until(DEADLINE_MS),
            committed: None,
            precommit: None,
        },
    ));
    assert_eq!(result, Ok(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#.to_owned()));
    assert_eq!(
        harness.transport.sent().len(),
        2,
        "an abandoned callback must not send a late answer"
    );
}

struct ConsentedQuestion(AtomicBool);

#[async_trait::async_trait(?Send)]
impl ServerRequestRouter for ConsentedQuestion {
    fn ready(&self, _frame: &str) -> Result<(), String> {
        Ok(())
    }

    async fn route(&self, _frame: &str) -> Result<Option<String>, String> {
        futures_util::future::poll_fn(|_| {
            if self.0.load(Ordering::Acquire) {
                std::task::Poll::Ready(Ok(Some(
                    r#"{"jsonrpc":"2.0","id":"question","result":{"action":"accept"}}"#.to_owned(),
                )))
            } else {
                std::task::Poll::Pending
            }
        })
        .await
    }
}

#[test]
fn a_parent_final_response_waits_for_its_http_question_answer_even_at_eof() {
    let body = concat!(
        "data: {\"jsonrpc\":\"2.0\",\"id\":\"question\",\"method\":\"elicitation/create\",\"params\":{}}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n",
        "data: invalid trailing data\n\n",
    );
    assert_held_http_answer(sse(body));
}

fn assert_held_http_answer(reply: ScriptedReply) {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(reply)
            .answering(ScriptedReply::new(202)),
    );
    let client = harness.client();
    let question = ConsentedQuestion(AtomicBool::new(false));
    let mut request = Box::pin(client.request(
        harness.seams(),
        RequestOptions {
            request_id: 7,
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
            limits: limits(),
            sinks: RequestSinks {
                server_requests: Some(&question),
                ..RequestSinks::default()
            },
            control: Control::until(DEADLINE_MS),
            committed: None,
            precommit: None,
        },
    ));
    assert!(
        request
            .as_mut()
            .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending()
    );
    assert_eq!(harness.transport.sent().len(), 2);
    question.0.store(true, Ordering::Release);
    let result = block_on(request);
    assert_eq!(result, Ok(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#.to_owned()));
    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 3);
    let answer: Value = serde_json::from_slice(sent[2].body.as_ref().unwrap()).unwrap();
    assert_eq!(answer["id"], "question");
    assert_eq!(answer["result"]["action"], "accept");
}

#[test]
fn trailing_body_failures_preserve_known_final_and_live_http_consent() {
    let body = concat!(
        "data: {\"jsonrpc\":\"2.0\",\"id\":\"question\",\"method\":\"elicitation/create\",\"params\":{}}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n",
    );
    assert_held_http_answer(sse(body).disconnected());
    assert_held_http_answer(sse(body).chunks([
        body.as_bytes().to_vec().into(),
        format!("data: {}\n\n", "x".repeat(9 * 1024)).into_bytes().into(),
    ]));
}

struct QuestionLifetime(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for QuestionLifetime {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct HeldQuestion {
    started: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait(?Send)]
impl ServerRequestRouter for HeldQuestion {
    fn ready(&self, _frame: &str) -> Result<(), String> {
        Ok(())
    }

    async fn route(&self, _frame: &str) -> Result<Option<String>, String> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let _lifetime = QuestionLifetime(std::sync::Arc::clone(&self.dropped));
        std::future::pending().await
    }
}

struct ResumptionGuard<'a> {
    transport: &'a ScriptedTransport,
    owner: &'a HeldQuestion,
}

#[async_trait::async_trait]
impl trogonai_harness_host::HttpTransport for ResumptionGuard<'_> {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        if request.method == Method::Get {
            assert_eq!(self.owner.started.load(Ordering::SeqCst), 1);
            assert_eq!(
                self.owner.dropped.load(Ordering::SeqCst),
                0,
                "a resumable EOF must preserve the active question owner"
            );
        }
        trogonai_harness_host::HttpTransport::send(self.transport, request).await
    }
}

#[test]
fn a_resumable_stream_preserves_its_question_until_matching_cancellation() {
    let harness = Harness::scripted(ScriptedTransport::new()
            .answering(handshake())
            .answering(sse("id: question-1\ndata: {\"jsonrpc\":\"2.0\",\"id\":\"question\",\"method\":\"elicitation/create\",\"params\":{}}\n\n"))
            .answering(sse(concat!(
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"question\"}}\n\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n",
            ))));
    let client = harness.client();
    let owner = HeldQuestion {
        started: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        dropped: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let transport = ResumptionGuard {
        transport: &harness.transport,
        owner: &owner,
    };
    let result = block_on(client.request(
        PostSeams {
            http: &transport,
            ..harness.seams()
        },
        RequestOptions {
            request_id: 7,
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
            limits: limits(),
            sinks: RequestSinks {
                server_requests: Some(&owner),
                ..RequestSinks::default()
            },
            control: Control::until(DEADLINE_MS),
            committed: None,
            precommit: None,
        },
    ));
    assert_eq!(result, Ok(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#.to_owned()));
    assert_eq!(owner.dropped.load(Ordering::SeqCst), 1);
    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].method, Method::Get);
    assert_eq!(
        sent[2].headers.get("Last-Event-ID").map(String::as_str),
        Some("question-1")
    );
}

#[test]
fn a_handshake_the_server_will_not_take_carries_its_challenge() {
    let harness = Harness::scripted(
        ScriptedTransport::new().answering(ScriptedReply::new(401).header("www-authenticate", "Bearer realm=\"mcp\"")),
    );
    assert_eq!(
        harness.initialize().err(),
        Some(LegacyError::McpAuthenticationRequired {
            challenge: Some("Bearer realm=\"mcp\"".to_owned()),
        })
    );
}

#[test]
fn a_request_reads_a_plain_json_answer() {
    let answer = r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[]}}"#;
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::json(answer)),
    );
    let client = harness.client();
    assert_eq!(harness.ask(&client).as_deref(), Ok(answer));

    let sent = harness.transport.sent();
    assert_eq!(
        sent[1].headers.get("MCP-Session-Id").map(String::as_str),
        Some("rust-session-123")
    );
    assert_eq!(
        sent[1].headers.get("MCP-Protocol-Version").map(String::as_str),
        Some("2025-06-18")
    );
}

#[test]
fn a_request_reads_its_answer_off_an_event_stream() {
    let answer = r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[]}}"#;
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(sse(&format!("data: {answer}\n\n"))),
    );
    let client = harness.client();
    assert_eq!(harness.ask(&client).as_deref(), Ok(answer));
}

#[test]
fn a_stream_that_closes_early_is_picked_up_where_it_stopped() {
    let answer = r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[]}}"#;
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(sse(
                "id: r-event\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/x\"}\n\n",
            ))
            .answering(sse(&format!("data: {answer}\n\n"))),
    );
    let client = harness.client();
    assert_eq!(harness.ask(&client).as_deref(), Ok(answer));

    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].method, Method::Get);
    assert_eq!(
        sent[2].headers.get("Last-Event-ID").map(String::as_str),
        Some("r-event")
    );
    assert_eq!(
        sent[2].headers.get("Accept").map(String::as_str),
        Some("text/event-stream")
    );
}

#[test]
fn a_stream_that_closes_with_nothing_to_resume_from_is_a_failure() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(sse("data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/x\"}\n\n")),
    );
    let client = harness.client();
    assert_eq!(harness.ask(&client).err(), Some(LegacyError::MissingFinalResponse));
}

#[test]
fn a_redirect_is_never_followed() {
    let harness = Harness::scripted(
        ScriptedTransport::new().answering(ScriptedReply::new(302).header("location", "https://elsewhere.test/")),
    );
    assert_eq!(harness.initialize().err(), Some(LegacyError::RedirectNotAllowed));
    assert_eq!(
        harness.transport.sent()[0].redirects,
        trogonai_harness_host::Redirects::Returned
    );
}

#[test]
fn a_retired_session_is_reported_as_expired() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::new(404)),
    );
    let client = harness.client();
    assert_eq!(harness.ask(&client).err(), Some(LegacyError::McpSessionExpired));

    client.retire_expired_session();
    assert_eq!(client.session_id().as_deref(), Some("rust-session-123"));
    assert!(!client.should_terminate_session());
    assert_eq!(harness.ask(&client).err(), Some(LegacyError::McpConnectionClosed));
}

#[test]
fn a_live_session_would_still_be_deleted_on_teardown() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(handshake()));
    let client = harness.client();
    assert!(client.should_terminate_session());
    client.retire_expired_session();
    assert!(!client.should_terminate_session());
}

#[test]
fn a_cancellation_names_the_request_it_gives_up_on() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::new(202)),
    );
    let client = harness.client();
    block_on(send_cancellation(
        &client,
        harness.seams(),
        "docs",
        7,
        "user cancelled",
        &Tracer::disabled(),
    ));
    let sent = harness.transport.sent();
    let body = sent.last().expect("the cancellation was sent");
    assert_eq!(
        body.body.as_deref(),
        Some(build_cancellation(7, "user cancelled").as_bytes()),
    );
}

#[test]
fn a_cancellation_the_server_refuses_is_still_the_end_of_it() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::new(500)),
    );
    let client = harness.client();
    block_on(send_cancellation(
        &client,
        harness.seams(),
        "docs",
        7,
        "user cancelled",
        &Tracer::disabled(),
    ));
    assert_eq!(harness.transport.remaining(), 0);
}

#[test]
fn a_notification_expects_nothing_but_acceptance() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::new(202))
            .answering(ScriptedReply::new(200)),
    );
    let client = harness.client();
    let told = futures_executor::block_on(client.send_notification(
        harness.seams(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        Control::until(DEADLINE_MS),
    ));
    assert_eq!(told, Ok(()));

    let refused = futures_executor::block_on(client.send_notification(
        harness.seams(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        Control::until(DEADLINE_MS),
    ));
    assert_eq!(refused.err(), Some(LegacyError::UnexpectedHttpStatus));
}

#[derive(Default)]
struct Heard {
    methods: Mutex<Vec<String>>,
}

impl NotificationSink for Heard {
    fn notify(&self, notification: &Value) {
        self.methods
            .lock()
            .expect("sink poisoned")
            .push(notification["method"].as_str().unwrap_or_default().to_owned());
    }
}

#[test]
fn a_listener_routes_what_arrives_and_stops_when_the_stream_does() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(handshake()).answering(sse(
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
    )));
    let client = harness.client();
    let heard = Heard::default();
    let stopped = futures_executor::block_on(client.listen_notifications(
        harness.seams(),
        8 * 1024,
        &heard,
        Control::until(DEADLINE_MS),
    ));
    assert!(matches!(stopped, Err(LegacyError::Transport(_))));
    assert_eq!(
        *heard.methods.lock().expect("sink poisoned"),
        ["notifications/tools/list_changed"]
    );
}

#[test]
fn a_server_that_does_not_hold_a_listener_open_says_so() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::new(405)),
    );
    let client = harness.client();
    let heard = Heard::default();
    let stopped = futures_executor::block_on(client.listen_notifications(
        harness.seams(),
        8 * 1024,
        &heard,
        Control::until(DEADLINE_MS),
    ));
    assert_eq!(stopped.err(), Some(LegacyError::McpNotificationListenerUnsupported));
}

#[test]
fn closing_a_client_retires_its_session() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::new(204)),
    );
    let mut client = harness.client();
    assert_eq!(futures_executor::block_on(client.close(harness.seams())), Ok(()));

    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].method, Method::Delete);
    assert_eq!(
        sent[1].headers.get("MCP-Session-Id").map(String::as_str),
        Some("rust-session-123")
    );
    assert_eq!(harness.ask(&client).err(), Some(LegacyError::McpConnectionClosed));
}

#[derive(Default)]
struct CountingGuard {
    acquisitions: Cell<usize>,
    releases: Cell<usize>,
}

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &CountingGuard {
    type Error = &'static str;

    async fn acquire(&self) -> Result<(), Self::Error> {
        self.acquisitions.set(self.acquisitions.get() + 1);
        Ok(())
    }

    fn release(&self) {
        self.releases.set(self.releases.get() + 1);
    }
}

struct ClosedGuard;

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for ClosedGuard {
    type Error = &'static str;

    async fn acquire(&self) -> Result<(), Self::Error> {
        Err("the tool call was never authorized")
    }

    fn release(&self) {}
}

#[test]
fn the_right_to_publish_is_taken_and_given_back_around_the_request() {
    let answer = r#"{"jsonrpc":"2.0","id":7,"result":{}}"#;
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::json(answer)),
    );
    let client = harness.client();
    let guard = CountingGuard::default();
    let mut precommit = TransportPrecommit::new(&guard);
    let committed = AtomicBool::new(false);
    let answered = futures_executor::block_on(client.request(
        harness.seams(),
        RequestOptions {
            request_id: 7,
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
            limits: limits(),
            sinks: RequestSinks::default(),
            control: Control::until(DEADLINE_MS),
            committed: Some(&committed),
            precommit: Some(&mut precommit),
        },
    ));
    assert_eq!(answered.as_deref(), Ok(answer));
    assert_eq!(guard.acquisitions.get(), 1);
    assert_eq!(guard.releases.get(), 1);
    assert!(!precommit.is_acquired());
    assert!(committed.load(Ordering::Acquire));
}

#[test]
fn a_request_the_guard_refuses_never_goes_out() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(handshake())
            .answering(ScriptedReply::json(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#)),
    );
    let client = harness.client();
    let mut precommit = TransportPrecommit::new(ClosedGuard);
    let refused = futures_executor::block_on(client.request(
        harness.seams(),
        RequestOptions {
            request_id: 7,
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
            limits: limits(),
            sinks: RequestSinks::default(),
            control: Control::until(DEADLINE_MS),
            committed: None,
            precommit: Some(&mut precommit),
        },
    ));
    assert_eq!(
        refused.err(),
        Some(LegacyError::PrecommitRefused(
            "the tool call was never authorized".to_owned()
        ))
    );
    assert_eq!(harness.transport.sent().len(), 1);
}

struct SilentServer;

#[async_trait]
impl trogonai_harness_host::HttpTransport for SilentServer {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        std::future::pending().await
    }
}

#[test]
fn a_request_that_outlives_its_deadline_is_given_up_on() {
    let timer = FixedTimer::on(FixedClock::new());
    let server = SilentServer;
    let seams = PostSeams {
        http: &server,
        clock: timer.clock(),
        timer: &timer,
    };
    let refused = futures_executor::block_on(run_bounded(
        seams,
        OperationOptions {
            method: Method::Post,
            request_id: Some(7),
            request_body: r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#,
            limits: limits(),
            ..OperationOptions::to("https://example.test/mcp", &[], Control::until(DEADLINE_MS))
        },
        None,
    ));
    assert_eq!(refused.err(), Some(LegacyError::McpRequestTimedOut));
}

#[test]
fn a_request_nobody_is_waiting_for_is_cancelled() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(handshake()));
    let cancelled = AtomicBool::new(true);
    let refused = futures_executor::block_on(run_bounded(
        harness.seams(),
        OperationOptions {
            request_id: Some(1),
            limits: limits(),
            ..OperationOptions::to(
                "https://example.test/mcp",
                &[],
                Control {
                    deadline_ms: DEADLINE_MS,
                    deadline_gate: None,
                    cancellation: CancellationSources {
                        caller: Some(&cancelled),
                        runtime: None,
                    },
                },
            )
        },
        None,
    ));
    assert_eq!(refused.err(), Some(LegacyError::Cancelled));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_byte_budget_of_zero_admits_no_answer() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(handshake()));
    let refused = futures_executor::block_on(run_bounded(
        harness.seams(),
        OperationOptions {
            request_id: Some(1),
            limits: ResponseLimits {
                max_response_bytes: 0,
                max_event_bytes: 1,
            },
            ..OperationOptions::to("https://example.test/mcp", &[], Control::until(DEADLINE_MS))
        },
        None,
    ));
    assert_eq!(refused.err(), Some(LegacyError::InvalidResponseLimit));
}

#[test]
fn the_transport_speaks_only_the_three_verbs_it_needs() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let refused = futures_executor::block_on(run_bounded(
        harness.seams(),
        OperationOptions {
            method: Method::Put,
            limits: limits(),
            ..OperationOptions::to("https://example.test/mcp", &[], Control::until(DEADLINE_MS))
        },
        None,
    ));
    assert_eq!(refused.err(), Some(LegacyError::UnsupportedHttpMethod));
}
