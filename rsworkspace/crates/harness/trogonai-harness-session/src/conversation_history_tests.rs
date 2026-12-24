use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::id::ModelId;
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};

use trogonai_harness_types::history::{CancellationOrigin, InterruptedTerminalReason};
use trogonai_harness_types::persisted_result::PersistedToolStatus;

use super::*;
use crate::conversation_event::{
    ArtifactCompleteness, ConversationAssistant, ConversationEnvelope, ConversationEvent, ConversationText,
    ConversationTurnCompleted, ConversationUser, FinalToolIdentity, encode_conversation_frame,
};

fn call_frame(seq: u64, call_id: &str) -> String {
    frame(
        seq,
        ConversationEvent::ToolCall(ConversationToolCall {
            call_id: call_id.to_owned(),
            tool_name: "shell".to_owned(),
            arguments_json: r#"{"command":"printf done"}"#.to_owned(),
            argument_integrity: trogonai_harness_types::chat::ArgumentIntegrity::Valid,
            provisional_id: None,
            issued_as: None,
            provider_result: None,
            final_identity: FinalToolIdentity::Valid,
            provenance: ToolExecutionProvenance::TrogonaiLocal,
        }),
    )
}

fn crash_interruption_frame(seq: u64) -> String {
    frame(
        seq,
        ConversationEvent::Interrupted(ConversationInterruption {
            definition: None,
            reason: InterruptedTerminalReason::Failed,
            partial_text: None,
            command_replay_ref: None,
            command_replay_bytes: None,
            command_artifact_ref: None,
            files: Vec::new(),
            turn_summary: None,
            cancellation_origin: CancellationOrigin::Turn,
        }),
    )
}

fn frame(seq: u64, event: ConversationEvent) -> String {
    encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: crate::conversation_frame::CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 1,
        event,
    })
    .expect("a frame")
}

fn replay() -> ProviderReplay {
    ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("test").expect("a model"),
        },
        parts_json: r#"[{"type":"reasoning","text":""}]"#.to_owned(),
    }
}

#[test]
fn reasoning_only_assistant_units_stay_before_the_final_reply() {
    let log = format!(
        "{}{}{}{}",
        frame(
            1,
            ConversationEvent::User(ConversationUser {
                text: "question".to_owned(),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            })
        ),
        frame(
            2,
            ConversationEvent::Assistant(ConversationAssistant {
                text: String::new(),
                provider_replay: Some(replay()),
                standalone_response: false,
            }),
        ),
        frame(
            3,
            ConversationEvent::Assistant(ConversationAssistant {
                text: "answer".to_owned(),
                provider_replay: None,
                standalone_response: false,
            }),
        ),
        frame(
            4,
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ),
    );
    let mut reader = ConversationHistoryReader::over(&log);
    let turn = reader.next().expect("a turn").expect("one turn");
    let HistoryTurn::Assistant(entry) = turn else {
        panic!("expected an assistant turn");
    };
    assert_eq!(entry.assistant, "answer");
    assert_eq!(entry.execution.tool_steps.len(), 1);
    assert_eq!(
        entry.execution.tool_steps[0]
            .provider_replay
            .as_ref()
            .map(|value| value.parts_json.as_str()),
        Some(r#"[{"type":"reasoning","text":""}]"#)
    );
}

#[test]
fn an_empty_final_response_is_still_a_distinct_boundary() {
    let replay_value = replay();
    let mut events = Vec::new();
    crate::conversation_event::append_history_turn_conversation_events(
        &mut events,
        &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
            definition: None,
            user: UserTurn::new("question"),
            assistant: String::new(),
            execution: ExecutionMemory {
                tool_steps: vec![ToolExecutionStep::default().replaying(replay_value.clone())],
                ..ExecutionMemory::default()
            },
            provider_replay: None,
        })),
    )
    .expect("events from a history turn");
    let log: String = events
        .into_iter()
        .enumerate()
        .map(|(index, event)| frame(u64::try_from(index + 1).expect("a sequence"), event))
        .collect();
    let mut reader = ConversationHistoryReader::over(&log);
    let turn = reader.next().expect("a turn").expect("one turn");
    let HistoryTurn::Assistant(entry) = turn else {
        panic!("expected an assistant turn");
    };
    assert_eq!(entry.execution.tool_steps.len(), 1);
    assert!(entry.assistant.is_empty());
    assert!(entry.provider_replay.is_none());
}

#[test]
fn steering_arrives_as_its_own_event_between_assistant_prefixes() {
    let log = format!(
        "{}{}{}{}",
        frame(
            1,
            ConversationEvent::User(ConversationUser {
                text: "request".to_owned(),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            })
        ),
        frame(
            2,
            ConversationEvent::Assistant(ConversationAssistant {
                text: "prefix".to_owned(),
                provider_replay: None,
                standalone_response: false,
            }),
        ),
        frame(
            3,
            ConversationEvent::Steering(ConversationText {
                text: "human update".to_owned(),
            }),
        ),
        frame(
            4,
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ),
    );
    let mut reader = ConversationHistoryReader::over(&log);
    let turn = reader.next().expect("a turn").expect("one turn");
    let HistoryTurn::Assistant(entry) = turn else {
        panic!("expected an assistant turn");
    };
    assert_eq!(entry.execution.steering.len(), 1);
    assert_eq!(entry.execution.steering[0].text, "human update");
}

#[test]
fn a_crash_after_the_tool_call_but_before_its_result_keeps_the_text_that_issued_it() {
    let log = format!(
        "{}{}{}{}",
        frame(
            1,
            ConversationEvent::User(ConversationUser {
                text: "do it".to_owned(),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            })
        ),
        frame(
            2,
            ConversationEvent::Assistant(ConversationAssistant {
                text: "running the shell command now".to_owned(),
                provider_replay: None,
                standalone_response: false,
            }),
        ),
        call_frame(3, "q-call"),
        crash_interruption_frame(4),
    );
    let mut reader = ConversationHistoryReader::over(&log);
    let turn = reader.next().expect("a turn").expect("one turn");
    let HistoryTurn::Interrupted(entry) = turn else {
        panic!("expected an interrupted turn");
    };
    assert_eq!(entry.assistant.as_deref(), Some("running the shell command now"));
    assert_eq!(entry.tool_call.as_ref().map(|call| call.id.as_str()), Some("q-call"));
}

#[test]
fn a_finished_steps_text_does_not_attach_to_a_later_textless_active_call() {
    let log = format!(
        "{}{}{}{}{}{}",
        frame(
            1,
            ConversationEvent::User(ConversationUser {
                text: "do two things".to_owned(),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            })
        ),
        frame(
            2,
            ConversationEvent::Assistant(ConversationAssistant {
                text: "first, the shell command".to_owned(),
                provider_replay: None,
                standalone_response: false,
            }),
        ),
        call_frame(3, "q-call"),
        frame(
            4,
            ConversationEvent::ToolResult(Box::new(ConversationToolResult {
                call_id: "q-call".to_owned(),
                tool_name: "shell".to_owned(),
                status: PersistedToolStatus::Success,
                artifact_ref: "artifact-1".to_owned(),
                tool_image_handle: None,
                output_fragments: Vec::new(),
                output_bytes: Some(4),
                stored_bytes: 4,
                completeness: ArtifactCompleteness::Complete,
                preview: Some("done".to_owned()),
                provider_native: false,
                review_feedback: false,
                created_at_ms: 0,
                permission_feedback: Vec::new(),
                committed_file_presentation: None,
                command_replay_ref: None,
                command_replay_bytes: None,
                command_process_presentation: None,
                terminal_action_presentation: None,
            })),
        ),
        call_frame(5, "z-call"),
        crash_interruption_frame(6),
    );
    let mut reader = ConversationHistoryReader::over(&log);
    let turn = reader.next().expect("a turn").expect("one turn");
    let HistoryTurn::Interrupted(entry) = turn else {
        panic!("expected an interrupted turn");
    };
    assert_eq!(entry.execution.tool_steps.len(), 1);
    assert_eq!(
        entry.execution.tool_steps[0].assistant.as_deref(),
        Some("first, the shell command")
    );
    assert_eq!(entry.tool_call.as_ref().map(|call| call.id.as_str()), Some("z-call"));
    assert_eq!(entry.assistant, None);
}

#[test]
fn a_repaired_steps_text_is_not_duplicated_as_a_provider_replay_step() {
    let log = format!(
        "{}{}{}{}",
        frame(
            1,
            ConversationEvent::User(ConversationUser {
                text: "do it".to_owned(),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            })
        ),
        frame(
            2,
            ConversationEvent::Assistant(ConversationAssistant {
                text: "running the shell command now".to_owned(),
                provider_replay: Some(replay()),
                standalone_response: false,
            }),
        ),
        call_frame(3, "q-call"),
        crash_interruption_frame(4),
    );
    let mut reader = ConversationHistoryReader::over(&log);
    let turn = reader.next().expect("a turn").expect("one turn");
    let HistoryTurn::Interrupted(entry) = turn else {
        panic!("expected an interrupted turn");
    };
    assert_eq!(entry.assistant.as_deref(), Some("running the shell command now"));
    assert!(
        entry.execution.tool_steps.is_empty(),
        "the repaired step's text must live only on the interrupted turn, not duplicated into a replay step"
    );
    assert_eq!(entry.tool_call.as_ref().map(|call| call.id.as_str()), Some("q-call"));
}

#[test]
fn a_renamed_call_keeps_the_id_its_provider_issued_through_the_conversation_log() {
    let issued = trogonai_harness_types::IssuedCallId {
        id: trogonai_harness_types::ToolCallId::new("call_0").expect("an id"),
        source: replay().source,
    };
    let call = ConversationToolCall {
        call_id: "call_0-r2".to_owned(),
        tool_name: "shell".to_owned(),
        arguments_json: "{}".to_owned(),
        argument_integrity: trogonai_harness_types::chat::ArgumentIntegrity::Valid,
        provisional_id: None,
        issued_as: Some(issued),
        provider_result: None,
        final_identity: FinalToolIdentity::Valid,
        provenance: ToolExecutionProvenance::TrogonaiLocal,
    };
    let written = frame(1, ConversationEvent::ToolCall(call.clone()));
    let ConversationEvent::ToolCall(read) = crate::conversation_event::decode_conversation_envelope(&written)
        .expect("a frame")
        .event
    else {
        panic!("a tool call is read back as one");
    };
    assert_eq!(read, call);
    assert!(!call_frame(1, "call_0").contains("issued_as"));
}
