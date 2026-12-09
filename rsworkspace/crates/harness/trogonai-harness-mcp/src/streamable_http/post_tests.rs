use super::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};

const DEADLINE_MS: i64 = 1_000;

struct OpenGuard {
    acquisitions: Cell<usize>,
    releases: Cell<usize>,
    refusal: Option<&'static str>,
}

impl OpenGuard {
    fn open() -> Self {
        Self {
            acquisitions: Cell::new(0),
            releases: Cell::new(0),
            refusal: None,
        }
    }

    fn refusing(reason: &'static str) -> Self {
        Self {
            acquisitions: Cell::new(0),
            releases: Cell::new(0),
            refusal: Some(reason),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &OpenGuard {
    type Error = &'static str;

    async fn acquire(&self) -> Result<(), Self::Error> {
        if let Some(reason) = self.refusal {
            return Err(reason);
        }
        self.acquisitions.set(self.acquisitions.get() + 1);
        Ok(())
    }

    fn release(&self) {
        self.releases.set(self.releases.get() + 1);
    }
}

fn unguarded() -> Option<&'static mut TransportPrecommit<&'static OpenGuard>> {
    None
}

fn request_body(method: &str, extra: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"{PROTOCOL_VERSION}","io.modelcontextprotocol/clientInfo":{{"name":"trogonai","version":"1"}},"io.modelcontextprotocol/clientCapabilities":{{}}}}{extra}}}}}"#
    )
}

struct Harness {
    transport: ScriptedTransport,
    timer: FixedTimer,
    cancelled: AtomicBool,
}

impl Harness {
    fn answering(reply: ScriptedReply) -> Self {
        Self::scripted(ScriptedTransport::new().answering(reply))
    }

    fn scripted(transport: ScriptedTransport) -> Self {
        Self {
            transport,
            timer: FixedTimer::on(FixedClock::new()),
            cancelled: AtomicBool::new(false),
        }
    }

    fn seams(&self) -> PostSeams<'_> {
        PostSeams {
            http: &self.transport,
            clock: self.timer.clock(),
            timer: &self.timer,
        }
    }

    fn options<'call>(&'call self, body: &'call str) -> PostOptions<'call> {
        PostOptions {
            url: "https://example.test/mcp",
            static_headers: &[],
            request_body: body,
            input_schema_json: None,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 8 * 1024,
            },
            allowances: StatusAllowances::default(),
            sinks: EventSinks {
                progress: None,
                notifications: None,
            },
            long_lived: false,
            control: OperationControl::until(DEADLINE_MS, Some(&self.cancelled)),
        }
    }

    fn run(&self, options: PostOptions<'_>) -> Result<PostResponse, PostError> {
        futures_executor::block_on(post(self.seams(), options, unguarded()))
    }
}

fn answered(status: u16, body: &str) -> ScriptedReply {
    ScriptedReply::new(status)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

#[test]
fn a_request_carries_what_the_protocol_requires() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let body = request_body("tools/list", "");
    let answer = harness.run(harness.options(&body)).expect("the server answered");
    assert_eq!(answer.body, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);

    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, trogonai_harness_host::Method::Post);
    assert_eq!(sent[0].redirects, trogonai_harness_host::Redirects::Returned);
    assert_eq!(
        sent[0].headers.get("MCP-Protocol-Version").map(String::as_str),
        Some(PROTOCOL_VERSION)
    );
    assert_eq!(
        sent[0].headers.get("Mcp-Method").map(String::as_str),
        Some("tools/list")
    );
    assert_eq!(
        sent[0].headers.get("Accept").map(String::as_str),
        Some("application/json, text/event-stream")
    );
}

#[test]
fn a_tool_call_puts_its_annotated_arguments_on_the_wire() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let body = request_body("tools/call", r#","name":"read","arguments":{"trace":"abc"}"#);
    let mut options = harness.options(&body);
    options.input_schema_json = Some(r#"{"properties":{"trace":{"type":"string","x-mcp-header":"Trace"}}}"#);
    harness.run(options).expect("the server answered");

    let sent = harness.transport.sent();
    assert_eq!(sent[0].headers.get("Mcp-Param-Trace").map(String::as_str), Some("abc"));
    assert_eq!(sent[0].headers.get("Mcp-Name").map(String::as_str), Some("read"));
}

#[test]
fn a_schema_belongs_with_a_tool_call_and_nowhere_else() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));

    let call = request_body("tools/call", r#","name":"read","arguments":{}"#);
    assert_eq!(
        harness.run(harness.options(&call)),
        Err(PostError::MissingToolInputSchema)
    );

    let listing = request_body("tools/list", "");
    let mut options = harness.options(&listing);
    options.input_schema_json = Some(r#"{"properties":{}}"#);
    assert_eq!(harness.run(options), Err(PostError::UnexpectedToolInputSchema));

    assert!(harness.transport.sent().is_empty());
}

#[test]
fn an_address_a_token_cannot_travel_to_is_refused_before_anything_is_dialled() {
    let harness = Harness::answering(answered(200, "{}"));
    let body = request_body("tools/list", "");
    let mut options = harness.options(&body);
    options.url = "http://example.test:8080/mcp";
    assert_eq!(harness.run(options), Err(PostError::Endpoint(EndpointError::Insecure)));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_ceiling_of_zero_would_refuse_every_answer() {
    let harness = Harness::answering(answered(200, "{}"));
    let body = request_body("tools/list", "");
    let mut options = harness.options(&body);
    options.limits.max_response_bytes = 0;
    assert_eq!(harness.run(options), Err(PostError::InvalidResponseLimit));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn an_answer_to_another_request_is_refused() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":9,"result":{}}"#));
    let body = request_body("tools/list", "");
    assert_eq!(
        harness.run(harness.options(&body)),
        Err(PostError::Response(ResponseError::MismatchedResponseId))
    );
}

#[test]
fn somewhere_else_to_look_is_not_an_answer() {
    let harness = Harness::answering(ScriptedReply::new(302).header("location", "https://elsewhere.test/"));
    let body = request_body("tools/list", "");
    assert_eq!(harness.run(harness.options(&body)), Err(PostError::RedirectNotAllowed));
}

#[test]
fn a_refused_credential_comes_back_as_the_refusal_it_was() {
    let unauthorized = Harness::answering(ScriptedReply::new(401).header("www-authenticate", r#"Bearer realm="mcp""#));
    let body = request_body("tools/list", "");
    let answer = unauthorized
        .run(unauthorized.options(&body))
        .expect("a refusal is an answer");
    assert_eq!(answer.auth_rejection, AuthRejection::Unauthorized);
    assert_eq!(answer.www_authenticate.as_deref(), Some(r#"Bearer realm="mcp""#));
    assert!(answer.body.is_empty());

    let scoped =
        Harness::answering(ScriptedReply::new(403).header("www-authenticate", r#"Bearer error="insufficient_scope""#));
    let answer = scoped.run(scoped.options(&body)).expect("a refusal is an answer");
    assert_eq!(answer.auth_rejection, AuthRejection::InsufficientScope);
}

#[test]
fn a_plain_refusal_is_not_an_authentication_problem() {
    let harness = Harness::answering(ScriptedReply::new(403));
    let body = request_body("tools/list", "");
    assert_eq!(
        harness.run(harness.options(&body)),
        Err(PostError::UnexpectedHttpStatus)
    );
}

#[test]
fn a_rejected_version_is_only_an_answer_while_negotiating() {
    let body = request_body("tools/list", "");

    let refused = Harness::answering(answered(400, r#"{"jsonrpc":"2.0","id":1,"error":{}}"#));
    assert_eq!(
        refused.run(refused.options(&body)),
        Err(PostError::UnexpectedHttpStatus)
    );

    let negotiating = Harness::answering(answered(400, r#"{"jsonrpc":"2.0","id":1,"error":{}}"#));
    let mut options = negotiating.options(&body);
    options.allowances.version_error = true;
    let answer = negotiating.run(options).expect("the refusal is an answer");
    assert!(answer.version_error);
}

fn discovering(harness: &Harness, body: &str) -> Result<PostResponse, PostError> {
    let mut options = harness.options(body);
    options.allowances.version_error = true;
    options.allowances.discovery_mismatch = true;
    harness.run(options)
}

#[test]
fn a_discovery_refusal_that_is_not_a_modern_error_marks_a_legacy_server() {
    // The 2026-07-28 Streamable HTTP binding: on 400, fall back to
    // `initialize` unless the body is a recognized modern JSON-RPC error.
    let probe = request_body("server/discover", "");
    let legacy_refusals = [
        // The Python SDK (FastMCP included) names no request it could match.
        answered(
            400,
            r#"{"jsonrpc":"2.0","id":"server-error","error":{"code":-32600,"message":"Bad Request: Missing session ID"}}"#,
        ),
        answered(
            400,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"Invalid Request"}}"#,
        ),
        answered(
            400,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"Session expired"}}"#,
        ),
        ScriptedReply::new(400)
            .header("content-type", "text/html")
            .body(b"<h1>Bad Request</h1>"),
        ScriptedReply::new(400)
            .header("content-type", "text/plain")
            .body(b"Invalid or missing session ID"),
        ScriptedReply::new(400),
    ];
    for reply in legacy_refusals {
        let harness = Harness::answering(reply);
        let answer = discovering(&harness, &probe).expect("a legacy refusal is an answer");
        assert!(answer.discovery_mismatch_status, "{answer:?}");
        assert!(!answer.version_error);
    }
}

#[test]
fn a_modern_discovery_refusal_stays_modern() {
    let probe = request_body("server/discover", "");
    let unsupported = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2025-11-25"],"requested":"2026-07-28"}}}"#;
    let harness = Harness::answering(answered(400, unsupported));
    let answer = discovering(&harness, &probe).expect("a modern refusal is an answer");
    assert!(answer.version_error);
    assert!(!answer.discovery_mismatch_status);
    assert_eq!(answer.body, unsupported);
}

#[test]
fn nothing_at_the_address_is_only_an_answer_while_discovering() {
    let body = request_body("tools/list", "");
    for status in [404, 405] {
        let harness = Harness::answering(ScriptedReply::new(status));
        assert_eq!(
            harness.run(harness.options(&body)),
            Err(PostError::UnexpectedHttpStatus)
        );

        let discovering = Harness::answering(ScriptedReply::new(status));
        let mut options = discovering.options(&body);
        options.allowances.discovery_mismatch = true;
        let answer = discovering.run(options).expect("the miss is an answer");
        assert!(answer.discovery_mismatch_status);
        assert!(answer.body.is_empty());
    }
}

#[test]
fn an_answer_this_transport_cannot_read_is_refused() {
    let body = request_body("tools/list", "");

    let encoded =
        Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).header("content-encoding", "gzip"));
    assert_eq!(
        encoded.run(encoded.options(&body)),
        Err(PostError::UnsupportedContentEncoding)
    );

    let untyped = Harness::answering(ScriptedReply::new(200).body(b"{}"));
    assert_eq!(untyped.run(untyped.options(&body)), Err(PostError::MissingContentType));

    let mistyped = Harness::answering(ScriptedReply::new(200).header("content-type", "text/plain"));
    assert_eq!(
        mistyped.run(mistyped.options(&body)),
        Err(PostError::UnsupportedContentType)
    );
}

#[test]
fn an_answer_past_the_ceiling_is_refused() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let body = request_body("tools/list", "");
    let mut options = harness.options(&body);
    options.limits.max_response_bytes = 4;
    assert_eq!(harness.run(options), Err(PostError::ResponseTooLarge));
}

fn sse(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "text/event-stream")
        .body(body.as_bytes())
}

#[derive(Default)]
struct Watcher {
    progress: Cell<usize>,
    notifications: Cell<usize>,
}

impl ProgressSink for Watcher {
    fn report(&self, _update: &Progress) {
        self.progress.set(self.progress.get() + 1);
    }
}

impl NotificationSink for Watcher {
    fn notify(&self, _notification: &Value) {
        self.notifications.set(self.notifications.get() + 1);
    }
}

#[test]
fn a_streamed_answer_arrives_after_whatever_the_server_said_on_the_way() {
    let stream = concat!(
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progressToken\":1,\"progress\":0.5}}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n",
    );
    let harness = Harness::answering(sse(stream));
    let body = request_body("tools/list", "");
    let watcher = Watcher::default();
    let mut options = harness.options(&body);
    options.sinks = EventSinks {
        progress: Some(&watcher),
        notifications: Some(&watcher),
    };
    let answer = harness.run(options).expect("the answer arrived");
    assert_eq!(answer.body, r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#);
    assert_eq!(watcher.notifications.get(), 1);
    assert_eq!(watcher.progress.get(), 1);
}

#[test]
fn a_stream_that_never_carries_the_answer_is_refused() {
    let harness = Harness::answering(sse(
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n",
    ));
    let body = request_body("tools/list", "");
    assert_eq!(
        harness.run(harness.options(&body)),
        Err(PostError::MissingFinalResponse)
    );
}

#[test]
fn the_right_to_publish_is_taken_and_given_back_exactly_once() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let body = request_body("tools/list", "");
    let guard = OpenGuard::open();
    let mut precommit = TransportPrecommit::new(&guard);
    futures_executor::block_on(post(harness.seams(), harness.options(&body), Some(&mut precommit)))
        .expect("the server answered");
    assert_eq!(guard.acquisitions.get(), 1);
    assert_eq!(guard.releases.get(), 1);
    assert!(!precommit.is_acquired());
}

#[test]
fn a_refused_right_to_publish_stops_the_request() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let body = request_body("tools/list", "");
    let guard = OpenGuard::refusing("the view moved on");
    let mut precommit = TransportPrecommit::new(&guard);
    let outcome = futures_executor::block_on(post(harness.seams(), harness.options(&body), Some(&mut precommit)));
    assert_eq!(
        outcome,
        Err(PostError::PrecommitRefused("the view moved on".to_owned()))
    );
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_request_somebody_already_gave_up_on_never_reaches_the_server() {
    let harness = Harness::answering(answered(200, "{}"));
    harness.cancelled.store(true, Ordering::Release);
    let body = request_body("tools/list", "");
    assert_eq!(harness.run(harness.options(&body)), Err(PostError::Cancelled));
    assert!(harness.transport.sent().is_empty());
}

struct SilentServer;

#[async_trait::async_trait]
impl HttpTransport for SilentServer {
    async fn send(&self, _request: HttpRequest) -> Result<trogonai_harness_host::HttpResponse, HttpError> {
        std::future::pending().await
    }
}

#[test]
fn a_server_that_says_nothing_runs_out_of_time() {
    let silent = SilentServer;
    let timer = FixedTimer::on(FixedClock::new());
    let cancelled = AtomicBool::new(false);
    let body = request_body("tools/list", "");
    let seams = PostSeams {
        http: &silent,
        clock: timer.clock(),
        timer: &timer,
    };
    let options = PostOptions {
        url: "https://example.test/mcp",
        static_headers: &[],
        request_body: &body,
        input_schema_json: None,
        limits: ResponseLimits {
            max_response_bytes: 1024,
            max_event_bytes: 1024,
        },
        allowances: StatusAllowances::default(),
        sinks: EventSinks {
            progress: None,
            notifications: None,
        },
        long_lived: false,
        control: OperationControl::until(50, Some(&cancelled)),
    };
    assert_eq!(
        futures_executor::block_on(post(seams, options, unguarded())),
        Err(PostError::McpRequestTimedOut)
    );
}
