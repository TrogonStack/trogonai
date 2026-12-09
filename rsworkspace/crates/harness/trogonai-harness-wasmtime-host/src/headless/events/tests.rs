//! Unit tests.

use super::*;

fn wrapped(event: wit::Observation) -> wit::SessionEvent {
    wit::SessionEvent {
        protocol_version: 1,
        seq: 7,
        session_id: "r-session".to_owned(),
        turn_id: 3,
        event,
    }
}

#[test]
fn every_observation_reads_back_as_the_shared_schema() {
    let cases = [
        (
            wit::Observation::TextChunk(wit::TextChunk {
                origin: wit::TextOrigin::Assistant,
                text: "hi".to_owned(),
            }),
            serde_json::json!({"type":"text_chunk","origin":"assistant","text":"hi"}),
        ),
        (
            wit::Observation::ReasoningChunk("why".to_owned()),
            serde_json::json!({"type":"reasoning_chunk","text":"why"}),
        ),
        (
            wit::Observation::ToolStarted(wit::ToolStarted {
                call_id: "q-call".to_owned(),
                tool_name: "read_file".to_owned(),
                arguments_json: Some("{}".to_owned()),
            }),
            serde_json::json!({"type":"tool_started","call_id":"q-call","tool_name":"read_file","arguments_json":"{}"}),
        ),
        (
            wit::Observation::ToolOutput(wit::ToolOutput {
                call_id: None,
                text: Some("out".to_owned()),
            }),
            serde_json::json!({"type":"tool_output","call_id":null,"text":"out"}),
        ),
        (
            wit::Observation::ToolFinished(wit::ToolFinished {
                call_id: "q-call".to_owned(),
                outcome: wit::ToolOutcome::Denied,
                result: None,
            }),
            serde_json::json!({"type":"tool_finished","call_id":"q-call","outcome":"denied","result":null}),
        ),
        (
            wit::Observation::PermissionRequested(wit::PermissionRequested {
                request_id: 9,
                call_id: "q-call".to_owned(),
                tool_name: "write_file".to_owned(),
                arguments_json: "{}".to_owned(),
                command: None,
                repository_git_programs: Vec::new(),
                repository_git_programs_incomplete: false,
            }),
            serde_json::json!({"type":"permission_requested","request_id":9,"call_id":"q-call","tool_name":"write_file","arguments_json":"{}"}),
        ),
        (
            wit::Observation::PermissionRequested(wit::PermissionRequested {
                request_id: 10,
                call_id: "fetch-call".to_owned(),
                tool_name: "shell".to_owned(),
                arguments_json: "{}".to_owned(),
                command: Some("git fetch origin".to_owned()),
                repository_git_programs: vec!["core.sshCommand: ssh -i key".to_owned()],
                repository_git_programs_incomplete: true,
            }),
            serde_json::json!({
                "type":"permission_requested","request_id":10,"call_id":"fetch-call","tool_name":"shell",
                "arguments_json":"{}","command":"git fetch origin",
                "repository_git_programs":["core.sshCommand: ssh -i key"],
                "repository_git_programs_incomplete":true
            }),
        ),
        (
            wit::Observation::TurnFinished(wit::TurnOutcome::Paused),
            serde_json::json!({"type":"turn_finished","outcome":"paused"}),
        ),
        (
            wit::Observation::Error("boom".to_owned()),
            serde_json::json!({"type":"error","message":"boom"}),
        ),
    ];
    for (observation, expected) in cases {
        let envelope = envelope(wrapped(observation)).expect("readable event");
        assert_eq!(envelope.seq.get(), 7);
        assert_eq!(envelope.session_id.as_str(), "r-session");
        assert_eq!(envelope.turn_id.get(), 3);
        let json = serde_json::to_value(&envelope.event).expect("serializes");
        assert_eq!(json, expected);
    }
}

#[test]
fn usage_phase_and_compaction_keep_their_values() {
    let usage = envelope(wrapped(wit::Observation::TokenUsage(wit::TokenUsage {
        input: wit::TokenCount::Exact(4),
        output: wit::TokenCount::Estimated(5),
    })))
    .expect("usage");
    assert_eq!(
        usage.event,
        SessionEvent::TokenUsage {
            tokens: TurnTokens {
                input: TokenCount::Exact(4),
                output: TokenCount::Estimated(5),
            }
        }
    );
    let phase = envelope(wrapped(wit::Observation::TurnPhase(wit::PhaseUpdate {
        step_id: 2,
        phase: wit::TurnPhase::WaitingForSubagent,
    })))
    .expect("phase");
    assert_eq!(
        phase.event,
        SessionEvent::TurnPhase {
            step_id: StepId::new(2),
            phase: TurnPhase::WaitingForSubagent,
        }
    );
    let compaction = envelope(wrapped(wit::Observation::Compaction(wit::Compaction {
        summary: "s".to_owned(),
        removed_turn_count: 1,
        compaction_count: 2,
    })))
    .expect("compaction");
    assert!(matches!(
        compaction.event,
        SessionEvent::Compaction {
            removed_turn_count: 1,
            compaction_count: 2,
            ..
        }
    ));
}

#[test]
fn an_identifier_the_shared_types_refuse_is_an_error_not_a_panic() {
    let mut event = wrapped(wit::Observation::TurnFinished(wit::TurnOutcome::Completed));
    event.session_id = String::new();
    assert!(envelope(event).is_err());
    let tool = wrapped(wit::Observation::ToolStarted(wit::ToolStarted {
        call_id: String::new(),
        tool_name: "read_file".to_owned(),
        arguments_json: None,
    }));
    assert!(envelope(tool).is_err());
}
