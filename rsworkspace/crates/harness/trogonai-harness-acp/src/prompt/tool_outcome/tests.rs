use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver};
use trogonai_harness_types::{ModeId, SessionId, ToolCallId as Id, ToolName, ToolOutcomeKind, TurnId};

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::RequestId;
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;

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

fn outcomes() -> (Collected, AcpToolOutcomes<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let turn = Rc::new(RefCell::new(AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&dispatched()),
    )));
    (sink, AcpToolOutcomes::new(turn))
}

fn a_call() -> ToolCall {
    ToolCall::local(
        Id::new("r-call").expect("a usable call id"),
        ToolName::new("read_file").expect("a usable tool name"),
        "{}".to_owned(),
    )
}

#[test]
fn a_completion_that_reaches_the_client_is_published() {
    let (sink, outcomes) = outcomes();
    let completion = DeferredToolCompletion::new("r-call", "done");

    let outcome = futures_executor::block_on(outcomes.publish(&completion));

    assert_eq!(TransportPublicationOutcome::Published, outcome);
    assert_eq!(1, sink.frames().len());
}

#[test]
fn a_completion_naming_no_real_call_id_is_reported_failed() {
    let (_sink, outcomes) = outcomes();
    let completion = DeferredToolCompletion::new("", "done");

    let outcome = futures_executor::block_on(outcomes.publish(&completion));

    assert_eq!(TransportPublicationOutcome::Failed, outcome);
}

#[test]
fn a_rejected_call_is_announced_and_then_shown_as_failed() {
    let (sink, outcomes) = outcomes();

    futures_executor::block_on(RejectedCallRecorder::record(&outcomes, &a_call(), "blocked", None));

    let frames = sink.frames();
    assert_eq!(
        2,
        frames.len(),
        "a call nothing has announced yet is announced pending, then failed"
    );
}

#[test]
fn typed_denial_and_generic_failures_keep_distinct_source_observations() {
    #[derive(Default)]
    struct Events(RefCell<Vec<SessionEvent>>);
    impl SessionObserver for Events {
        fn observe(&self, _: &SessionId, _: TurnId, event: SessionEvent) {
            self.0.borrow_mut().push(event);
        }
    }

    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let events = Rc::new(Events::default());
    state.observation = Some(events.clone());
    let handles = state.prompt_handles().expect("a session to run in");
    let turn = Rc::new(RefCell::new(AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&dispatched()),
    )));
    let outcomes = AcpToolOutcomes::new(turn);
    let call = |id: &str| {
        let mut call = a_call();
        call.id = Id::new(id).expect("call identity");
        call
    };
    futures_executor::block_on(RejectedCallRecorder::record_denied(
        &outcomes,
        &call("typed-denial"),
        "identical opaque result",
        None,
    ));
    futures_executor::block_on(RejectedCallRecorder::record(
        &outcomes,
        &call("generic-rejection"),
        "identical opaque result",
        None,
    ));
    futures_executor::block_on(FailedCallRecorder::record(
        &outcomes,
        &call("preflight-failure"),
        "identical opaque result",
        None,
    ));
    let observations = events.0.borrow();
    let finished: Vec<_> = observations
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ToolFinished {
                call_id,
                outcome,
                result,
            } => Some((call_id.as_str(), *outcome, result.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        finished,
        [
            ("typed-denial", ToolOutcomeKind::Denied, Some("identical opaque result")),
            (
                "generic-rejection",
                ToolOutcomeKind::Failed,
                Some("identical opaque result")
            ),
            (
                "preflight-failure",
                ToolOutcomeKind::Failed,
                Some("identical opaque result")
            ),
        ]
    );
    let failed_frames = sink
        .frames()
        .iter()
        .filter(|frame| frame.contains("\"status\":\"failed\""))
        .count();
    assert_eq!(failed_frames, 3);
}
