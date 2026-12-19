use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::task::noop_waker_ref;
use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai::{
    CommandDisposition, Error, EventEnvelope, ModelId, PermissionAction, PermissionAnswer,
    PermissionMode, PermissionOption, PermissionRequestId, PermissionResponseError, PermissionRule,
    PermissionRuleSet, Prompt, RequestId, Run, Session, SessionEvent, StopReason, System,
    TurnOutcome, TurnPresentationOutcome,
};
use trogonai_harness_sdk_external_consumer_acceptance::typed_prompt;
use trogonai_native::LocalHost;

const BEFORE: &str = "permission-read-before-question";
const AFTER: &str = "permission-read-after-observed-question";
const ARGUMENTS: &str = r#"{"path":"proof.txt"}"#;
const PROMPT: &str = "Read proof.txt once through the registered read_file tool.";
const WAIT: Duration = Duration::from_secs(10);
const TURN_WATCHDOG: Duration = Duration::from_secs(15);
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let path = parent.join(format!(
            "trogonai-sdk-permission-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("proof.txt"), BEFORE).unwrap();
        Self(path)
    }

    fn after_question(&self) {
        std::fs::write(self.0.join("proof.txt"), AFTER).unwrap();
    }

    fn assert_bytes(&self, expected: &str) {
        assert_eq!(
            std::fs::read_to_string(self.0.join("proof.txt")).unwrap(),
            expected
        );
        assert_eq!(std::fs::read_dir(&self.0).unwrap().count(), 1);
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[derive(Clone, Copy)]
enum Expected {
    AllowedAfterQuestion,
    Rejected,
    NeverContinue,
    DefaultAuto,
}

struct Provider {
    calls: AtomicUsize,
    expected: Expected,
}

impl Provider {
    fn new(expected: Expected) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            expected,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

fn complete(text: &str) -> EventStream {
    Box::pin(futures_util::stream::iter([
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]))
}

#[async_trait]
impl StreamProvider for Provider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(request.model.as_str(), "gpt-4");
        assert!(
            request
                .tools
                .iter()
                .any(|tool| tool.name.as_str() == "read_file")
        );
        assert!(!request.tools.iter().any(|tool| matches!(
            tool.name.as_str(),
            "write_file" | "edit_file" | "shell" | "run_command"
        )));
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        let last_user = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User { content, .. } => Some(typed_prompt(content)),
                _ => None,
            })
            .unwrap();
        if last_user == "after drop" {
            assert!(matches!(self.expected, Expected::NeverContinue));
            assert_eq!(
                index, 1,
                "the abandoned tool cannot activate another model request"
            );
            assert!(!request.messages.iter().any(|message|matches!(message,
                Message::ToolResult{content,..} if content.contains(BEFORE)||content.contains(AFTER))));
            return Ok(complete("fresh-after-drop"));
        }
        assert_eq!(last_user, PROMPT);
        match index {
            0 => {
                let call = ToolCall::local(
                    ToolCallId::new("permission-read").unwrap(),
                    ToolName::new("read_file").unwrap(),
                    ARGUMENTS.to_owned(),
                );
                Ok(Box::pin(futures_util::stream::iter(vec![
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: call.id.clone(),
                        chunk: call.arguments_json.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ])))
            }
            1 => {
                let results: Vec<_> = request
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        Message::ToolResult {
                            tool_call_id,
                            tool_name,
                            content,
                            status,
                            ..
                        } if tool_call_id.as_str() == "permission-read"
                            && tool_name.as_str() == "read_file" =>
                        {
                            Some((content, *status))
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    results.len(),
                    1,
                    "the correlated real tool has one logical result"
                );
                match self.expected {
                    Expected::AllowedAfterQuestion => {
                        assert_eq!(results[0].1, ToolStatus::Success);
                        assert!(results[0].0.contains(AFTER));
                        assert!(!results[0].0.contains(BEFORE));
                    }
                    Expected::DefaultAuto => {
                        assert_eq!(results[0].1, ToolStatus::Success);
                        assert!(results[0].0.contains(BEFORE));
                    }
                    Expected::Rejected => {
                        assert_eq!(results[0].1, ToolStatus::Denied);
                        assert!(!results[0].0.contains(BEFORE) && !results[0].0.contains(AFTER));
                    }
                    Expected::NeverContinue => {
                        panic!("cancelled permission cannot continue the model")
                    }
                }
                Ok(complete("permission-complete"))
            }
            _ => panic!("a bounded permission turn cannot redispatch the model"),
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

fn configured(workspace: &Workspace, provider: Arc<Provider>, ask: bool) -> System {
    let profile = LocalHost::read_only(&workspace.0)
        .unwrap()
        .profile()
        .unwrap();
    let profile = if ask {
        let rules = PermissionRuleSet::new(vec![PermissionRule::new(
            "read_file",
            "proof.txt",
            PermissionAction::Ask,
        )]);
        profile
            .with_permission_rules(PermissionMode::Ask, rules)
            .expect("the SDK must admit an explicit host-owned Ask rule for this exact read target")
    } else {
        profile
    };
    System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider)
        .build()
        .unwrap()
}

fn poll<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(noop_waker_ref()))
}

fn bounded<F: Future>(future: F) -> F::Output {
    let deadline = Instant::now() + WAIT;
    let mut future = Box::pin(future);
    loop {
        if let Poll::Ready(value) = poll(future.as_mut()) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "public SDK operation exceeded unchanged10second wait"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn start<'a>(session: &'a Session, id: &str) -> Run<'a> {
    bounded(session.start(Prompt::identified(RequestId::new(id).unwrap(), PROMPT))).unwrap()
}

fn question(
    run: &mut Run<'_>,
    session: &Session,
    provider: &Provider,
    events: &mut Vec<EventEnvelope>,
) -> PermissionAnswer {
    let deadline = Instant::now() + TURN_WATCHDOG;
    loop {
        assert!(
            events.len() < 512 && Instant::now() < deadline,
            "actual permission observation required"
        );
        let envelope = bounded(run.next())
            .expect("turn must wait for real permission")
            .unwrap();
        assert_eq!(envelope.session_id, *session.id());
        assert!(
            !matches!(&envelope.event, SessionEvent::ToolFinished { .. }),
            "no tool result can precede its permission decision"
        );
        let answer = match &envelope.event {
            SessionEvent::PermissionRequested {
                request_id,
                call_id,
                tool_name,
                arguments_json,
                ..
            } => {
                assert_eq!(call_id.as_str(), "permission-read");
                assert_eq!(tool_name.as_str(), "read_file");
                assert_eq!(arguments_json, ARGUMENTS);
                Some(PermissionAnswer {
                    session_id: envelope.session_id.clone(),
                    request_id: *request_id,
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    arguments_json: arguments_json.clone(),
                    choice: PermissionOption::AllowOnce,
                })
            }
            _ => None,
        };
        events.push(envelope);
        if let Some(answer) = answer {
            assert_eq!(
                provider.calls(),
                1,
                "no model continuation before permission"
            );
            return answer;
        }
    }
}

fn parked(run: &mut Run<'_>, events: &mut Vec<EventEnvelope>, provider: &Provider) {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(events.len() < 512 && Instant::now() < deadline);
        match run.poll_next_unpin(&mut Context::from_waker(noop_waker_ref())) {
            Poll::Pending => break,
            Poll::Ready(Some(event)) => {
                let event = event.unwrap();
                assert!(!matches!(
                    event.event,
                    SessionEvent::ToolFinished { .. } | SessionEvent::TurnFinished { .. }
                ));
                events.push(event);
            }
            Poll::Ready(None) => panic!("a pending permission cannot settle before an answer"),
        }
    }
    assert_eq!(provider.calls(), 1);
}

fn finish(mut run: Run<'_>, events: &mut Vec<EventEnvelope>) -> TurnOutcome {
    let deadline = Instant::now() + TURN_WATCHDOG;
    while let Some(event) = bounded(run.next()) {
        assert!(
            events.len() < 512 && Instant::now() < deadline,
            "bounded permission turn completion"
        );
        events.push(event.unwrap());
    }
    bounded(run.finish()).expect("real terminal receipt and outcome")
}

fn response_error(
    result: Result<trogonai::CommandReceipt, Error>,
    expected: PermissionResponseError,
) {
    assert!(matches!(result,Err(Error::PermissionResponse(actual)) if actual==expected));
}

fn no_read_result(events: &[EventEnvelope]) {
    assert!(!events.iter().any(|event|matches!(&event.event,
        SessionEvent::ToolFinished{result:Some(result),..} if result.contains(BEFORE)||result.contains(AFTER))));
}

#[test]
fn an_exact_observed_permission_answer_executes_the_admitted_native_read_once() {
    let workspace = Workspace::new();
    let provider = Provider::new(Expected::AllowedAfterQuestion);
    let system = configured(&workspace, provider.clone(), true);
    let session = bounded(system.open()).unwrap();
    let mut run = start(&session, "allow-read");
    let mut events = Vec::new();
    let answer = question(&mut run, &session, &provider, &mut events);
    parked(&mut run, &mut events, &provider);
    workspace.after_question();
    let command = RequestId::new("approve-observed-read").unwrap();
    let receipt = session
        .respond_permission(command.clone(), answer.clone())
        .expect("the exact observed question can be answered while Run lives");
    assert_eq!(receipt.request_id, command);
    assert_eq!(receipt.disposition, CommandDisposition::Accepted);
    assert_eq!(
        session
            .respond_permission(command.clone(), answer.clone())
            .unwrap(),
        receipt
    );
    let mut changed = answer.clone();
    changed.choice = PermissionOption::RejectOnce;
    assert!(matches!(
        session.respond_permission(command, changed),
        Err(Error::RequestConflict)
    ));
    response_error(
        session.respond_permission(RequestId::new("second-answer").unwrap(), answer),
        PermissionResponseError::NotPending,
    );
    let outcome = finish(run, &mut events);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "permission-complete");
    assert_eq!(provider.calls(), 2);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.event,
        SessionEvent::ToolFinished{call_id,result:Some(result),..}
        if call_id.as_str()=="permission-read"&&result.contains(AFTER)))
            .count(),
        1
    );
    workspace.assert_bytes(AFTER);
}

#[test]
fn wrong_session_id_call_tool_and_arguments_cannot_answer_a_pending_read() {
    let workspace = Workspace::new();
    let provider = Provider::new(Expected::Rejected);
    let system = configured(&workspace, provider.clone(), true);
    let session = bounded(system.open()).unwrap();
    let other_provider = Provider::new(Expected::Rejected);
    let other_system = configured(&workspace, other_provider.clone(), true);
    let other = bounded(other_system.open()).unwrap();
    assert_ne!(session.id(), other.id());
    let mut run = start(&session, "wrong-answer-boundaries");
    let mut events = Vec::new();
    let answer = question(&mut run, &session, &provider, &mut events);
    let mut other_run = start(&other, "other-session-read");
    let mut other_events = Vec::new();
    let other_answer = question(&mut other_run, &other, &other_provider, &mut other_events);
    let mut foreign = answer.clone();
    foreign.request_id = other_answer.request_id;
    response_error(
        other.respond_permission(RequestId::new("wrong-session").unwrap(), foreign),
        PermissionResponseError::WrongSession,
    );
    parked(&mut other_run, &mut other_events, &other_provider);
    let mut wrong = answer.clone();
    wrong.request_id = PermissionRequestId::new(answer.request_id.get().checked_add(1).unwrap());
    response_error(
        session.respond_permission(RequestId::new("wrong-question").unwrap(), wrong),
        PermissionResponseError::NotPending,
    );
    let mut wrong = answer.clone();
    wrong.call_id = ToolCallId::new("different-call").unwrap();
    response_error(
        session.respond_permission(RequestId::new("wrong-call").unwrap(), wrong),
        PermissionResponseError::QuestionMismatch,
    );
    let mut wrong = answer.clone();
    wrong.tool_name = ToolName::new("list_files").unwrap();
    response_error(
        session.respond_permission(RequestId::new("wrong-tool").unwrap(), wrong),
        PermissionResponseError::QuestionMismatch,
    );
    let mut wrong = answer.clone();
    wrong.arguments_json = r#"{ "path": "proof.txt" }"#.to_owned();
    response_error(
        session.respond_permission(RequestId::new("changed-exact-arguments").unwrap(), wrong),
        PermissionResponseError::QuestionMismatch,
    );
    parked(&mut run, &mut events, &provider);
    let rejected = PermissionAnswer {
        choice: PermissionOption::RejectOnce,
        ..answer
    };
    assert_eq!(
        session
            .respond_permission(
                RequestId::new("reject-after-wrong-answers").unwrap(),
                rejected
            )
            .unwrap()
            .disposition,
        CommandDisposition::Accepted
    );
    let outcome = finish(run, &mut events);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(provider.calls(), 2);
    no_read_result(&events);
    let other_answer = PermissionAnswer {
        choice: PermissionOption::RejectOnce,
        ..other_answer
    };
    assert_eq!(
        other
            .respond_permission(
                RequestId::new("reject-unconsumed-other-question").unwrap(),
                other_answer
            )
            .unwrap()
            .disposition,
        CommandDisposition::Accepted
    );
    assert_eq!(
        finish(other_run, &mut other_events).outcome,
        TurnPresentationOutcome::Completed
    );
    assert_eq!(other_provider.calls(), 2);
    no_read_result(&other_events);
    workspace.assert_bytes(BEFORE);
}

#[test]
fn rejecting_the_actual_read_question_returns_denial_without_file_content() {
    let workspace = Workspace::new();
    let provider = Provider::new(Expected::Rejected);
    let system = configured(&workspace, provider.clone(), true);
    let session = bounded(system.open()).unwrap();
    let mut run = start(&session, "reject-read");
    let mut events = Vec::new();
    let mut answer = question(&mut run, &session, &provider, &mut events);
    parked(&mut run, &mut events, &provider);
    answer.choice = PermissionOption::RejectOnce;
    assert_eq!(
        session
            .respond_permission(
                RequestId::new("reject-exact-question").unwrap(),
                answer.clone()
            )
            .unwrap()
            .disposition,
        CommandDisposition::Accepted
    );
    response_error(
        session.respond_permission(
            RequestId::new("late-allow").unwrap(),
            PermissionAnswer {
                choice: PermissionOption::AllowOnce,
                ..answer
            },
        ),
        PermissionResponseError::NotPending,
    );
    let outcome = finish(run, &mut events);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(provider.calls(), 2);
    no_read_result(&events);
    workspace.assert_bytes(BEFORE);
}

#[test]
fn independent_cancellation_releases_a_live_permission_wait_and_rejects_late_approval() {
    let workspace = Workspace::new();
    let provider = Provider::new(Expected::NeverContinue);
    let system = configured(&workspace, provider.clone(), true);
    let session = bounded(system.open()).unwrap();
    let cancellation = session
        .cancellation_handle()
        .expect("scoped cancellation capability");
    let mut run = start(&session, "cancel-read");
    let mut events = Vec::new();
    let answer = question(&mut run, &session, &provider, &mut events);
    parked(&mut run, &mut events, &provider);
    let mut blocked = Box::pin(run.next());
    assert!(poll(blocked.as_mut()).is_pending());
    let began = Instant::now();
    cancellation.cancel();
    assert!(
        began.elapsed() < WAIT,
        "cancellation does not await the runtime mutable state lock"
    );
    response_error(
        session.respond_permission(RequestId::new("cancelled-late-answer").unwrap(), answer),
        PermissionResponseError::NotPending,
    );
    drop(blocked);
    let outcome = finish(run, &mut events);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Interrupted);
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(provider.calls(), 1);
    no_read_result(&events);
    workspace.assert_bytes(BEFORE);
}

#[test]
fn dropping_the_borrowed_run_revokes_its_question_without_reviving_the_read() {
    let workspace = Workspace::new();
    let provider = Provider::new(Expected::NeverContinue);
    let system = configured(&workspace, provider.clone(), true);
    let session = bounded(system.open()).unwrap();
    let mut run = start(&session, "drop-read");
    let mut events = Vec::new();
    let answer = question(&mut run, &session, &provider, &mut events);
    parked(&mut run, &mut events, &provider);
    drop(run);
    response_error(
        session.respond_permission(RequestId::new("dropped-late-answer").unwrap(), answer),
        PermissionResponseError::NotPending,
    );
    assert_eq!(provider.calls(), 1);
    let run = bounded(session.start(Prompt::identified(
        RequestId::new("fresh-after-drop").unwrap(),
        "after drop",
    )))
    .unwrap();
    let mut fresh_events = Vec::new();
    let outcome = finish(run, &mut fresh_events);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.text, "fresh-after-drop");
    assert_eq!(provider.calls(), 2);
    no_read_result(&fresh_events);
    workspace.assert_bytes(BEFORE);
}

#[test]
fn the_default_auto_read_only_profile_does_not_gain_a_permission_wait() {
    let workspace = Workspace::new();
    let provider = Provider::new(Expected::DefaultAuto);
    let system = configured(&workspace, provider.clone(), false);
    let session = bounded(system.open()).unwrap();
    let run = start(&session, "default-auto-read");
    let mut events = Vec::new();
    let outcome = finish(run, &mut events);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(provider.calls(), 2);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.event, SessionEvent::PermissionRequested { .. }))
    );
    workspace.assert_bytes(BEFORE);
}
