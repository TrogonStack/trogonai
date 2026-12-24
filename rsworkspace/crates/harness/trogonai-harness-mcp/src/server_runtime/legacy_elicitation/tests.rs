use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};

use super::*;
use crate::call_result::InputRequired;
use crate::contract::ServerConfig;
use crate::legacy_streamable_http::{InitializeOptions, initialize};
use crate::protocol_negotiation::LEGACY_2025_11_PROTOCOL_VERSION;
use crate::runtime::RuntimeError;
use crate::streamable_http::ResponseLimits;

struct Runtime {
    capabilities: Capabilities,
    generation: Cell<u64>,
    retiring: AtomicBool,
    windows: Cell<Vec<(String, u64)>>,
    next_window: Cell<u64>,
    closed: Cell<Vec<u64>>,
    registered: Cell<Vec<(Option<u64>, Vec<String>)>>,
    routed: Cell<Vec<Value>>,
    refusing: bool,
}

impl Runtime {
    fn offering(capabilities: Capabilities) -> Self {
        Self {
            capabilities,
            generation: Cell::new(3),
            retiring: AtomicBool::new(false),
            windows: Cell::new(Vec::new()),
            next_window: Cell::new(9),
            closed: Cell::new(Vec::new()),
            registered: Cell::new(Vec::new()),
            routed: Cell::new(Vec::new()),
            refusing: false,
        }
    }

    fn everything() -> Self {
        Self::offering(Capabilities { form: true, url: true })
    }

    fn opened(&self) -> Vec<(String, u64)> {
        let opened = self.windows.take();
        self.windows.set(opened.clone());
        opened
    }

    fn closed(&self) -> Vec<u64> {
        let closed = self.closed.take();
        self.closed.set(closed.clone());
        closed
    }
}

impl LegacyElicitationHost for Runtime {
    fn legacy_elicitation_capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn url_runtime_generation(&self) -> u64 {
        self.generation.get()
    }

    fn retirement_flag(&self) -> &AtomicBool {
        &self.retiring
    }

    fn begin_completion_window(
        &self,
        source: &NotificationSource<'_>,
        runtime_generation: u64,
    ) -> Result<u64, RegisterError> {
        if self.refusing {
            return Err(RegisterError::LimitExceeded);
        }
        let mut opened = self.windows.take();
        opened.push((source.server_name.to_owned(), runtime_generation));
        self.windows.set(opened);
        let window = self.next_window.get();
        self.next_window.set(window + 1);
        Ok(window)
    }

    fn end_completion_window(&self, _source: &NotificationSource<'_>, _runtime_generation: u64, window: u64) {
        let mut closed = self.closed.take();
        closed.push(window);
        self.closed.set(closed);
    }

    fn register_completion_candidates(
        &self,
        _source: &NotificationSource<'_>,
        _runtime_generation: u64,
        window: Option<u64>,
        ids: &[&str],
    ) -> Result<(), RegisterError> {
        if self.refusing {
            return Err(RegisterError::LimitExceeded);
        }
        let mut registered = self.registered.take();
        registered.push((window, ids.iter().map(|id| (*id).to_owned()).collect()));
        self.registered.set(registered);
        Ok(())
    }

    fn route_completion_notification(&self, _source: &NotificationSource<'_>, notification: &Value) {
        let mut routed = self.routed.take();
        routed.push(notification.clone());
        self.routed.set(routed);
    }
}

struct Person;

#[async_trait::async_trait(?Send)]
impl InputResponder for Person {
    fn capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: true }
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        Ok("{}".to_owned())
    }
}

struct FormOnly;

#[async_trait::async_trait(?Send)]
impl InputResponder for FormOnly {
    fn capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: false }
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        Ok("{}".to_owned())
    }
}

fn server() -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: "docs".to_owned(),
        operation_timeout_ms: 5_000,
        ..ServerConfig::default()
    });
    server.connection.negotiated_protocol_version = LEGACY_2025_11_PROTOCOL_VERSION.to_owned();
    server.connection_generation = 4;
    server.catalog_generation = 5;
    server.auth_generation = 6;
    server
}

fn call<'call>(server: &'call McpServer, responder: Option<&'call dyn InputResponder>) -> LegacyElicitation<'call> {
    LegacyElicitation {
        server,
        wire: Wire::LegacyMcp202511,
        responder,
        operation: Operation::ToolsCall("search"),
        deadline_ms: 1_000,
        cancel_flag: None,
    }
}

#[test]
fn a_question_may_only_be_put_in_a_way_both_sides_can_handle() {
    let server = server();
    let form_only = FormOnly;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&form_only)), Some(&runtime));
    assert_eq!(context.capabilities(), Capabilities { form: true, url: false },);
}

#[test]
fn a_context_with_nobody_to_ask_puts_no_question_at_all() {
    let server = server();
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, None), Some(&runtime));
    assert_eq!(context.capabilities(), Capabilities::default());
    assert!(!context.takes_server_requests());
}

#[test]
fn a_context_without_a_runtime_offers_nothing_and_watches_nothing() {
    let server = server();
    let person = Person;
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), None);
    assert_eq!(context.capabilities(), Capabilities::default());
    assert!(!context.watches_responses());
    assert!(!context.takes_completion_notifications());
    assert_eq!(context.input_origin().runtime_generation, 0);
}

#[test]
fn only_a_remote_connection_is_told_a_url_interaction_finished() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let over_http = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert!(over_http.takes_completion_notifications());

    let over_pipes = LegacyElicitationContext::new(
        call(&server, Some(&person)),
        LegacyTransportKind::Stdio,
        11,
        Some(&runtime),
    );
    assert!(over_pipes.watches_responses());
    assert!(!over_pipes.takes_completion_notifications());
}

#[test]
fn an_older_legacy_revision_has_nothing_in_a_response_worth_reading() {
    let mut server = server();
    server.connection.negotiated_protocol_version = "2025-06-18".to_owned();
    let person = Person;
    let runtime = Runtime::everything();
    let mut raised = call(&server, Some(&person));
    raised.wire = Wire::LegacyMcp202506;
    let context = LegacyElicitationContext::for_http(raised, Some(&runtime));
    assert!(context.takes_server_requests());
    assert!(!context.watches_responses());
}

#[test]
fn a_question_names_the_connection_an_answer_has_to_come_back_on() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::new(
        call(&server, Some(&person)),
        LegacyTransportKind::Stdio,
        11,
        Some(&runtime),
    );
    assert_eq!(
        context.source(),
        NotificationSource {
            server_name: "docs",
            connection_generation: 4,
            client_generation: 11,
            auth_generation: 6,
        },
    );
    let origin = context.input_origin();
    assert_eq!(origin.runtime_generation, 3);
    assert_eq!(origin.catalog_generation, 5);
    assert_eq!(origin.request_generation, 1);
    assert_eq!(origin.deadline_ms, 1_000);
}

#[test]
fn a_remote_connection_counts_as_its_own_client() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert_eq!(context.source().client_generation, 4);
}

#[test]
fn a_window_is_opened_once_and_closed_once() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    context.begin_completion_window().expect("a window opens");
    assert_eq!(context.completion_window(), Some(9));
    assert_eq!(runtime.opened(), [("docs".to_owned(), 3)]);

    context.end_completion_window();
    context.end_completion_window();
    assert_eq!(runtime.closed(), [9]);
    assert_eq!(context.completion_window(), None);
}

#[test]
fn a_connection_that_is_never_told_about_completions_opens_no_window() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::new(
        call(&server, Some(&person)),
        LegacyTransportKind::Stdio,
        11,
        Some(&runtime),
    );
    context.begin_completion_window().expect("nothing to open");
    assert_eq!(context.completion_window(), None);
    assert!(runtime.opened().is_empty());
}

#[test]
fn a_window_that_could_not_be_opened_is_reported_rather_than_assumed() {
    let server = server();
    let person = Person;
    let mut runtime = Runtime::everything();
    runtime.refusing = true;
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert_eq!(
        context.begin_completion_window().err(),
        Some(RegisterError::LimitExceeded),
    );
    assert_eq!(context.completion_window(), None);
}

#[test]
fn a_question_raised_on_this_connection_is_still_about_it() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert!(context.binding_current());
}

#[test]
fn a_runtime_being_given_up_leaves_nothing_to_come_back_to() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    runtime.retiring.store(true, Ordering::Release);
    assert!(!context.binding_current());
}

#[test]
fn a_runtime_that_moved_on_leaves_nothing_to_come_back_to() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert!(context.binding_current());
    runtime.generation.set(4);
    assert!(!context.binding_current());
    assert_eq!(context.input_origin().runtime_generation, 3);
}

#[test]
fn a_reconnect_makes_an_answer_belong_to_a_different_call() {
    let person = Person;
    let runtime = Runtime::everything();
    let before = {
        let server = server();
        let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
        assert!(context.binding_current());
        context.input_origin().connection_generation
    };

    let mut server = server();
    server.connection_generation = 5;
    let later = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert_ne!(before, later.input_origin().connection_generation);
    assert!(later.binding_current());
}

#[test]
fn a_server_that_settled_on_another_revision_is_not_the_one_that_asked() {
    let mut server = server();
    server.connection.negotiated_protocol_version = "2026-07-28".to_owned();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert!(!context.binding_current());
}

#[test]
fn the_time_a_person_takes_is_not_charged_to_the_server() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert_eq!(context.deadline_ms(), 1_000);

    context.begin_input_wait(600_000);
    assert_eq!(context.deadline_ms(), 600_000);

    context.end_input_wait(400_000);
    assert_eq!(context.deadline_ms(), 405_000);
}

fn remote_client() -> (ScriptedTransport, FixedTimer) {
    (ScriptedTransport::new(), FixedTimer::on(FixedClock::new()))
}

fn handshake_reply() -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "application/json")
        .body(br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#)
}

fn connected(http: &ScriptedTransport, timer: &FixedTimer) -> Client {
    block_on(initialize(
        PostSeams {
            http,
            clock: timer.clock(),
            timer,
        },
        InitializeOptions {
            url: "https://docs.test/mcp",
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 64 * 1024,
            },
            control: HttpControl::until(60_000),
        },
    ))
    .expect("the handshake succeeds")
    .client
}

#[test]
fn a_frame_goes_out_over_the_connection_it_was_raised_on() {
    let (mut http, timer) = remote_client();
    http = http.answering(handshake_reply()).answering(ScriptedReply::new(202));
    let client = connected(&http, &timer);

    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let sent = block_on(context.send_frame(
        LegacyFrameTarget::Http {
            client: &client,
            seams: PostSeams {
                http: &http,
                clock: timer.clock(),
                timer: &timer,
            },
        },
        r#"{"jsonrpc":"2.0","method":"notifications/progress"}"#,
    ));
    assert_eq!(sent, Ok(()));
    assert_eq!(
        http.sent().last().and_then(|request| request.body.clone()).as_deref(),
        Some(br#"{"jsonrpc":"2.0","method":"notifications/progress"}"#.as_slice()),
    );
}

#[test]
fn a_frame_a_server_refuses_says_which_connection_refused_it() {
    let (mut http, timer) = remote_client();
    http = http.answering(handshake_reply()).answering(ScriptedReply::new(500));
    let client = connected(&http, &timer);

    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let refused = block_on(context.send_frame(
        LegacyFrameTarget::Http {
            client: &client,
            seams: PostSeams {
                http: &http,
                clock: timer.clock(),
                timer: &timer,
            },
        },
        r#"{"jsonrpc":"2.0","method":"notifications/progress"}"#,
    ));
    assert!(matches!(refused, Err(FrameSendError::Http(_))));
}

#[test]
fn nobody_is_owed_an_ending_for_a_run_that_never_started() {
    let server = server();
    let person = Person;
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert!(context.direct_terminal().is_none());

    assert_eq!(context.count_request(), 0);
    assert_eq!(context.requests_seen(), 1);
    let terminal = context.direct_terminal().expect("a run has started");
    assert_eq!(terminal.origin.server_name, "docs");
}

#[test]
fn a_run_with_nobody_asking_owes_nobody_an_ending() {
    let server = server();
    let runtime = Runtime::everything();
    let context = LegacyElicitationContext::for_http(call(&server, None), Some(&runtime));
    context.count_request();
    assert!(context.direct_terminal().is_none());
}
