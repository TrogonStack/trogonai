use crate::fixture::{Collected, active_session, server_state_writing};
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use std::{cell::RefCell, rc::Rc};
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver, TextOrigin};
use trogonai_harness_types::{ModeId, SessionId, ToolCall, ToolCallId, ToolName, TurnId};

#[derive(Default)]
struct Observed(RefCell<Vec<(SessionId, TurnId, SessionEvent)>>);

impl SessionObserver for Observed {
    fn observe(&self, session_id: &SessionId, turn_id: TurnId, event: SessionEvent) {
        self.0.borrow_mut().push((session_id.clone(), turn_id, event));
    }
}

#[test]
fn shared_observations_preserve_the_legacy_acp_transcript_byte_for_byte() {
    let legacy_sink = Collected::default();
    let legacy = server_state_writing(legacy_sink.clone());
    let legacy_updates = [
        crate::wire::v1::agent_message_chunk("r-message", "hello\n**source**"),
        crate::wire::v1::agent_thought_chunk("00000000000000000000000000000000", "consider"),
        crate::wire::v1::tool_call(
            "q-call",
            "custom-tool",
            "custom-tool",
            crate::wire::ToolCallKind::Other,
            crate::wire::ToolCallStatus::Pending,
            Some(&serde_json::json!({})),
            &crate::wire::ToolCallMeta::default(),
        ),
        crate::wire::v1::tool_call_update("q-call", crate::wire::ToolCallStatus::InProgress, None, None),
        crate::wire::v1::tool_call_update("q-call", crate::wire::ToolCallStatus::InProgress, Some("working"), None),
        crate::wire::v1::tool_call_update(
            "q-call",
            crate::wire::ToolCallStatus::Completed,
            Some("done"),
            Some("{\"exitCode\":0}"),
        ),
        crate::wire::v1::tool_call_update("q-call", crate::wire::ToolCallStatus::Failed, Some("failed"), None),
    ];
    for update in legacy_updates {
        let params = serde_json::from_str(&crate::wire::v1::session_update("test-session", &update)).unwrap();
        legacy
            .writer
            .lock()
            .write_notification("session/update", &params)
            .unwrap();
    }
    assert_eq!(
        legacy_sink.frames().concat(),
        include_str!("../../../tests/fixtures/acp-session-events.jsonl")
    );
    let sink = Collected::default();
    let observed = Rc::new(Observed::default());
    let mut state = server_state_writing(sink.clone());
    state.observation = Some(observed.clone());
    state.active_session = Some(active_session());
    let mut context = AcpContext::new(
        state.prompt_handles().unwrap(),
        CapturedTurnPolicy {
            mode: ModeId::new("inspect").unwrap(),
            permission_mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    )
    .with_turn(trogonai_harness_types::SourcedTurn::process(TurnId::new(7)));
    context
        .send_agent_text("r-message", "\x1b[31mhello\x1b[0m\n**source**")
        .unwrap();
    context.push_reasoning_delta("consider");
    let call = ToolCall::local(
        ToolCallId::new("q-call").unwrap(),
        ToolName::new("custom-tool").unwrap(),
        "{}".into(),
    );
    context.send_tool_call_pending(&call).unwrap();
    context.send_tool_call_progress_text(&call.id, None).unwrap();
    context
        .send_tool_call_progress_text(&call.id, Some("\x1b[32mworking\x1b[0m"))
        .unwrap();
    context.retain_tool_result(&call.id, &"x".repeat(240));
    context
        .send_tool_call_completed_with_command_result(&call.id, Some("done"), Some("{\"exitCode\":0}"))
        .unwrap();
    context.send_tool_call_error(&call.id, "failed").unwrap();
    assert_eq!(
        sink.frames().concat(),
        include_str!("../../../tests/fixtures/acp-session-events.jsonl")
    );
    let events = observed.0.borrow();
    assert_eq!(events.len(), 7);
    assert!(
        events
            .iter()
            .all(|(session, turn, _)| session.as_str() == "test-session" && *turn == TurnId::new(7))
    );
    assert_eq!(
        events[0].2,
        SessionEvent::TextChunk {
            origin: TextOrigin::Assistant,
            text: "\x1b[31mhello\x1b[0m\n**source**".into()
        }
    );
    assert!(matches!(&events[5].2, SessionEvent::ToolFinished { result: Some(result), .. } if result.len() == 240));
}
