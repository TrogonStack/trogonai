use std::{cell::RefCell, rc::Rc};

use trogonai_harness_output::session_event::{SessionEvent, SessionObserver};
use trogonai_harness_types::recovery::RouteRecoveryKind;
use trogonai_harness_types::{SessionId, TurnId};

use trogonai_harness_host::memory::OfflineTransport;

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt_seam::PromptRequest;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::ModeId;

use crate::hosted::HostedTurn;
use crate::jsonrpc::RequestId;
use crate::wire::{SessionMethods, parse_initialize_request};

use super::*;

fn dispatched() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn turn() -> (Collected, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    (sink, context)
}

fn text_of(frame: &str) -> String {
    let sent: serde_json::Value = serde_json::from_str(frame).expect("a frame is json");
    sent["params"]["update"]["content"]["text"]
        .as_str()
        .expect("a chunk carries text")
        .to_owned()
}

#[test]
fn raw_assistant_source_reaches_the_client_and_rendered_duplicates_do_not() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_text(TextEmission::AssistantSource("draft".to_owned())));
    futures_executor::block_on(context.push_text(TextEmission::AssistantRendered("rendered".to_owned())));

    let frames = sink.frames();
    assert_eq!(1, frames.len());
    assert_eq!("draft", text_of(&frames[0]));
}

#[test]
fn hosted_diagnostics_do_not_become_assistant_text_or_recovery_updates() {
    let (sink, context) = turn();
    let params = serde_json::json!({
        "protocolVersion": 1, "clientCapabilities": {"_meta": {"libtrogonai": {
            "instructions": "Answer", "tools": [],
            "hosted": {"version": 1, "maxSteps": 1}
        }}}
    });
    let init = parse_initialize_request(Some(&params), true, SessionMethods::NONE).expect("initialize");
    let (hosted, _, _) = HostedTurn::parse(&init, Some(&params), Default::default()).expect("hosted turn");
    context.handles().connection.borrow_mut().hosted = Some(hosted.into());
    futures_executor::block_on(async {
        context
            .push_http_error(HttpStatus::new(400), "provider detail", None)
            .await;
        context.push_text(TextEmission::Operational("diagnostic".into())).await;
        context
            .show(RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast))
            .await;
        context.push_text(TextEmission::AssistantSource("answer".into())).await;
    });
    let frames = sink.frames();
    assert_eq!(frames.len(), 1);
    assert_eq!(text_of(&frames[0]), "answer");
}

#[test]
fn operational_text_reaches_the_client_under_its_own_message_id() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_text(TextEmission::Operational("note".to_owned())));

    assert_eq!("note", text_of(&sink.frames()[0]));
}

#[test]
fn empty_text_is_not_worth_a_frame() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_text(TextEmission::Operational(String::new())));

    assert!(sink.frames().is_empty());
}

#[test]
fn a_system_notice_is_shown_as_agent_text() {
    let (sink, context) = turn();

    futures_executor::block_on(NoticeSink::push_system(&context, "context is low"));

    assert_eq!("context is low", text_of(&sink.frames()[0]));
}

#[test]
fn a_context_notice_is_shown_the_first_time_and_absorbed_after() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_context("nearing the limit"));
    futures_executor::block_on(context.push_context("nearing the limit"));

    assert_eq!(1, sink.frames().len(), "a session says a given context notice once");
}

#[derive(Default)]
struct Observed(RefCell<Vec<SessionEvent>>);

impl SessionObserver for Observed {
    fn observe(&self, _: &SessionId, _: TurnId, event: SessionEvent) {
        self.0.borrow_mut().push(event);
    }
}

fn observed_turn(client_notices: bool) -> (Collected, Rc<Observed>, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let observed = Rc::new(Observed::default());
    let mut state = server_state_writing(sink.clone());
    state.observation = Some(observed.clone());
    state.active_session = Some(active_session());
    state.connection.borrow_mut().client_notices = client_notices;
    let handles = state.prompt_handles().expect("a session to run in");
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    (sink, observed, context)
}

fn update_of(frame: &str) -> serde_json::Value {
    let sent: serde_json::Value = serde_json::from_str(frame).expect("a frame is json");
    sent["params"]["update"].clone()
}

#[test]
fn a_context_notice_reaches_a_noticing_client_as_a_session_notice() {
    let (sink, observed, context) = observed_turn(true);

    futures_executor::block_on(context.push_context("[context] MCP description for fixture.echo was truncated"));

    let frames = sink.frames();
    assert_eq!(1, frames.len());
    assert_eq!(
        serde_json::json!({
            "sessionUpdate": "notice",
            "severity": "info",
            "title": "MCP description for fixture.echo was truncated",
        }),
        update_of(&frames[0])
    );
    assert!(
        observed.0.borrow().is_empty(),
        "a notice stays out of the session's history"
    );
}

#[test]
fn a_context_notice_reaches_any_other_client_as_agent_text() {
    let (sink, observed, context) = observed_turn(false);

    futures_executor::block_on(context.push_context("[context] MCP description truncated"));

    let frames = sink.frames();
    assert_eq!(1, frames.len());
    assert_eq!("agent_message_chunk", update_of(&frames[0])["sessionUpdate"]);
    assert_eq!("[context] MCP description truncated", text_of(&frames[0]));
    assert_eq!(1, observed.0.borrow().len());
}

#[test]
fn a_session_notice_is_shown_once_per_session() {
    let (sink, _, context) = observed_turn(true);

    futures_executor::block_on(context.push_context("[context] nearing the limit"));
    futures_executor::block_on(context.push_context("[context] nearing the limit"));

    assert_eq!(1, sink.frames().len());
}

#[test]
fn a_notice_title_drops_the_model_tag_and_terminal_codes() {
    assert_eq!("low on room", notice_title("\x1b[2m[context]  low on room\x1b[0m"));
    assert_eq!("untagged", notice_title("untagged"));
    assert_eq!("[context]", notice_title("[context]"));
}

#[test]
fn a_diff_block_is_shown_as_its_preview_text() {
    let (sink, context) = turn();
    let entry = DiffEntryPayload {
        preview: b"+ added a line".to_vec(),
        additions: 1,
        deletions: 0,
        full: None,
    };

    futures_executor::block_on(context.push_diff_block(&entry));

    assert_eq!("+ added a line", text_of(&sink.frames()[0]));
}

#[test]
fn command_output_completion_has_nowhere_left_to_go_on_this_surface() {
    let (sink, context) = turn();

    let lifecycle = ToolLifecycleId::new(
        trogonai_harness_types::TurnId::new(1),
        trogonai_harness_types::ToolCallId::new("r-call").expect("valid tool call id"),
    );
    let result = futures_executor::block_on(context.complete(lifecycle));

    assert!(result.is_ok());
    assert!(sink.frames().is_empty());
}

#[test]
fn an_expired_credential_is_shown_by_its_own_rendered_text() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_http_error(
        HttpStatus::new(401),
        "unauthorized",
        Some(CredentialSource::TrogonaiLogin),
    ));

    assert_eq!(
        "trogonai-agent login authentication failed · HTTP 401",
        text_of(&sink.frames()[0]),
        "a recognized credential failure includes its rendered status"
    );
}

#[test]
fn an_unrecognised_failure_falls_back_to_its_status_and_detail() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_http_error(HttpStatus::new(500), "boom", None));

    assert_eq!("HTTP 500: boom", text_of(&sink.frames()[0]));
}

#[test]
fn a_failure_with_no_detail_is_shown_by_its_status_alone() {
    let (sink, context) = turn();

    futures_executor::block_on(context.push_http_error(HttpStatus::new(503), "", None));

    assert_eq!("HTTP 503", text_of(&sink.frames()[0]));
}

#[test]
fn a_route_recovery_status_is_shown_through_the_model_recovery_frame() {
    let (sink, context) = turn();
    let status = RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast);

    futures_executor::block_on(RouteRecoverySink::show(&context, status));

    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is json");
    assert_eq!(
        "recovered",
        sent["params"]["update"]["_meta"]["trogonai"]["modelResponseRecovery"]["state"]
    );
}

#[test]
fn clearing_takes_the_recovery_line_down() {
    let (sink, context) = turn();

    futures_executor::block_on(RouteRecoverySink::clear(&context));

    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is json");
    assert_eq!(
        serde_json::Value::Null,
        sent["params"]["update"]["_meta"]["trogonai"]["modelResponseRecovery"]
    );
}
