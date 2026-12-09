//! Context provenance survives durable and conversation projection boundaries.
#![allow(clippy::panic, clippy::unwrap_used)]

use trogonai_harness_session::conversation_event::{
    ConversationEnvelope, append_history_turn_conversation_events, encode_conversation_frame,
};
use trogonai_harness_session::conversation_history::ConversationHistoryReader;
use trogonai_harness_session::{durable_execution_json, parse_durable_execution};
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind, ContextSourceStamp, PersistedContextNote};
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::{AssistantHistoryTurn, HistoryTurn};

fn execution() -> ExecutionMemory {
    ExecutionMemory {
        initial_runtime_context: Some(trogonai_harness_types::context_note::CapturedRuntimeContext {
            fixed: vec!["initial root instructions".into()],
            current: vec!["initial runtime".into()],
        }),
        context_notes: vec![PersistedContextNote {
            note: ContextNote {
                kind: ContextNoteKind::ScopedRules,
                sources: vec![ContextSourceStamp {
                    source: "/workspace/src/AGENTS.md".into(),
                    revision: trogonai_harness_types::hash::ContentHash::of(b"admitted revision"),
                }],
                text: "Use checked arithmetic.".into(),
            },
            after_tool_steps: 0,
        }],
        ..ExecutionMemory::default()
    }
}

#[test]
fn context_notes_use_extended_execution_and_old_schema_cannot_drop_them() {
    let execution = execution();
    let mut wire = durable_execution_json(&execution);
    assert_eq!(wire["schema_version"], 14);
    assert_eq!(parse_durable_execution(&wire).unwrap(), execution);
    wire["schema_version"] = 13.into();
    assert!(parse_durable_execution(&wire).is_err());
    let plain = durable_execution_json(&ExecutionMemory::default());
    assert_eq!(plain["schema_version"], 13);
    assert!(plain.get("context_notes").is_none());
}

#[test]
fn conversation_turn_projection_preserves_context_authority() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("check the file"),
        assistant: "done".into(),
        provider_replay: None,
        execution: execution(),
    }));
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, &turn).unwrap();
    let mut wire = String::new();
    for (index, event) in events.into_iter().enumerate() {
        wire.push_str(
            &encode_conversation_frame(&ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: 2,
                seq: index as u64 + 1,
                timestamp_ms: 1,
                event,
            })
            .unwrap(),
        );
    }
    let restored = ConversationHistoryReader::over(wire).next().unwrap().unwrap();
    let HistoryTurn::Assistant(restored) = restored else {
        panic!("assistant")
    };
    assert_eq!(restored.execution.context_notes, execution().context_notes);
    assert_eq!(
        restored.execution.initial_runtime_context,
        execution().initial_runtime_context
    );
}

#[test]
fn old_conversation_schema_cannot_accept_typed_context_authority() {
    let mut events = Vec::new();
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect"), "done");
    turn.execution = execution();
    append_history_turn_conversation_events(&mut events, &HistoryTurn::Assistant(Box::new(turn))).unwrap();
    let event = events
        .into_iter()
        .find(|event| {
            matches!(
                event,
                trogonai_harness_session::conversation_event::ConversationEvent::ContextState(_)
            )
        })
        .unwrap();
    let wire = encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: 2,
        seq: 2,
        timestamp_ms: 1,
        event,
    })
    .unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&wire).unwrap();
    value["schema_version"] = 1.into();
    assert!(
        trogonai_harness_session::conversation_event::decode_conversation_envelope(&(value.to_string() + "\n"))
            .is_err()
    );
}

#[test]
fn withdrawal_and_dynamic_guidance_keep_the_extended_schema_authority_gate() {
    for kind in [
        ContextNoteKind::ScopedRulesUnavailable,
        ContextNoteKind::RuntimeGuidance,
    ] {
        let mut execution = execution();
        execution.context_notes[0].note.kind = kind;
        let mut wire = durable_execution_json(&execution);
        assert_eq!(wire["schema_version"], 14);
        assert_eq!(parse_durable_execution(&wire).unwrap(), execution);
        wire["schema_version"] = 13.into();
        assert!(parse_durable_execution(&wire).is_err());
    }
}
