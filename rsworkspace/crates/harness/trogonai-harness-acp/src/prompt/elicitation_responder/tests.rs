use std::pin::pin;
use std::task::{Context, Poll, Waker};

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_mcp::call_result::LegacyUrlCompletionSink;
use trogonai_harness_mcp::elicitation::{Capabilities, Operation, Wire};
use trogonai_harness_mcp::runtime::InputIdentityWitness;
use trogonai_harness_types::{ModeId, ToolCallId};

use crate::fixture::{Collected, active_session, launch_config, server_host, server_state_writing};
use crate::jsonrpc::{Message, RequestId};
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;
use crate::server::ServerState;

use super::*;

/// A [`Timer`] whose every sleep is pending on its first poll and ready on
/// its second.
///
/// [`trogonai_harness_host::memory::FixedTimer`]'s sleep never actually suspends, so a
/// watchdog built on it runs its whole wait to completion the first time
/// it is polled, before a test could ever deliver an answer in between.
/// This double gives [`wait_for_elicitation_abandonment`]'s poll a real
/// point to pause at, so a test can interleave delivering the client's
/// answer the same way [`AcpPrompter`](crate::prompt::prompter::AcpPrompter)'s
/// own tests do.
struct YieldOnceTimer;

#[async_trait]
impl Timer for YieldOnceTimer {
    async fn sleep(&self, _duration: Duration) {
        let mut yielded = false;
        future::poll_fn(move |cx| {
            if yielded {
                Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
    }
}

fn dispatched() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("a mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn context_for(
    sink: Collected,
    capabilities: Capabilities,
    timer: Arc<dyn Timer>,
) -> Rc<RefCell<AcpContext<OfflineTransport>>> {
    let mut host = server_host();
    host.timer = timer;
    let mut state = ServerState::new(launch_config(), Box::new(sink), host);
    state.connection.borrow_mut().client_elicitation = capabilities;
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    Rc::new(RefCell::new(AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&dispatched()),
    )))
}

fn responder_for(
    capabilities: Capabilities,
    runtime: Option<Rc<dyn ElicitationRuntime>>,
) -> (
    Collected,
    Rc<RefCell<AcpContext<OfflineTransport>>>,
    AcpElicitationResponder<OfflineTransport>,
) {
    let sink = Collected::default();
    let turn = context_for(sink.clone(), capabilities, Arc::new(YieldOnceTimer));
    let tool_call_id = ToolCallId::new("q-call").expect("valid tool call id");
    let responder = AcpElicitationResponder::for_client(Rc::clone(&turn), tool_call_id, None, runtime)
        .expect("capabilities were set for this test");
    (sink, turn, responder)
}

fn origin(wire: Wire, server_name: &str, deadline_ms: i64) -> InputOrigin<'_> {
    InputOrigin {
        wire,
        server_name,
        operation: Operation::ToolsCall("search"),
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 1,
        deadline_ms,
        lifecycle_cancel_flag: None,
    }
}

fn required(input_requests_json: &str) -> InputRequired {
    InputRequired {
        input_requests_json: input_requests_json.to_owned(),
        ..InputRequired::default()
    }
}

fn response_message(id: i64, result: serde_json::Value) -> Message {
    Message {
        id: Some(RequestId::Integer(id)),
        method: String::new(),
        params: None,
        result: Some(result),
        error: None,
    }
}

fn accept_form() -> serde_json::Value {
    serde_json::json!({"action": "accept", "content": {}})
}

fn accept_url() -> serde_json::Value {
    serde_json::json!({"action": "accept"})
}

fn cancel() -> serde_json::Value {
    serde_json::json!({"action": "cancel"})
}

fn form_request(key: &str) -> String {
    format!(
        r#"{{"{key}":{{"method":"elicitation/create","params":{{"message":"Profile","requestedSchema":{{"type":"object","properties":{{}}}}}}}}}}"#
    )
}

fn url_request(key: &str) -> String {
    format!(
        r#"{{"{key}":{{"method":"elicitation/create","params":{{"mode":"url","message":"Open","url":"https://example.test/connect"}}}}}}"#
    )
}

fn legacy_url_request(key: &str, elicitation_id: &str) -> String {
    format!(
        r#"{{"{key}":{{"method":"elicitation/create","params":{{"mode":"url","message":"Authorize","url":"https://example.test/connect","elicitationId":"{elicitation_id}"}}}}}}"#
    )
}

fn legacy_url_request_without_id(key: &str) -> String {
    format!(
        r#"{{"{key}":{{"method":"elicitation/create","params":{{"mode":"url","message":"Authorize","url":"https://example.test/connect"}}}}}}"#
    )
}

/// The identity every [`origin`] in this module's tests was asked under,
/// so a fake [`ElicitationRuntime`] witnessing it is a witness the answer
/// actually matches: [`decide_transition`] rejects an answer whose server
/// is not present at all, and rejects one whose witnessed generations
/// disagree with what the question was asked under.
fn matching_witness() -> InputIdentityWitness {
    InputIdentityWitness {
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        auth_generation: 1,
    }
}

struct FakeRuntime {
    witness: Option<InputIdentityWitness>,
    legacy_accept: Option<LegacyUrlAcceptTransition>,
}

impl ElicitationRuntime for FakeRuntime {
    fn input_identity_witness(&self, _server_name: &str) -> Option<InputIdentityWitness> {
        self.witness
    }

    fn accept_legacy_url_completion(
        &self,
        _origin: &InputOrigin<'_>,
        _acp_id: &str,
        _sink: &dyn LegacyUrlCompletionSink,
    ) -> Option<LegacyUrlAcceptTransition> {
        self.legacy_accept.clone()
    }
}

fn witnessing_runtime() -> Rc<dyn ElicitationRuntime> {
    Rc::new(FakeRuntime {
        witness: Some(matching_witness()),
        legacy_accept: None,
    })
}

fn accepting_legacy_runtime() -> Rc<dyn ElicitationRuntime> {
    Rc::new(FakeRuntime {
        witness: Some(matching_witness()),
        legacy_accept: Some(LegacyUrlAcceptTransition::AwaitingCompletion),
    })
}

#[test]
fn a_client_offering_neither_mode_gets_no_responder() {
    let sink = Collected::default();
    let turn = context_for(sink, Capabilities::default(), Arc::new(YieldOnceTimer));
    let tool_call_id = ToolCallId::new("q-call").expect("valid tool call id");

    assert!(AcpElicitationResponder::for_client(turn, tool_call_id, None, None).is_none());
}

#[test]
fn a_client_offering_one_mode_gets_a_responder() {
    let capabilities = Capabilities { form: true, url: false };
    let (_sink, _turn, _responder) = responder_for(capabilities, None);
}

#[test]
fn a_form_question_is_answered_with_what_the_client_said() {
    let capabilities = Capabilities { form: true, url: true };
    let (sink, turn, responder) = responder_for(capabilities, Some(witnessing_runtime()));
    let outbound = Arc::clone(&turn.borrow().handles().outbound);
    let ask = origin(Wire::ModernMcp, "profile-server", 10_000);
    let batch = required(&form_request("ask"));

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));
    assert!(outbound.deliver_client_response(&response_message(1, accept_form())));

    let answered = match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => result.expect("the client answered"),
        Poll::Pending => panic!("an answered question is answered"),
    };
    assert_eq!(
        serde_json::json!({"ask": {"action": "accept", "content": {}}}),
        serde_json::from_str::<serde_json::Value>(&answered).expect("valid json")
    );
    assert!(
        sink.frames().iter().any(|frame| frame.contains("elicitation/create")),
        "the question was put to the client"
    );
}

#[test]
fn an_accepted_url_question_is_reported_complete_once_the_call_finishes() {
    let capabilities = Capabilities { form: true, url: true };
    let (sink, turn, responder) = responder_for(capabilities, Some(witnessing_runtime()));
    let outbound = Arc::clone(&turn.borrow().handles().outbound);
    let ask = origin(Wire::ModernMcp, "connect-server", 10_000);
    let batch = required(&url_request("ask"));

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));
    assert!(outbound.deliver_client_response(&response_message(1, accept_url())));
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => {
            result.expect("the client accepted");
        }
        Poll::Pending => panic!("an answered question is answered"),
    }

    responder.continuation_terminal(&ask, ContinuationTerminal::Completed);

    let sent = sink.frames();
    let notice = sent
        .iter()
        .find(|frame| frame.contains("elicitation/complete"))
        .expect("a completion notice was sent");
    let parsed: serde_json::Value = serde_json::from_str(notice).expect("valid json");
    assert_eq!("trogonai-1", parsed["params"]["elicitationId"]);
}

#[test]
fn an_accepted_url_question_sends_no_completion_notice_if_the_call_is_abandoned() {
    let capabilities = Capabilities { form: true, url: true };
    let (sink, turn, responder) = responder_for(capabilities, Some(witnessing_runtime()));
    let outbound = Arc::clone(&turn.borrow().handles().outbound);
    let ask = origin(Wire::ModernMcp, "connect-server", 10_000);
    let batch = required(&url_request("ask"));

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));
    assert!(outbound.deliver_client_response(&response_message(1, accept_url())));
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => {
            result.expect("the client accepted");
        }
        Poll::Pending => panic!("an answered question is answered"),
    }

    responder.continuation_terminal(&ask, ContinuationTerminal::Abandoned);

    assert!(
        !sink.frames().iter().any(|frame| frame.contains("elicitation/complete")),
        "an abandoned call never finished what it asked"
    );
}

#[test]
fn a_batch_short_circuits_the_rest_once_the_client_cancels_one() {
    let capabilities = Capabilities { form: true, url: true };
    let (sink, turn, responder) = responder_for(capabilities, Some(witnessing_runtime()));
    let outbound = Arc::clone(&turn.borrow().handles().outbound);
    let ask = origin(Wire::ModernMcp, "profile-server", 10_000);
    let input_requests_json = format!(
        "{{{},{}}}",
        &form_request("first")[1..form_request("first").len() - 1],
        &form_request("second")[1..form_request("second").len() - 1]
    );
    let batch = required(&input_requests_json);

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));
    assert!(outbound.deliver_client_response(&response_message(1, cancel())));

    let answered = match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => result.expect("a cancel is still an answer"),
        Poll::Pending => panic!("the second question never has to be asked"),
    };
    assert_eq!(
        serde_json::json!({"first": {"action": "cancel"}, "second": {"action": "cancel"}}),
        serde_json::from_str::<serde_json::Value>(&answered).expect("valid json")
    );
    assert_eq!(
        1,
        sink.frames()
            .iter()
            .filter(|frame| frame.contains("elicitation/create"))
            .count(),
        "the second question was never sent once the first was cancelled"
    );
}

#[test]
fn a_legacy_url_question_without_an_elicitation_id_is_refused() {
    let capabilities = Capabilities { form: true, url: true };
    let (_sink, _turn, responder) = responder_for(capabilities, None);
    let ask = origin(Wire::LegacyMcp202506, "legacy-server", 10_000);
    let batch = required(&legacy_url_request_without_id("ask"));

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => {
            result.expect_err("a legacy url question always names its elicitation id");
        }
        Poll::Pending => panic!("refusing this question needs no answer from the client"),
    }
}

#[test]
fn a_legacy_url_acceptance_is_tracked_and_released_if_the_call_never_finishes() {
    let capabilities = Capabilities { form: true, url: true };
    let (_sink, turn, responder) = responder_for(capabilities, Some(accepting_legacy_runtime()));
    let outbound = Arc::clone(&turn.borrow().handles().outbound);
    let legacy_urls = Rc::clone(&turn.borrow().handles().legacy_urls);
    let ask = origin(Wire::LegacyMcp202511, "legacy-server", 10_000);
    let batch = required(&legacy_url_request("ask", "legacy-src-1"));

    {
        let mut waiting = pin!(responder.respond(&ask, &batch));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));
        assert!(outbound.deliver_client_response(&response_message(1, accept_url())));
        match waiting.as_mut().poll(&mut cx) {
            Poll::Ready(result) => {
                result.expect("the client accepted");
            }
            Poll::Pending => panic!("an answered question is answered"),
        }
    }

    assert!(
        !legacy_urls.reserve(&ask, "legacy-src-1", "probe", "test-session", "q-call"),
        "the interaction is still tracked while the call is still open"
    );

    drop(responder);

    assert!(
        legacy_urls.reserve(&ask, "legacy-src-1", "probe", "test-session", "q-call"),
        "dropping the responder without finishing released the reservation"
    );
}

#[test]
fn a_batch_asking_nothing_is_refused() {
    let capabilities = Capabilities { form: true, url: true };
    let (_sink, _turn, responder) = responder_for(capabilities, None);
    let ask = origin(Wire::ModernMcp, "empty-server", 10_000);
    let batch = required("{}");

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => {
            result.expect_err("a server asking nothing to answer is refused");
        }
        Poll::Pending => panic!("nothing to answer needs no wait"),
    }
}

#[test]
fn a_non_elicitation_request_is_refused() {
    let capabilities = Capabilities { form: true, url: true };
    let (_sink, _turn, responder) = responder_for(capabilities, None);
    let ask = origin(Wire::ModernMcp, "sampling-server", 10_000);
    let batch = required(r#"{"ask":{"method":"sampling/createMessage","params":{"messages":[],"maxTokens":8}}}"#);

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => {
            result.expect_err("only elicitations are this responder's to answer");
        }
        Poll::Pending => panic!("refusing this question needs no wait"),
    }
}

#[test]
fn a_mode_the_client_does_not_offer_is_refused() {
    let capabilities = Capabilities { form: true, url: false };
    let (_sink, _turn, responder) = responder_for(capabilities, None);
    let ask = origin(Wire::ModernMcp, "connect-server", 10_000);
    let batch = required(&url_request("ask"));

    let mut waiting = pin!(responder.respond(&ask, &batch));
    let mut cx = Context::from_waker(Waker::noop());
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(result) => {
            result.expect_err("the client never said it could open a url");
        }
        Poll::Pending => panic!("refusing this question needs no wait"),
    }
}

#[test]
fn a_question_already_past_its_deadline_is_abandoned_without_asking_again() {
    let sink = Collected::default();
    let mut state = server_state_writing(sink);
    state.connection.borrow_mut().client_elicitation = Capabilities { form: true, url: true };
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let turn = Rc::new(RefCell::new(AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&dispatched()),
    )));
    let tool_call_id = ToolCallId::new("q-call").expect("valid tool call id");
    let responder = AcpElicitationResponder::for_client(Rc::clone(&turn), tool_call_id, None, None)
        .expect("capabilities were set for this test");
    let ask = origin(Wire::ModernMcp, "profile-server", 0);
    let batch = required(&form_request("ask"));

    let outcome = futures_executor::block_on(responder.respond(&ask, &batch));

    outcome.expect_err("a deadline already passed leaves nothing to wait for");
}
