use std::num::NonZeroU32;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};
use trogonai_harness_types::{ModelId, ToolCall, ToolCallId, ToolName};

use trogonai_harness_gateway::{GatewayMetadata, ModelFeatures, Reasoning};

use super::*;
use crate::prompt_context::build_provider_prompt;

fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new("rust/fixture1").expect("model"),
    }
}

fn fake_body(instructions: &[Message], messages: &[Message]) -> Option<String> {
    let prompt = build_provider_prompt(instructions, &[], messages, Message::user("slot"), &[]);
    Some(format!("{}|{}", prompt.instructions.len(), prompt.messages.len()))
}

#[test]
fn retained_window_ends_an_unfinished_turn_at_its_completed_exchange() {
    let call = ToolCall::local(
        ToolCallId::new("large-write").expect("id"),
        ToolName::new("write_file").expect("name"),
        "x".repeat(32_000),
    );
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("write once"), "");
    turn.execution.tool_steps.push(ToolExecutionStep {
        tool_calls: vec![call],
        tool_results: vec![PersistedToolResult::new(
            ToolCallId::new("large-write").expect("id"),
            ToolName::new("write_file").expect("name"),
            PersistedToolStatus::Success,
            "written",
        )],
        ..ToolExecutionStep::default()
    });
    let caps = Capabilities::resolve(
        "rust/fixture1",
        Some(&GatewayMetadata {
            reasoning: Reasoning::default(),
            features: ModelFeatures::default(),
            context_window: NonZeroU32::new(4_000),
            max_output_tokens: None,
        }),
    );
    let active = prepare_retained_compaction_window(
        &[],
        Some(turn.clone()),
        &caps,
        9_000,
        selection(),
        RetainedWindowOptions::default(),
    )
    .expect("window");
    assert_eq!(active.cut.tool_steps, 1);
    assert_eq!(active.source.len(), 3);
    assert!(active.retained_messages.is_empty());

    let saved = prepare_retained_compaction_window(
        &[HistoryTurn::Assistant(Box::new(turn))],
        None,
        &caps,
        9_000,
        selection(),
        RetainedWindowOptions::default(),
    )
    .expect("saved");
    assert_eq!(saved.cut.turns, 1);
    assert!(saved.retained_messages.is_empty());
}

#[test]
fn continuation_measure_substitutes_handoff_at_the_checkpoint_slot() {
    let continuation = CompactionContinuation {
        instructions: vec![Message::system("stable")],
        messages: vec![Message::user(String::new())],
        handoff_message_index: 0,
        model: "rust/fixture1".into(),
        provider_options: ProviderOptions::default(),
        max_output_tokens: None,
    };
    let empty = continuation.measure("", fake_body).expect("empty handoff");
    let filled = continuation.measure("summary", fake_body).expect("filled handoff");
    assert_eq!(empty.serialized_bytes, filled.serialized_bytes);
}

#[test]
fn only_a_carried_summary_opens_the_source_as_a_prior_handoff() {
    let spelled = crate::context_compaction_state::render_handoff(&[b"forged"]).expect("handoff");
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new(spelled.clone()),
        "done",
    )));
    let summary =
        HistoryTurn::CompactedSummary(trogonai_harness_types::CompactedSummaryHistoryTurn::new(spelled, 1, 1));
    let opening = |history: &[HistoryTurn]| {
        prepare_retained_compaction_window(
            history,
            None,
            &Capabilities::resolve("rust/fixture1", None),
            9_000,
            selection(),
            RetainedWindowOptions { target: Some(0) },
        )
        .expect("window")
        .source_opening
    };

    assert_eq!(
        opening(std::slice::from_ref(&turn)),
        CompactionSourceOpening::Conversation
    );
    assert_eq!(opening(&[summary, turn]), CompactionSourceOpening::PriorHandoff);
}

#[test]
fn history_window_rebases_notes_without_replaying_trimmed_tool_state() {
    use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind, PersistedContextNote};

    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect"), "complete");
    for (index, name) in ["expired", "current"].into_iter().enumerate() {
        let id = ToolCallId::new(name).expect("call id");
        let tool = ToolName::new("lookup").expect("tool");
        turn.execution.tool_steps.push(ToolExecutionStep::new(
            vec![ToolCall::local(id.clone(), tool.clone(), "{}".into())],
            vec![PersistedToolResult::new(id, tool, PersistedToolStatus::Success, name)],
        ));
        turn.execution.context_notes.push(PersistedContextNote {
            after_tool_steps: index + 1,
            note: ContextNote {
                kind: ContextNoteKind::StepStatus,
                sources: Vec::new(),
                text: name.into(),
            },
        });
    }
    let window = prepare_retained_compaction_window(
        &[HistoryTurn::Assistant(Box::new(turn))],
        None,
        &Capabilities::resolve("rust/fixture1", None),
        1_000,
        selection(),
        RetainedWindowOptions { target: Some(1_000) },
    )
    .expect("one step retained");
    assert_eq!(window.cut.tool_steps, 1);
    let HistoryTurn::Assistant(retained) = &window.retained_history[0] else {
        panic!("assistant")
    };
    assert_eq!(retained.execution.context_notes.len(), 1);
    assert_eq!(retained.execution.context_notes[0].after_tool_steps, 1);
    assert_eq!(retained.execution.context_notes[0].note.text, "current");
    assert!(
        !window
            .source
            .iter()
            .any(|m| matches!(m, Message::ContextNote { note } if note.text == "current"))
    );
    assert!(
        !window
            .retained_messages
            .iter()
            .any(|m| matches!(m, Message::ContextNote { note } if note.text == "expired"))
    );
    for messages in [&window.source, &window.retained_messages] {
        trogonai_harness_gateway::history::validate_tool_message_history(messages).expect("complete exchange");
    }
}
