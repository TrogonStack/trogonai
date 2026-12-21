use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::call_result::{InputOrigin, InputRequired};
use crate::contract::ServerConfig;
use crate::elicitation::{Capabilities, Operation, Wire};
use crate::protocol_negotiation::LEGACY_2025_11_PROTOCOL_VERSION;
use crate::runtime::RuntimeError;
use crate::server_runtime::legacy_elicitation::{LegacyElicitation, LegacyElicitationContext, LegacyElicitationHost};
use crate::server_runtime::server::McpServer;
use crate::tool_subscription::NotificationSource;

struct Runtime {
    retiring: AtomicBool,
    registered: Cell<Vec<String>>,
    routed: Cell<Vec<Value>>,
}

impl Runtime {
    fn new() -> Self {
        Self {
            retiring: AtomicBool::new(false),
            registered: Cell::new(Vec::new()),
            routed: Cell::new(Vec::new()),
        }
    }

    fn written_down(&self) -> Vec<String> {
        let registered = self.registered.take();
        self.registered.set(registered.clone());
        registered
    }

    fn handed_on(&self) -> Vec<Value> {
        let routed = self.routed.take();
        self.routed.set(routed.clone());
        routed
    }
}

impl LegacyElicitationHost for Runtime {
    fn legacy_elicitation_capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: true }
    }

    fn url_runtime_generation(&self) -> u64 {
        3
    }

    fn retirement_flag(&self) -> &AtomicBool {
        &self.retiring
    }

    fn begin_completion_window(
        &self,
        _source: &NotificationSource<'_>,
        _runtime_generation: u64,
    ) -> Result<u64, RegisterError> {
        Ok(1)
    }

    fn end_completion_window(&self, _source: &NotificationSource<'_>, _runtime_generation: u64, _window: u64) {}

    fn register_completion_candidates(
        &self,
        _source: &NotificationSource<'_>,
        _runtime_generation: u64,
        _window: Option<u64>,
        ids: &[&str],
    ) -> Result<(), RegisterError> {
        let mut registered = self.registered.take();
        registered.extend(ids.iter().map(|id| (*id).to_owned()));
        self.registered.set(registered);
        Ok(())
    }

    fn route_completion_notification(&self, _source: &NotificationSource<'_>, notification: &Value) {
        let mut routed = self.routed.take();
        routed.push(notification.clone());
        self.routed.set(routed);
    }
}

/// Answers whatever it was told to answer, whenever it is asked.
struct Saying(&'static str);

#[async_trait::async_trait(?Send)]
impl InputResponder for Saying {
    fn capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: true }
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        Ok(self.0.to_owned())
    }
}

/// Cannot be asked anything, and says why.
struct Refusing;

#[async_trait::async_trait(?Send)]
impl InputResponder for Refusing {
    fn capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: true }
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        Err(RuntimeError::failed("nobody is at the keyboard"))
    }
}

/// Gives the whole runtime up while the question is still being answered.
struct Leaving<'runtime>(&'runtime Runtime);

#[async_trait::async_trait(?Send)]
impl InputResponder for Leaving<'_> {
    fn capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: true }
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        self.0.retiring.store(true, Ordering::Release);
        Ok(r#"{"legacy":{"action":"accept"}}"#.to_owned())
    }
}

/// Only ever shows a form, so a URL question is beyond it.
struct FormOnly;

#[async_trait::async_trait(?Send)]
impl InputResponder for FormOnly {
    fn capabilities(&self) -> Capabilities {
        Capabilities { form: true, url: false }
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        Ok(r#"{"legacy":{"action":"accept"}}"#.to_owned())
    }
}

const URL_PARAMS: &str = concat!(
    r#"{"mode":"url","message":"Authorize","#,
    r#""url":"https://example.test/connect","elicitationId":"r-url"}"#,
);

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

fn url_frame(id: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"elicitation/create","params":{URL_PARAMS}}}"#)
}

#[test]
fn a_question_about_a_url_is_written_down_before_it_is_put() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert_eq!(prepare_server_request(&context, &url_frame("7")), Ok(()));
    assert_eq!(runtime.written_down(), vec!["r-url".to_owned()]);
}

#[test]
fn a_question_about_a_form_names_nothing_an_answer_could_arrive_for() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let frame = concat!(
        r#"{"jsonrpc":"2.0","id":7,"method":"elicitation/create","#,
        r#""params":{"mode":"form","message":"Name?","requestedSchema":"#,
        r#"{"type":"object","properties":{"name":{"type":"string"}}}}}"#,
    );
    assert_eq!(prepare_server_request(&context, frame), Ok(()));
    assert!(runtime.written_down().is_empty());
}

#[test]
fn a_frame_trogonai_cannot_read_is_left_for_the_refusal_to_deal_with() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    assert_eq!(prepare_server_request(&context, "{"), Ok(()));
    assert_eq!(prepare_server_request(&context, r#"{"jsonrpc":"1.0"}"#), Ok(()));
    assert!(runtime.written_down().is_empty());
}

#[test]
fn a_connection_with_no_runtime_behind_it_writes_nothing_down() {
    let server = server();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), None);
    assert_eq!(prepare_server_request(&context, &url_frame("7")), Ok(()));
}

#[test]
fn a_refusal_asking_for_urls_writes_down_everything_it_asked_for() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let response = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "error": {
            "code": elicitation::LEGACY_URL_REQUIRED_ERROR_CODE,
            "message": "authorize first",
            "data": { "elicitations": [serde_json::from_str::<Value>(URL_PARAMS).unwrap()] },
        },
    });
    assert_eq!(observe_response(&context, &response), Ok(()));
    assert_eq!(runtime.written_down(), vec!["r-url".to_owned()]);
}

#[test]
fn a_failure_that_asks_for_nothing_leaves_nothing_to_wait_for() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let ordinary = serde_json::json!({"error": {"code": -32000, "message": "no"}});
    assert_eq!(observe_response(&context, &ordinary), Ok(()));
    let answered = serde_json::json!({"result": {"content": []}});
    assert_eq!(observe_response(&context, &answered), Ok(()));
    assert!(runtime.written_down().is_empty());
}

#[test]
fn a_completion_notification_is_handed_to_whoever_waits_on_it() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let notification = serde_json::json!({"method": "notifications/elicitation/complete"});
    context.route_completion_notification(&notification);
    assert_eq!(runtime.handed_on(), vec![notification]);
}

#[test]
fn a_frame_larger_than_trogonai_will_read_is_not_read() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    let huge = "x".repeat(MAX_SERVER_REQUEST_BYTES + 1);
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &huge)),
        Err(ServerRequestError::FrameTooLarge)
    );
}

#[test]
fn a_frame_with_nothing_to_answer_to_has_nobody_to_refuse_to() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, "not json")),
        Err(ServerRequestError::InvalidJson)
    );
    assert_eq!(
        block_on(handle_server_request(&context, &clock, "[]")),
        Err(ServerRequestError::InvalidJson)
    );
    assert_eq!(
        block_on(handle_server_request(
            &context,
            &clock,
            r#"{"method":"elicitation/create"}"#
        )),
        Err(ServerRequestError::InvalidJson)
    );
}

#[test]
fn a_request_with_an_id_trogonai_could_not_echo_is_refused_without_one() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("1.5"))),
        Ok(r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request id"}}"#.to_owned())
    );
}

#[test]
fn a_call_stops_taking_questions_once_it_has_taken_enough() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying(r#"{"legacy":{"action":"accept"}}"#);
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    for _ in 0..MAX_SERVER_REQUESTS_PER_CALL {
        assert!(block_on(handle_server_request(&context, &clock, &url_frame("7"))).is_ok());
    }
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("7"))),
        Ok(concat!(
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"#,
            r#""message":"Elicitation request limit exceeded"}}"#,
        )
        .to_owned())
    );
}

#[test]
fn a_method_trogonai_does_not_answer_is_refused() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(
            &context,
            &clock,
            r#"{"id":7,"method":"sampling/create"}"#
        )),
        Ok(r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"Method not found"}}"#.to_owned())
    );
}

#[test]
fn a_question_trogonai_cannot_make_sense_of_is_refused() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying("{}");
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    let refusal = r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"Invalid params"}}"#;
    assert_eq!(
        block_on(handle_server_request(
            &context,
            &clock,
            r#"{"id":7,"method":"elicitation/create"}"#
        )),
        Ok(refusal.to_owned())
    );
    assert_eq!(
        block_on(handle_server_request(
            &context,
            &clock,
            r#"{"id":7,"method":"elicitation/create","params":{"mode":"url"}}"#
        )),
        Ok(refusal.to_owned())
    );
}

#[test]
fn a_question_in_a_way_nobody_can_answer_is_refused() {
    let server = server();
    let runtime = Runtime::new();
    let form_only = FormOnly;
    let context = LegacyElicitationContext::for_http(call(&server, Some(&form_only)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("7"))),
        Ok(concat!(
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"#,
            r#""message":"Unsupported elicitation mode"}}"#,
        )
        .to_owned())
    );
}

#[test]
fn a_question_with_nobody_to_put_it_to_is_refused_as_one_nobody_can_answer() {
    let server = server();
    let runtime = Runtime::new();
    let context = LegacyElicitationContext::for_http(call(&server, None), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("7"))),
        Ok(concat!(
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"#,
            r#""message":"Unsupported elicitation mode"}}"#,
        )
        .to_owned())
    );
}

#[test]
fn an_answer_goes_back_under_the_id_that_asked() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying(r#"{"legacy":{"action":"accept"}}"#);
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame(r#""req-9""#))),
        Ok(r#"{"jsonrpc":"2.0","id":"req-9","result":{"action":"accept"}}"#.to_owned())
    );
}

#[test]
fn a_person_who_could_not_be_asked_is_reported_as_the_reason() {
    let server = server();
    let runtime = Runtime::new();
    let nobody = Refusing;
    let context = LegacyElicitationContext::for_http(call(&server, Some(&nobody)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("7"))),
        Ok(concat!(
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"#,
            r#""message":"nobody is at the keyboard"}}"#,
        )
        .to_owned())
    );
}

#[test]
fn an_answer_that_is_not_an_answer_to_this_question_is_refused() {
    let clock = FixedClock::new();
    let refusal = concat!(
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"#,
        r#""message":"Invalid elicitation response"}}"#,
    );
    for said in [
        "not json",
        "[]",
        r#"{"other":{"action":"accept"}}"#,
        r#"{"legacy":{"action":"accept"},"extra":1}"#,
        r#"{"legacy":{"action":"accept","content":{"name":"x"}}}"#,
        r#"{"legacy":{"action":"teleport"}}"#,
    ] {
        let server = server();
        let runtime = Runtime::new();
        let person = Saying(said);
        let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
        assert_eq!(
            block_on(handle_server_request(&context, &clock, &url_frame("7"))),
            Ok(refusal.to_owned()),
            "answered {said}"
        );
    }
}

#[test]
fn a_question_whose_call_moved_on_is_not_answered() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying(r#"{"legacy":{"action":"accept"}}"#);
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    runtime.retiring.store(true, Ordering::Release);
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("7"))),
        Ok(concat!(
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"#,
            r#""message":"Elicitation owner changed"}}"#,
        )
        .to_owned())
    );
}

#[test]
fn a_call_given_up_while_a_person_answered_does_not_use_what_they_said() {
    let server = server();
    let runtime = Runtime::new();
    let leaving = Leaving(&runtime);
    let context = LegacyElicitationContext::for_http(call(&server, Some(&leaving)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(
        block_on(handle_server_request(&context, &clock, &url_frame("7"))),
        Ok(concat!(
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"#,
            r#""message":"Elicitation owner changed"}}"#,
        )
        .to_owned())
    );
}

#[test]
fn the_time_a_person_takes_is_not_charged_to_the_server() {
    let server = server();
    let runtime = Runtime::new();
    let person = Saying(r#"{"legacy":{"action":"accept"}}"#);
    let context = LegacyElicitationContext::for_http(call(&server, Some(&person)), Some(&runtime));
    let clock = FixedClock::new();
    assert_eq!(context.deadline_ms(), 1_000);
    assert!(block_on(handle_server_request(&context, &clock, &url_frame("7"))).is_ok());
    assert_eq!(context.deadline_ms(), 5_000);
}
