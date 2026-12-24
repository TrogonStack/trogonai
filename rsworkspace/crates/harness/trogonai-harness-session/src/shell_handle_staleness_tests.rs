use trogonai_harness_types::ModelId;
use trogonai_harness_types::chat::{ProviderReplay, ToolCall};
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, HistoryTurn, InterruptedHistoryTurn,
};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn assistant_turn(user: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
}

fn gateway_replay(parts_json: impl Into<String>) -> ProviderReplay {
    ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("test").expect("model id"),
        },
        parts_json: parts_json.into(),
    }
}

#[test]
fn collect_referenced_shell_ids_extracts_raw_and_escaped_envelopes() {
    let mut replay_turn = assistant_turn("restart the server", "starting it");
    if let HistoryTurn::Assistant(entry) = &mut replay_turn {
        entry.provider_replay = Some(gateway_replay(concat!(
            "[{\"type\":\"tool_result\",\"content\":\"{\\\"session_id\\\":\\\"shell-t\\\",\\\"state\\\":\\\"running\\\"}\"},",
            "{\"type\":\"tool_result\",\"content\":\"{\\\"session_id\\\":\\\"shell-t\\\"}\"},",
            "{\"type\":\"tool_result\",\"content\":\"{\\\"session_id\\\":null}\"}]"
        )));
    }
    let tool_turn = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
        definition: None,
        user: UserTurn::new("stop it"),
        assistant: None,
        tool_call: Some(ToolCall::provider_executed(
            ToolCallId::new("q-call").expect("a tool call id"),
            ToolName::new("shell").expect("tool name"),
            r#"{"action":"stop","session_id":"shell-7"}"#.into(),
            r#"{"session_id":"shell-X9ab_cd-12","state":"running"}"#.into(),
        )),
        completed_tool_names: Vec::new(),
        execution: ExecutionMemory::default(),
        cancelled_command: None,
        terminal_reason: trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
        cancellation_origin: trogonai_harness_types::history::CancellationOrigin::Turn,
    }));
    let summary_turn = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
        "prose mentioning shell-9 without an envelope",
        1,
        1,
    ));
    let history = [replay_turn, tool_turn, summary_turn];
    let ids = collect_referenced_shell_ids(&history);
    assert_eq!(ids, ["shell-t", "shell-7", "shell-X9ab_cd-12"]);
}

#[test]
fn collect_referenced_shell_ids_scans_persisted_tool_step_previews() {
    let mut turn = assistant_turn("check the watcher", "still running");
    let envelope = r#"{"session_id":"shell-4","state":"running"}"#;
    if let HistoryTurn::Assistant(entry) = &mut turn {
        entry.execution.tool_steps.push(
            ToolExecutionStep::new(
                Vec::new(),
                vec![PersistedToolResult {
                    call: ToolCallId::new("q-call").expect("a tool call id"),
                    tool_name: ToolName::new("shell").expect("tool name"),
                    status: PersistedToolStatus::Success,
                    output: envelope.into(),
                    memory: ToolResultMemory::inline(envelope.len(), envelope.len(), false)
                        .stored("handle-1", envelope),
                    provider_native: false,
                    review_feedback: false,
                    created_at: None,
                    permission_feedback: Vec::new(),
                }],
            )
            .replaying(gateway_replay(format!(r#"[{{"content":"{envelope}"}}]"#))),
        );
    }
    let ids = collect_referenced_shell_ids(std::slice::from_ref(&turn));
    assert_eq!(ids, ["shell-4"]);
}
