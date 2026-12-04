use super::*;

use std::cell::RefCell;
use std::sync::atomic::Ordering;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};

const DEADLINE_MS: i64 = 1_000;
const RESPONSE: &str = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";

struct Harness {
    transport: ScriptedTransport,
    timer: FixedTimer,
}

impl Harness {
    fn new(transport: ScriptedTransport) -> Self {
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
}

#[derive(Default)]
struct Recorder {
    seen: RefCell<Vec<String>>,
}

impl NotificationSink for Recorder {
    fn notify(&self, notification: &Value) {
        self.seen.borrow_mut().push(notification.to_string());
    }
}

struct ClosedGate;

#[async_trait::async_trait(?Send)]
impl PrecommitHandle for ClosedGate {
    async fn acquire_now(&mut self) -> Result<(), String> {
        Err("the server is retiring".to_owned())
    }

    fn release_now(&mut self) {}
}

fn sse(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "text/event-stream")
        .body(body.as_bytes())
}

fn body_of(chunks: &[&'static str]) -> ResponseBody {
    let items: Vec<Result<_, HttpError>> = chunks.iter().map(|chunk| Ok((*chunk).into())).collect();
    Box::pin(futures_util::stream::iter(items))
}

fn ready_connection(body: ResponseBody) -> Connection {
    Connection {
        discovery_url: "https://example.test/sse".to_owned(),
        static_headers: Vec::new(),
        state: ConnectionState::Running,
        endpoint: Some("https://example.test/messages".to_owned()),
        startup_failure: None,
        reader_failure: None,
        auth_challenge: None,
        max_event_bytes: 4096,
        pending: BTreeMap::new(),
        parser: legacy_sse::Parser::init(0, 4096, 0),
        body,
    }
}

fn asking<'call>(request_id: u64, max_frame_bytes: usize) -> RequestOptions<'call> {
    RequestOptions {
        request_id,
        body: "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}",
        max_frame_bytes,
        control: Control::until(DEADLINE_MS),
        notifications: None,
        precommit: None,
    }
}

#[test]
fn an_endpoint_event_resolves_against_the_address_the_stream_was_opened_on() {
    assert_eq!(
        resolve_message_endpoint("https://example.test/events/sse", "../messages?session=one")
            .expect("a same-origin relative endpoint resolves"),
        "https://example.test/messages?session=one"
    );
    assert_eq!(
        resolve_message_endpoint("http://127.0.0.1:4321/sse", "http://127.0.0.1:4321/messages")
            .expect("a same-origin absolute endpoint resolves"),
        "http://127.0.0.1:4321/messages"
    );
    assert_eq!(
        resolve_message_endpoint("https://example.test/sse", "https://other.test/messages"),
        Err(HttpSseError::CrossOriginSseEndpoint)
    );
}

#[test]
fn an_endpoint_event_that_names_nothing_is_refused() {
    assert_eq!(
        resolve_message_endpoint("https://example.test/sse", ""),
        Err(HttpSseError::InvalidSseEndpointEvent)
    );
    let sprawling = "x".repeat(MAX_ENDPOINT_EVENT_BYTES + 1);
    assert_eq!(
        resolve_message_endpoint("https://example.test/sse", &sprawling),
        Err(HttpSseError::InvalidSseEndpointEvent)
    );
}

#[test]
fn a_cancellation_says_exactly_which_request_and_why() {
    assert_eq!(
        build_cancellation(17, "user \"cancel\""),
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":17,\"reason\":\"user \\\"cancel\\\"\"}}"
    );
}

#[test]
fn only_the_2024_protocol_version_is_accepted_from_a_server() {
    assert_eq!(
        validate_initialize_response("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2024-11-05\"}}"),
        Ok(())
    );
    assert_eq!(
        validate_initialize_response("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}"),
        Err(HttpSseError::McpUnsupportedProtocolVersion)
    );
    assert_eq!(
        validate_initialize_response("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\"}}"),
        Err(HttpSseError::McpUnsupportedProtocolVersion)
    );
    assert_eq!(
        validate_initialize_response("{\"jsonrpc\":\"2.0\",\"id\":1}"),
        Err(HttpSseError::McpNoResult)
    );
}

#[test]
fn a_content_type_is_an_event_stream_whatever_it_says_after_the_semicolon() {
    assert!(is_event_stream("text/event-stream"));
    assert!(is_event_stream(" TEXT/Event-Stream ; charset=utf-8"));
    assert!(!is_event_stream("application/json"));
}

#[test]
fn an_address_reaches_the_port_its_scheme_implies() {
    let secure = uri::parse("https://example.test/sse").expect("a URL parses");
    let plain = uri::parse("http://example.test/sse").expect("a URL parses");
    let named = uri::parse("http://example.test:8080/sse").expect("a URL parses");
    assert_eq!(effective_port(&secure), Some(443));
    assert_eq!(effective_port(&plain), Some(80));
    assert_eq!(effective_port(&named), Some(8080));
}

#[test]
fn opening_waits_for_the_server_to_say_where_messages_go() {
    let harness = Harness::new(ScriptedTransport::new().answering(sse("event: endpoint\ndata: /messages\n\n")));
    let connection = block_on(Connection::connect(
        harness.seams(),
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 4096,
            control: Control::until(DEADLINE_MS),
        },
    ))
    .expect("the stream names a message endpoint");
    assert!(connection.is_running());
    assert_eq!(connection.message_endpoint(), Some("https://example.test/messages"));
    assert_eq!(connection.reader_finish_reason(), None);
}

#[test]
fn opening_a_stream_the_server_wants_credentials_for_carries_the_challenge_back() {
    let harness = Harness::new(
        ScriptedTransport::new().answering(ScriptedReply::new(401).header("www-authenticate", "Bearer realm=\"x\"")),
    );
    let opened = block_on(Connection::connect(
        harness.seams(),
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 4096,
            control: Control::until(DEADLINE_MS),
        },
    ));
    assert_eq!(
        opened.err(),
        Some(HttpSseError::McpAuthenticationRequired {
            challenge: Some("Bearer realm=\"x\"".to_owned())
        })
    );
}

#[test]
fn a_stream_that_is_not_an_event_stream_is_not_opened() {
    let harness = Harness::new(ScriptedTransport::new().answering(ScriptedReply::json("{}")));
    let opened = block_on(Connection::connect(
        harness.seams(),
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 4096,
            control: Control::until(DEADLINE_MS),
        },
    ));
    assert_eq!(opened.err(), Some(HttpSseError::UnsupportedContentType));
}

#[test]
fn an_event_ceiling_of_zero_admits_no_stream_at_all() {
    let harness = Harness::new(ScriptedTransport::new());
    let opened = block_on(Connection::connect(
        harness.seams(),
        ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 0,
            control: Control::until(DEADLINE_MS),
        },
    ));
    assert_eq!(opened.err(), Some(HttpSseError::InvalidResponseLimit));
    assert_eq!(harness.transport.sent().len(), 0);
}

#[test]
fn an_answer_comes_back_down_the_stream_rather_than_on_the_request() {
    let harness = Harness::new(ScriptedTransport::new().answering(ScriptedReply::new(202)));
    let mut connection = ready_connection(body_of(&[RESPONSE]));
    let answer = block_on(connection.request(harness.seams(), asking(1, 4096))).expect("the stream carries the answer");
    assert_eq!(answer, "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}");
    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://example.test/messages");
}

#[test]
fn an_answer_bigger_than_the_caller_allows_is_refused_rather_than_handed_over() {
    let harness = Harness::new(ScriptedTransport::new().answering(ScriptedReply::new(202)));
    let mut connection = ready_connection(body_of(&[RESPONSE]));
    let answer = block_on(connection.request(harness.seams(), asking(1, 8)));
    assert_eq!(answer.err(), Some(HttpSseError::McpResponseFrameTooLarge));
}

#[test]
fn a_stream_that_ends_before_the_answer_fails_whoever_was_waiting() {
    let harness = Harness::new(ScriptedTransport::new().answering(ScriptedReply::new(202)));
    let mut connection = ready_connection(body_of(&[]));
    let answer = block_on(connection.request(harness.seams(), asking(1, 4096)));
    assert_eq!(answer.err(), Some(HttpSseError::McpConnectionClosed));
    assert_eq!(connection.reader_finish_reason(), Some(ReaderFinishReason::Closed));
}

#[test]
fn a_server_that_will_not_take_the_message_is_reported_as_it_answered() {
    let harness = Harness::new(ScriptedTransport::new().answering(ScriptedReply::new(500)));
    let mut connection = ready_connection(body_of(&[RESPONSE]));
    let answer = block_on(connection.request(harness.seams(), asking(1, 4096)));
    assert_eq!(answer.err(), Some(HttpSseError::UnexpectedHttpStatus));
}

#[test]
fn two_requests_may_not_share_one_id() {
    let mut connection = ready_connection(body_of(&[]));
    assert_eq!(connection.register_pending(4), Ok(()));
    assert_eq!(connection.register_pending(4), Err(HttpSseError::McpDuplicateRequestId));
}

#[test]
fn a_ceiling_of_zero_admits_no_answer_at_all() {
    let harness = Harness::new(ScriptedTransport::new());
    let mut connection = ready_connection(body_of(&[]));
    let answer = block_on(connection.request(harness.seams(), asking(1, 0)));
    assert_eq!(answer.err(), Some(HttpSseError::InvalidResponseLimit));
    assert_eq!(harness.transport.sent().len(), 0);
}

#[test]
fn a_request_refused_the_right_to_publish_never_reaches_the_server() {
    let harness = Harness::new(ScriptedTransport::new().answering(ScriptedReply::new(202)));
    let mut connection = ready_connection(body_of(&[RESPONSE]));
    let mut gate = ClosedGate;
    let mut options = asking(1, 4096);
    options.precommit = Some(&mut gate);
    let answer = block_on(connection.request(harness.seams(), options));
    assert_eq!(
        answer.err(),
        Some(HttpSseError::PrecommitRefused("the server is retiring".to_owned()))
    );
    assert_eq!(harness.transport.sent().len(), 0);
}

#[test]
fn a_caller_that_has_given_up_is_not_sent_anywhere() {
    let harness = Harness::new(ScriptedTransport::new());
    let mut connection = ready_connection(body_of(&[]));
    let flag = AtomicBool::new(true);
    let mut options = asking(1, 4096);
    options.control = Control {
        deadline_ms: DEADLINE_MS,
        cancel_flag: Some(&flag),
        lifecycle_cancel_flag: None,
    };
    let answer = block_on(connection.request(harness.seams(), options));
    assert_eq!(answer.err(), Some(HttpSseError::Cancelled));
    assert_eq!(harness.transport.sent().len(), 0);
}

#[test]
fn a_request_that_went_out_and_then_ran_out_of_time_is_taken_back() {
    let harness = Harness::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(202))
            .answering(ScriptedReply::new(202)),
    );
    let silent: ResponseBody = Box::pin(futures_util::stream::pending());
    let mut connection = ready_connection(silent);
    let answer = block_on(connection.request(harness.seams(), asking(1, 4096)));
    assert_eq!(answer.err(), Some(HttpSseError::McpRequestTimedOut));
    let sent = harness.transport.sent();
    assert_eq!(sent.len(), 2);
    let cancellation = sent[1]
        .body
        .as_ref()
        .map(|body| String::from_utf8_lossy(body).into_owned())
        .unwrap_or_default();
    assert_eq!(cancellation, build_cancellation(1, "McpRequestTimedOut"));
}

#[test]
fn a_notification_reaches_the_sink_the_caller_handed_in() {
    let harness = Harness::new(ScriptedTransport::new());
    let mut connection = ready_connection(body_of(&[
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n",
    ]));
    let recorder = Recorder::default();
    let pumped = block_on(connection.pump_notifications(harness.seams(), &recorder, Control::until(DEADLINE_MS)));
    assert_eq!(pumped.err(), Some(HttpSseError::McpConnectionClosed));
    assert_eq!(recorder.seen.borrow().len(), 1);
    assert!(recorder.seen.borrow()[0].contains("notifications/message"));
}

#[test]
fn a_closed_connection_says_so_and_carries_nothing_more() {
    let harness = Harness::new(ScriptedTransport::new());
    let mut connection = ready_connection(body_of(&[RESPONSE]));
    connection.close();
    assert!(!connection.is_running());
    assert_eq!(connection.reader_finish_reason(), Some(ReaderFinishReason::Closed));
    let answer = block_on(connection.request(harness.seams(), asking(1, 4096)));
    assert_eq!(answer.err(), Some(HttpSseError::McpConnectionClosed));
}

#[test]
fn a_server_that_wants_credentials_for_a_message_is_remembered() {
    let harness =
        Harness::new(ScriptedTransport::new().answering(ScriptedReply::new(401).header("www-authenticate", "Bearer")));
    let mut connection = ready_connection(body_of(&[RESPONSE]));
    let answer = block_on(connection.request(harness.seams(), asking(1, 4096)));
    assert_eq!(
        answer.err(),
        Some(HttpSseError::McpAuthenticationRequired {
            challenge: Some("Bearer".to_owned())
        })
    );
    assert_eq!(connection.auth_challenge(), Some("Bearer".to_owned()));
}

#[test]
fn a_flag_nobody_set_leaves_the_control_alone() {
    let flag = AtomicBool::new(false);
    let control = Control {
        deadline_ms: DEADLINE_MS,
        cancel_flag: Some(&flag),
        lifecycle_cancel_flag: None,
    };
    assert_eq!(control.check(0), Ok(()));
    assert_eq!(control.check(DEADLINE_MS), Err(HttpSseError::McpRequestTimedOut));
    flag.store(true, Ordering::Release);
    assert_eq!(control.check(0), Err(HttpSseError::Cancelled));
}
