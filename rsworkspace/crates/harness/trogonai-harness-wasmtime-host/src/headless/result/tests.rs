//! Unit tests.

use trogonai_harness_output::session_event::EventSequence;
use trogonai_harness_types::{SessionId, StepId, TokenCount, ToolCallId, ToolName, TurnId};

use super::*;

/// The keys `docs/reference/headless-output.md` says every result has.
const REQUIRED: [&str; 9] = [
    "output",
    "final_output",
    "exit_code",
    "model",
    "resolved_provider",
    "session_id",
    "steps",
    "tool_calls",
    "usage",
];

fn at(seq: u64, event: SessionEvent) -> EventEnvelope {
    EventEnvelope {
        protocol_version: 1,
        seq: EventSequence::new(seq),
        session_id: SessionId::new("r-session").expect("id"),
        turn_id: TurnId::new(1),
        event,
    }
}

fn text(text: &str) -> SessionEvent {
    SessionEvent::TextChunk {
        origin: TextOrigin::Assistant,
        text: text.to_owned(),
    }
}

#[test]
fn a_completed_turn_reports_its_text_calls_steps_and_last_usage() {
    let mut summary = RunSummary::default();
    summary.set_session_id("r-session");
    let call = ToolCallId::new("q-call").expect("id");
    for (seq, event) in [
        SessionEvent::TurnPhase {
            step_id: StepId::new(1),
            phase: trogonai_harness_types::lifecycle::TurnPhase::Generating,
        },
        text("looking. "),
        SessionEvent::ToolStarted {
            call_id: call.clone(),
            tool_name: ToolName::new("write_file").expect("name"),
            arguments_json: None,
        },
        SessionEvent::ToolFinished {
            call_id: call,
            outcome: ToolOutcomeKind::Denied,
            result: None,
        },
        SessionEvent::TurnPhase {
            step_id: StepId::new(2),
            phase: trogonai_harness_types::lifecycle::TurnPhase::Generating,
        },
        SessionEvent::TokenUsage {
            tokens: TurnTokens {
                input: TokenCount::Exact(3),
                output: TokenCount::Exact(1),
            },
        },
        text("done"),
        SessionEvent::TokenUsage {
            tokens: TurnTokens {
                input: TokenCount::Exact(8),
                output: TokenCount::Exact(5),
            },
        },
        SessionEvent::TurnFinished {
            outcome: TurnPresentationOutcome::Completed,
        },
    ]
    .into_iter()
    .enumerate()
    {
        summary.record(&at(seq as u64 + 1, event));
    }
    assert_eq!(summary.exit(), HeadlessExit::Success);
    let json = Value::Object(summary.to_json(summary.exit(), "rust/test1"));
    for key in REQUIRED {
        assert!(json.get(key).is_some(), "{key} missing from {json}");
    }
    assert_eq!(json["output"], "looking. done");
    assert_eq!(json["final_output"], "done");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(json["session_id"], "r-session");
    assert_eq!(json["steps"], 2);
    assert_eq!(
        json["tool_calls"],
        serde_json::json!([{"name":"write_file","status":"error","call_id":"q-call","outcome":"denied"}])
    );
    assert_eq!(json["usage"], serde_json::json!({"input_tokens":8,"output_tokens":5}));
    assert_eq!(
        serde_json::to_string(&json).expect("a result serializes"),
        concat!(
            r#"{"output":"looking. done","final_output":"done","exit_code":0,"model":"rust/test1","#,
            r#""resolved_provider":"host","session_id":"r-session","steps":2,"#,
            r#""tool_calls":[{"name":"write_file","status":"error","call_id":"q-call","outcome":"denied"}],"#,
            r#""usage":{"input_tokens":8,"output_tokens":5}}"#
        )
    );
    assert!(json.get("error").is_none());
}

#[test]
fn each_outcome_reads_as_its_exit_code() {
    for (outcome, error, exit) in [
        (Some(TurnPresentationOutcome::Completed), None, 0),
        (Some(TurnPresentationOutcome::Completed), Some("boom"), 1),
        (Some(TurnPresentationOutcome::Failed), None, 1),
        (Some(TurnPresentationOutcome::Interrupted), None, 1),
        (Some(TurnPresentationOutcome::Paused), None, 5),
        (None, None, 1),
    ] {
        let mut summary = RunSummary::default();
        if let Some(message) = error {
            summary.record(&at(
                1,
                SessionEvent::Error {
                    message: message.to_owned(),
                },
            ));
        }
        if let Some(outcome) = outcome {
            summary.record(&at(2, SessionEvent::TurnFinished { outcome }));
        }
        assert_eq!(summary.exit().code(), exit, "{outcome:?} {error:?}");
    }
    assert_eq!(HeadlessExit::Usage.code(), 2);
    assert_eq!(HeadlessExit::TimedOut.code(), 124);
    assert_eq!(HeadlessExit::Interrupted.code(), 130);
    assert_eq!(HeadlessExit::Terminated.code(), 143);
}

#[test]
fn a_stream_result_is_tagged_first_and_a_json_result_is_not() {
    let summary = RunSummary::default();
    let stream = result_line(summary.to_json(HeadlessExit::TimedOut, ""), true);
    assert!(stream.starts_with(r#"{"type":"result","#), "{stream}");
    let value: Value = serde_json::from_str(&stream).expect("one json line");
    assert_eq!(value["error"], "TimedOut");
    assert_eq!(value["exit_code"], 124);
    let plain = result_line(summary.to_json(HeadlessExit::Success, ""), false);
    assert!(!plain.contains(r#""type""#), "{plain}");
    assert!(plain.ends_with('\n'));
}
