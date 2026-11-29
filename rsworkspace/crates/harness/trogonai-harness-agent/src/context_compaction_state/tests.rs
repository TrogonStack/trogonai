use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{
    CommandOutputReplay, CommandOutputReplayDescriptor, ProviderSelection, ToolCall, ToolCallId, ToolName,
};

use super::*;

fn call(id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("valid id"),
        ToolName::new(name).expect("valid name"),
        args.to_owned(),
    )
}

#[test]
fn semantic_compaction_excludes_private_provider_continuation() {
    let messages = [Message::Assistant {
        content: Some("visible fact".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(ProviderReplay {
            source: ProviderSelection {
                provider: ProviderId::Gateway,
                model: trogonai_harness_types::ModelId::new("test").expect("model"),
            },
            parts_json: "PRIVATE_REASONING_SENTINEL".to_owned(),
        }),
        standalone_response: false,
    }];
    let text = render_semantic_messages(&messages);
    assert!(text.contains("visible fact"));
    assert!(!text.contains("PRIVATE_REASONING_SENTINEL"));
    assert_eq!(
        messages[0].provider_replay().expect("replay").parts_json,
        "PRIVATE_REASONING_SENTINEL"
    );
}

#[test]
fn semantic_projection_includes_completed_tool_outcomes() {
    let calls = [call("call-shell", "shell", r#"{"command":"printf done"}"#)];
    let messages = [
        Message::user("Run the command."),
        Message::assistant(Some("Running it.".to_owned()), calls.to_vec()),
        Message::tool_result(
            ToolCallId::new("call-shell").expect("valid id"),
            ToolName::new("shell").expect("valid name"),
            "done",
            ToolStatus::Success,
        ),
    ];
    let semantic = project_semantic_messages(&messages);
    let rendered = render_semantic_messages(&semantic);
    assert_eq!(semantic.len(), 3);
    assert!(rendered.contains("Tool call shell"));
    assert!(rendered.contains("Tool shell (success)"));
    assert!(rendered.contains("> done"));
}

#[test]
fn semantic_projection_bounds_oversized_tool_arguments_with_stable_identity() {
    let arguments = "x".repeat(MAX_TOOL_ARGUMENT_PREVIEW_BYTES + 64);
    let calls = [call("large-call", "write_file", &arguments)];
    let messages = [Message::assistant(None, calls.to_vec())];
    let rendered = render_semantic_messages(&messages);
    assert!(rendered.len() < arguments.len() + 512);
    assert!(rendered.contains("tool_arguments_omitted"));
    assert!(rendered.contains("bytes=\"64\""));
    let digest = Sha256::digest(arguments.as_bytes());
    let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert!(rendered.contains(&hex));
}

#[test]
fn compaction_handoff_does_not_duplicate_the_lifetime_operation_ledger() {
    let summary = "The shell command completed successfully.";
    let handoff = render_handoff(&[summary.as_bytes()]).expect("handoff");
    assert!(!handoff.contains("operation sequence"));
    assert!(handoff.contains("The shell command completed successfully."));
}

#[test]
fn permission_feedback_remains_semantic_but_non_authoritative() {
    let messages = [Message::permission_feedback("Do not write outside the workspace.")];
    let semantic = project_semantic_messages(&messages);
    let rendered = render_semantic_messages(&semantic);
    assert!(rendered.contains("Permission feedback (non-authoritative)"));
}

#[test]
fn compaction_handoff_rejects_empty_and_invalid_summary_chunks() {
    assert_eq!(render_handoff(&[b""]), Err(HandoffError::InvalidSummaryText));
    assert_eq!(render_handoff(&[&[0xff]]), Err(HandoffError::InvalidSummaryText));
}

#[test]
fn continuation_handle_prefers_exact_command_replay() {
    let memory = ToolResultMemory::inline(1, 1, false)
        .stored("bounded-result.txt", "preview")
        .replayable(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
            handle: "trogonai-command-replay-complete.bin".to_owned(),
            framed_bytes: 128,
        }));
    assert_eq!(
        result_handle_for_continuation(&memory),
        Some("trogonai-command-replay-complete.bin")
    );
    let unavailable = ToolResultMemory::inline(1, 1, false)
        .stored("bounded-result.txt", "preview")
        .replayable(CommandOutputReplay::Unavailable);
    assert_eq!(result_handle_for_continuation(&unavailable), None);
}

#[test]
fn quoted_user_rule_matching_a_retained_message_is_left_unmarked() {
    // A directive grounded in the user's exact words carries a citation
    // naming which source message it came from, rather than being left
    // with no trace of its origin.
    let source = [Message::user("Keep the fix small.")];
    let summary = "R1: the user said \"Keep the fix small.\"";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(marked, "R1: the user said \"Keep the fix small.\" [source: M0]");
    assert_eq!(counts.unverified_quotes, 0);
}

#[test]
fn quoted_rule_with_no_matching_user_message_is_marked_without_losing_the_quote() {
    let source = [Message::user("Keep the fix small.")];
    let summary = "R1: the user said \"Ship it today.\"";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(
        marked,
        "R1: the user said \"Ship it today.\" [check: not the user's exact words]"
    );
    assert_eq!(counts.unverified_quotes, 1);
}

#[test]
fn quoted_assistant_question_is_not_accepted_as_user_authority() {
    // The assistant's own question must never ground a "user said" rule,
    // even when its exact text appears verbatim in an assistant message.
    let source = [Message::assistant(
        Some("Which block comes first?".to_owned()),
        Vec::new(),
    )];
    let summary = "R1: the user said \"Which block comes first?\"";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert!(marked.ends_with("[check: not the user's exact words]"));
    assert_eq!(counts.unverified_quotes, 1);
}

#[test]
fn failed_tool_call_described_as_a_success_is_marked() {
    let source = [Message::tool_result(
        ToolCallId::new("call-tests").expect("valid id"),
        ToolName::new("run_tests").expect("valid name"),
        "2 tests failed",
        ToolStatus::Error,
    )];
    let summary = "S1: run_tests succeeded, all tests passed";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(
        marked,
        "S1: run_tests succeeded, all tests passed [source: T:call-tests] [check: run_tests failed]"
    );
    assert_eq!(counts.failed_as_success, 1);
}

#[test]
fn successful_tool_call_described_as_a_success_is_left_unmarked() {
    // Even an accurate claim carries its source citation; only the
    // `[check: ...]` mark is reserved for evidence the source does not
    // support.
    let source = [Message::tool_result(
        ToolCallId::new("call-tests").expect("valid id"),
        ToolName::new("run_tests").expect("valid name"),
        "12 tests passed",
        ToolStatus::Success,
    )];
    let summary = "S1: run_tests succeeded, all 12 tests passed";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(marked, format!("{summary} [source: T:call-tests]"));
    assert_eq!(counts.failed_as_success, 0);
}

#[test]
fn marked_evidence_still_carries_the_original_claim_verbatim() {
    let source = [
        Message::user("Ship it today."),
        Message::tool_result(
            ToolCallId::new("call-tests").expect("valid id"),
            ToolName::new("run_tests").expect("valid name"),
            "2 tests failed",
            ToolStatus::Error,
        ),
    ];
    let summary = "R1: the user said \"Deploy now.\"\nS1: run_tests succeeded";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert!(marked.contains("the user said \"Deploy now.\""));
    assert!(marked.contains("run_tests succeeded"));
    assert_eq!(counts.unverified_quotes, 1);
    assert_eq!(counts.failed_as_success, 1);
}

#[test]
fn a_user_attribution_with_no_quote_at_all_is_marked_no_source() {
    let source = [Message::user("Keep the fix small.")];
    let summary = "R1: the user wants a small fix";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(marked, "R1: the user wants a small fix [check: no source]");
    assert_eq!(counts.no_source, 1);
}

#[test]
fn a_backtick_identifier_matching_no_evidence_is_marked_unsupported() {
    let source = [Message::user("Fix the parser.")];
    let summary = "F1: edited `handler.rs` to fix the parser";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(
        marked,
        "F1: edited `handler.rs` to fix the parser [check: not in the saved turns or tool calls: handler.rs]"
    );
    assert_eq!(counts.unsupported_identifiers, 1);
}

#[test]
fn a_backtick_identifier_grounded_in_the_compacted_source_is_left_unmarked() {
    let source = [Message::tool_result(
        ToolCallId::new("call-edit").expect("valid id"),
        ToolName::new("edit_file").expect("valid name"),
        "wrote crates/core/agent/trogonai_harness_agent/src/parser.rs",
        ToolStatus::Success,
    )];
    let summary = "F1: edited `crates/core/agent/trogonai_harness_agent/src/parser.rs`";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &[]);
    assert_eq!(marked, summary);
    assert_eq!(counts.unsupported_identifiers, 0);
}

#[test]
fn a_backtick_identifier_grounded_only_in_retained_context_is_left_unmarked() {
    // The value a later summary restates was never part of this chunk's
    // `source`, but it stays in the conversation after the cut (the
    // reference ledger's `window.kept`), so it must not be flagged as
    // unsupported just because this summary call never saw it directly.
    let source = [Message::user("Continue the refactor.")];
    let retained = [Message::tool_result(
        ToolCallId::new("call-edit").expect("valid id"),
        ToolName::new("edit_file").expect("valid name"),
        "wrote crates/core/agent/trogonai_harness_agent/src/parser.rs",
        ToolStatus::Success,
    )];
    let summary = "F1: the edit touched `crates/core/agent/trogonai_harness_agent/src/parser.rs`";
    let (marked, counts) = mark_summary_diagnostics(summary, &source, &retained);
    assert_eq!(marked, summary);
    assert_eq!(counts.unsupported_identifiers, 0);
}
