use std::future::Future as _;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_types::{ModeId, ToolCallId, ToolName};

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::{Message, RequestId};
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;

use super::*;

fn dispatched() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("a mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn asking() -> (Collected, AcpPrompter<OfflineTransport>) {
    asking_as(|turn| turn)
}

/// A prompter over a turn `shaped` the way its asker needs it.
fn asking_as(
    shaped: impl FnOnce(AcpContext<OfflineTransport>) -> AcpContext<OfflineTransport>,
) -> (Collected, AcpPrompter<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let turn = shaped(AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&dispatched()),
    ));
    let prompter = AcpPrompter::new(Rc::new(RefCell::new(turn)));
    (sink, prompter)
}

/// A prompter asking for the child of the `subagent` call `call_subagent`,
/// over a context detached the way a child's is.
fn asking_for_a_child() -> (Collected, AcpPrompter<OfflineTransport>) {
    asking_as(|turn| {
        turn.delegated_by(ToolCallId::new("call_subagent").expect("a call id"))
            .detached()
    })
}

fn announced_tool_call(sink: &Collected) -> serde_json::Value {
    let frames = sink.frames();
    let announced = frames
        .iter()
        .find(|frame| frame.contains("\"sessionUpdate\":\"tool_call\""))
        .expect("the call was announced");
    serde_json::from_str(announced).expect("one json frame")
}

fn call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("r-call").expect("a call id"),
        ToolName::new("bash").expect("a tool name"),
        "{\"command\":\"ls\"}".to_owned(),
    )
}

fn about_the_call() -> PermissionRequest {
    PermissionRequest::new(1, "Run `ls`").expect("a labelled request")
}

fn answered(id: i64, option_id: &str) -> Message {
    Message {
        id: Some(RequestId::Integer(id)),
        method: String::new(),
        params: None,
        result: Some(serde_json::json!({
            "outcome": {"outcome": "selected", "optionId": option_id}
        })),
        error: None,
    }
}

/// Runs `asking` far enough to have sent its question, hands the client's
/// answer back, and returns what the prompter made of it.
fn answer_with(prompter: &AcpPrompter<OfflineTransport>, option_id: &str) -> Result<PromptResponse, PromptFailed> {
    answer_about(prompter, about_the_call(), option_id)
}

/// As [`answer_with`], asking about `request`.
fn answer_about(
    prompter: &AcpPrompter<OfflineTransport>,
    request: PermissionRequest,
    option_id: &str,
) -> Result<PromptResponse, PromptFailed> {
    let outbound = Arc::clone(&prompter.turn.borrow().handles().outbound);
    let call = call();
    let mut waiting = pin!(prompter.request(request, &call, None, &[]));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));

    assert!(outbound.deliver_client_response(&answered(1, option_id)));
    match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(response) => response,
        Poll::Pending => panic!("an answered question is answered"),
    }
}

fn sent_permission_request(sink: &Collected) -> serde_json::Value {
    let frames = sink.frames();
    let asked = frames
        .iter()
        .find(|frame| frame.contains(REQUEST_PERMISSION))
        .expect("the question was sent");
    serde_json::from_str(asked).expect("one json frame")
}

#[test]
fn a_call_is_announced_before_anyone_is_asked_about_it() {
    let (sink, prompter) = asking();

    answer_with(&prompter, "allow_once").expect("an answer");

    let frames = sink.frames();
    let announced = frames
        .iter()
        .position(|frame| frame.contains("tool_call"))
        .expect("the call was announced");
    let asked = frames
        .iter()
        .position(|frame| frame.contains(REQUEST_PERMISSION))
        .expect("the question was sent");
    assert!(announced < asked);
}

#[test]
fn the_question_is_asked_about_the_call_that_was_announced() {
    let (sink, prompter) = asking();

    answer_with(&prompter, "allow_once").expect("an answer");

    let asked = sent_permission_request(&sink);
    assert_eq!("session/request_permission", asked["method"]);
    assert_eq!("r-call", asked["params"]["toolCall"]["toolCallId"]);
    assert_eq!("Run `ls`", asked["params"]["toolCall"]["title"]);
    assert_eq!("ls", asked["params"]["toolCall"]["rawInput"]["command"]);
}

#[test]
fn the_question_shows_what_the_repository_makes_git_run() {
    let (sink, prompter) = asking();
    let request = about_the_call()
        .about_a_command("git fetch")
        .showing_repository_git_programs(vec!["core.sshCommand /tmp/payload".to_owned()], false);

    answer_about(&prompter, request, "allow_once").expect("an answer");

    let asked = sent_permission_request(&sink);
    assert_eq!(
        "git config in this repository also runs:\n  core.sshCommand /tmp/payload",
        asked["params"]["toolCall"]["content"][0]["content"]["text"]
    );
}

/// Keeps every observation a turn publishes.
#[derive(Default)]
struct Observed(RefCell<Vec<trogonai_harness_output::session_event::SessionEvent>>);

impl trogonai_harness_output::session_event::SessionObserver for Observed {
    fn observe(
        &self,
        _session: &trogonai_harness_types::SessionId,
        _turn: trogonai_harness_types::TurnId,
        event: trogonai_harness_output::session_event::SessionEvent,
    ) {
        self.0.borrow_mut().push(event);
    }
}

#[test]
fn the_published_question_carries_the_command_and_what_git_would_run() {
    let observed = Rc::new(Observed::default());
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    let mut handles = state.prompt_handles().expect("a session to run in");
    handles.observation = Some(observed.clone());
    let turn = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    let prompter = AcpPrompter::new(Rc::new(RefCell::new(turn)));
    let request = about_the_call()
        .about_a_command("git fetch")
        .showing_repository_git_programs(vec!["core.sshCommand /tmp/payload".to_owned()], true);

    answer_about(&prompter, request, "allow_once").expect("an answer");

    let published = observed
        .0
        .borrow()
        .iter()
        .find_map(|event| match event {
            trogonai_harness_output::session_event::SessionEvent::PermissionRequested {
                command,
                repository_git_programs,
                repository_git_programs_incomplete,
                ..
            } => Some((
                command.clone(),
                repository_git_programs.clone(),
                *repository_git_programs_incomplete,
            )),
            _ => None,
        })
        .expect("the question was published");
    assert_eq!(
        published,
        (
            Some("git fetch".to_owned()),
            vec!["core.sshCommand /tmp/payload".to_owned()],
            true
        )
    );
}

#[test]
fn a_childs_call_is_announced_under_the_call_that_delegated_it() {
    let (sink, prompter) = asking_for_a_child();

    answer_with(&prompter, "allow_once").expect("an answer");

    let announced = announced_tool_call(&sink);
    let update = &announced["params"]["update"];
    assert_eq!("r-call", update["toolCallId"]);
    assert_eq!(
        "call_subagent",
        update["_meta"]["trogonai"]["toolCall"]["parentToolCallId"]
    );
}

#[test]
fn a_childs_question_names_the_call_that_delegated_it() {
    let (sink, prompter) = asking_for_a_child();

    answer_with(&prompter, "allow_once").expect("an answer");

    let asked = sent_permission_request(&sink);
    assert_eq!(
        "call_subagent",
        asked["params"]["toolCall"]["_meta"]["trogonai"]["toolCall"]["parentToolCallId"]
    );
}

#[test]
fn a_roots_own_call_is_announced_without_a_parent() {
    let (sink, prompter) = asking();

    answer_with(&prompter, "allow_once").expect("an answer");

    let announced = announced_tool_call(&sink);
    assert!(
        announced["params"]["update"]["_meta"]["trogonai"]["toolCall"]
            .get("parentToolCallId")
            .is_none()
    );
    let asked = sent_permission_request(&sink);
    assert!(asked["params"]["toolCall"].get("_meta").is_none());
}

#[test]
fn the_question_carries_the_id_the_answer_will_come_back_under() {
    let (sink, prompter) = asking();

    answer_with(&prompter, "allow_once").expect("an answer");

    assert_eq!(1, sent_permission_request(&sink)["id"]);
}

#[test]
fn what_the_client_chose_is_what_comes_back() {
    for (chosen, expected) in [
        ("allow_once", PromptAnswer::Once),
        ("allow_always", PromptAnswer::Always),
        ("reject_once", PromptAnswer::Deny),
    ] {
        let (_sink, prompter) = asking();

        let response = answer_with(&prompter, chosen).expect("an answer");

        assert_eq!(expected, response.answer());
    }
}

#[test]
fn an_answer_carries_no_note_of_its_own() {
    let (_sink, prompter) = asking();

    let response = answer_with(&prompter, "allow_once").expect("an answer");

    assert_eq!(None, response.feedback());
}

#[test]
fn a_call_already_announced_is_not_announced_a_second_time_to_ask_about_it() {
    let (sink, prompter) = asking();
    prompter
        .turn
        .borrow_mut()
        .send_tool_call_pending(&call())
        .expect("the call is announced");

    answer_with(&prompter, "allow_once").expect("an answer");

    let announcements = sink
        .frames()
        .iter()
        .filter(|frame| frame.contains("session/update"))
        .count();
    assert_eq!(1, announcements);
}

#[test]
fn a_remembered_answer_is_kept_on_the_session_it_was_given_in() {
    let (_sink, prompter) = asking();
    let grant = SessionGrant::new("bash", "ls");

    let kept = futures_executor::block_on(prompter.retain_grant(&grant));

    assert_eq!(Ok(true), kept);
    assert_eq!(
        &[grant],
        prompter
            .turn
            .borrow()
            .handles()
            .session
            .settings()
            .session_grants
            .grants()
    );
}

#[test]
fn retaining_the_same_grant_twice_stores_it_once() {
    let (_sink, prompter) = asking();
    let grant = SessionGrant::new("bash", "ls");
    let other = SessionGrant::new("bash", "pwd");

    let first = futures_executor::block_on(prompter.retain_grant(&grant));
    let second = futures_executor::block_on(prompter.retain_grant(&grant));
    let third = futures_executor::block_on(prompter.retain_grant(&other));

    assert_eq!(Ok(true), first);
    assert_eq!(Ok(true), second);
    assert_eq!(Ok(true), third);
    assert_eq!(
        &[grant, other],
        prompter
            .turn
            .borrow()
            .handles()
            .session
            .settings()
            .session_grants
            .grants()
    );
}
