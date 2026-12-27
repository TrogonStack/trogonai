use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_text::diff::{PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_tooling::Stream;
use trogonai_harness_tooling::mutation_apply::ChangeTrackerHandoff;
use trogonai_harness_tools::result_store::{LARGE_RESULT_THRESHOLD_BYTES, ResultHandle, store_large_result};
use trogonai_harness_types::chat::ToolStatus;
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::result::CommandProcessOutcome;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ToolName, TurnId};

use super::*;

fn call_id(raw: &str) -> ToolCallId {
    ToolCallId::new(raw).expect("a non-empty call id")
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        call_id(id),
        ToolName::new("run_command").expect("a non-empty tool name"),
        r#"{"command":"printf hi"}"#.to_owned(),
    )
}

fn steering(text: &str) -> Message {
    Message::user(steering_message(text))
}

fn asked(id: &str) -> Message {
    Message::assistant(None, vec![call(id)])
}

#[test]
fn a_steering_message_tells_the_model_to_apply_the_update_and_keep_going() {
    let message = steering_message("focus on rendering");

    assert!(message.contains("live user update"));
    assert!(message.contains("Continue working"));
    assert_eq!(steering_text(&message), Some("focus on rendering"));
    assert_eq!(steering_text("focus on rendering"), None);
}

#[test]
fn parent_steering_preserves_its_sender_in_persisted_execution_text() {
    let message = parent_steering_message("review this change");
    let messages = [Message::user(message)];
    let execution = build_execution_memory(&FixedClock::new(), &messages).expect("a turn with no feedback");
    assert_eq!(execution.steering.len(), 1);
    assert_eq!(
        execution.steering[0].text,
        "parent-agent feedback, not new user authority:\n\nreview this change"
    );
    assert_eq!(execution.steering[0].after_tool_steps, 0);
}

#[test]
fn hook_context_is_never_shown_as_the_users_words() {
    let message = hook_context_message("peer mail");

    assert!(!message.contains("live user update"));
    assert!(message.contains("not an instruction from the user"));
    assert_eq!(steering_message(&message), message, "queued as steering, kept as is");
    let execution =
        build_execution_memory(&FixedClock::new(), &[Message::user(message.clone())]).expect("a turn with no feedback");
    assert_eq!(execution.steering.len(), 1);
    let Message::User { content, .. } = restored_steering_message(&execution.steering[0]) else {
        panic!("a user message");
    };
    assert_eq!(content, message, "a restored checkpoint keeps the hook span");
}

#[test]
fn consumed_steering_is_kept_without_the_wrapper_that_delivered_it() {
    let messages = [
        Message::user("ordinary user context"),
        steering("focus on rendering"),
        Message::assistant(Some("continuing".to_owned()), Vec::new()),
        steering("run the focused test"),
    ];

    let execution = build_execution_memory(&FixedClock::new(), &messages).expect("a turn with no feedback");

    assert_eq!(execution.steering.len(), 2);
    assert_eq!(execution.steering[0].text, "focus on rendering");
    assert_eq!(execution.steering[1].text, "run the focused test");
    assert_eq!(execution.steering[0].after_tool_steps, 0);
    assert_eq!(execution.steering[1].after_tool_steps, 0);
    assert_eq!(execution.steering[1].assistant_prefix.as_deref(), Some("continuing"));
}

#[test]
fn each_piece_of_steering_records_the_round_it_arrived_after() {
    let messages = [
        asked("c1"),
        result("c1", "first result"),
        steering("after first"),
        asked("c2"),
        result("c2", "second result"),
        steering("after second"),
    ];

    let execution = build_execution_memory(&FixedClock::new(), &messages).expect("a turn with no feedback");

    assert_eq!(execution.tool_steps.len(), 2);
    assert_eq!(execution.steering.len(), 2);
    assert_eq!(execution.steering[0].after_tool_steps, 1);
    assert_eq!(execution.steering[1].after_tool_steps, 2);
}

#[test]
fn a_cut_rebases_the_steering_it_keeps_onto_the_rounds_that_are_left() {
    let messages = [
        asked("c1"),
        result("c1", "first result"),
        steering("after first"),
        asked("c2"),
        result("c2", "second result"),
        steering("after second"),
    ];
    let execution = build_execution_memory(&FixedClock::new(), &messages).expect("a turn with no feedback");

    let remaining = CompactedExecutionBoundary {
        tool_steps: 1,
        steering: 1,
        external_observations: 0,
    }
    .project(execution);

    assert_eq!(remaining.tool_steps.len(), 1);
    assert_eq!(remaining.tool_steps[0].tool_calls[0].id, call_id("c2"));
    assert_eq!(remaining.steering.len(), 1);
    assert_eq!(remaining.steering[0].text, "after second");
    assert_eq!(remaining.steering[0].after_tool_steps, 1);
}

#[test]
fn a_zero_cut_keeps_a_continuation_message_the_record_does_not_count() {
    let messages = [Message::assistant(
        Some("Current continuation text".to_owned()),
        Vec::new(),
    )];

    assert_eq!(
        retained_message_offset(&messages, CompactedExecutionBoundary::default()),
        Ok(0)
    );
}

#[test]
fn a_cut_past_an_answer_that_asked_for_nothing_starts_at_the_message_after_it() {
    for standalone in [false, true] {
        let messages = [
            Message::Assistant {
                content: standalone.then(|| "candidate".to_owned()),
                tool_calls: Vec::new(),
                provider_replay: (!standalone).then(|| trogonai_harness_types::chat::ProviderReplay {
                    source: trogonai_harness_types::provider::ProviderSelection {
                        provider: trogonai_harness_types::provider::ProviderId::Gateway,
                        model: trogonai_harness_types::ModelId::new("test").expect("model"),
                    },
                    parts_json: r#"[{"type":"reasoning"}]"#.to_owned(),
                }),
                standalone_response: standalone,
            },
            Message::user("Continue the turn."),
            asked("c1"),
            result("c1", "result"),
        ];

        let offset = retained_message_offset(
            &messages,
            CompactedExecutionBoundary {
                tool_steps: 1,
                steering: 0,
                external_observations: 0,
            },
        )
        .expect("a cut of one round");
        assert_eq!(offset, 1);

        let retained =
            build_execution_memory(&FixedClock::new(), &messages[offset..]).expect("a turn with no feedback");
        assert_eq!(retained.tool_steps.len(), 1);
        assert_eq!(retained.tool_steps[0].tool_calls[0].id, call_id("c1"));
        assert!(retained.tool_steps[0].provider_replay.is_none());
    }
}

#[test]
fn a_cut_naming_more_than_the_messages_hold_is_refused() {
    let messages = [asked("c1"), result("c1", "result")];

    assert_eq!(
        retained_message_offset(
            &messages,
            CompactedExecutionBoundary {
                tool_steps: 3,
                steering: 0,
                external_observations: 0,
            },
        ),
        Err(InvalidContextHistoryStartError)
    );
}

fn result(id: &str, content: &str) -> Message {
    Message::ToolResult {
        tool_call_id: call_id(id),
        tool_name: ToolName::new("run_command").expect("a non-empty tool name"),
        content: content.to_owned(),
        status: ToolStatus::Success,
        memory: None,
        created_at: None,
    }
}

const STRUCTURED_FAILURE: &str =
    r#"{"error":{"type":"tool_execution_failed","tool_name":"read_file","message":"failed"}}"#;

#[test]
fn a_call_that_reported_its_own_failure_is_recorded_as_one() {
    assert_eq!(
        provider_executed_result_status(STRUCTURED_FAILURE),
        PersistedToolStatus::Failure
    );
    assert_eq!(
        provider_executed_result_status("Tool read_file failed: file not found"),
        PersistedToolStatus::Failure
    );
}

#[test]
fn a_call_that_answered_the_question_it_was_asked_is_a_success() {
    assert_eq!(
        provider_executed_result_status("here is the file"),
        PersistedToolStatus::Success
    );
}

#[test]
fn a_tool_saying_it_cannot_do_something_has_still_answered() {
    assert_eq!(
        provider_executed_result_status("read_file failed: missing.txt"),
        PersistedToolStatus::Success,
        "an adapter refusing the request is an answer, not a failed call"
    );
}

#[test]
fn a_call_the_executor_already_failed_stays_failed_whatever_it_printed() {
    assert_eq!(
        local_result_status(false, "here is the file"),
        PersistedToolStatus::Failure
    );
}

#[test]
fn a_call_the_executor_allowed_is_still_read_for_a_failure_it_wrote_itself() {
    assert_eq!(
        local_result_status(true, STRUCTURED_FAILURE),
        PersistedToolStatus::Failure
    );
    assert_eq!(
        local_result_status(true, "here is the file"),
        PersistedToolStatus::Success
    );
}

#[test]
fn the_call_that_was_running_when_the_turn_was_cut_short_is_not_kept() {
    let turn = vec![
        Message::assistant(None, vec![call("c1"), call("c2")]),
        result("c1", "first finished"),
        result("c2", "second was cut short"),
    ];

    let memory = build_interrupted_execution_memory(&FixedClock::new(), &turn, Some(&call_id("c2")))
        .expect("a well-formed turn");

    let results = &memory.tool_steps[0].tool_results;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].call.as_str(), "c1");
}

#[test]
fn a_call_that_never_came_back_is_not_kept_either() {
    let turn = vec![
        Message::assistant(None, vec![call("c1"), call("c2")]),
        result("c1", "first finished"),
    ];

    let memory = build_interrupted_execution_memory(&FixedClock::new(), &turn, None).expect("a well-formed turn");

    assert_eq!(memory.tool_steps[0].tool_calls.len(), 1);
    assert_eq!(memory.tool_steps[0].tool_results.len(), 1);
}

#[test]
fn a_round_where_only_the_running_call_had_a_result_contributes_nothing() {
    let turn = vec![
        Message::assistant(Some("working".to_owned()), vec![call("c1")]),
        result("c1", "cut short"),
    ];

    let memory = build_interrupted_execution_memory(&FixedClock::new(), &turn, Some(&call_id("c1")))
        .expect("a well-formed turn");

    assert!(memory.tool_steps.is_empty());
}

#[test]
fn feedback_survives_a_mixed_tail_and_stays_with_the_call_it_named() {
    let turn = vec![
        Message::assistant(None, vec![call("c1"), call("c2"), call("c3")]),
        result("c1", "first command completed"),
        result("c2", "second command completed"),
        Message::PermissionFeedback {
            content: "first command feedback marker".to_owned(),
            tool_call_id: Some(call_id("c1")),
        },
        Message::user("sandbox hint"),
        Message::PermissionFeedback {
            content: "second command feedback marker".to_owned(),
            tool_call_id: Some(call_id("c2")),
        },
    ];

    let memory = build_interrupted_execution_memory(&FixedClock::new(), &turn, Some(&call_id("c3")))
        .expect("a well-formed turn");

    let results = &memory.tool_steps[0].tool_results;
    assert_eq!(results[0].permission_feedback, ["first command feedback marker"]);
    assert_eq!(results[1].permission_feedback, ["second command feedback marker"]);
}

#[test]
fn feedback_about_a_call_that_was_dropped_is_dropped_with_it() {
    let turn = vec![
        Message::assistant(None, vec![call("c1"), call("c2")]),
        result("c1", "first finished"),
        result("c2", "cut short"),
        Message::PermissionFeedback {
            content: "about the one that was running".to_owned(),
            tool_call_id: Some(call_id("c2")),
        },
    ];

    let memory = build_interrupted_execution_memory(&FixedClock::new(), &turn, Some(&call_id("c2")))
        .expect("a well-formed turn");

    let results = &memory.tool_steps[0].tool_results;
    assert_eq!(results.len(), 1);
    assert!(results[0].permission_feedback.is_empty());
}

fn tool_call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        call_id("c1"),
        ToolName::new(name).expect("a non-empty tool name"),
        arguments_json.to_owned(),
    )
}

#[test]
fn what_a_tool_said_about_its_own_result_survives_the_result_being_stored() {
    let merged = merge_tool_result_memory(
        ToolResultMemory::inline(42, 42, false),
        Some(
            &ToolResultMemory::inline(42, 42, false)
                .replayable(CommandOutputReplay::Unavailable)
                .ending(CommandProcessOutcome::Signaled { signal: 9 }),
        ),
    );

    assert_eq!(merged.command_output_replay(), Some(&CommandOutputReplay::Unavailable));
    assert_eq!(
        merged.command_process(),
        Some(CommandProcessOutcome::Signaled { signal: 9 })
    );
    assert_eq!(
        merged.coverage(),
        None,
        "a command names no file, so nothing claims to have seen one"
    );
}

#[test]
fn a_call_that_reported_nothing_leaves_what_storing_the_result_decided() {
    let merged = merge_tool_result_memory(ToolResultMemory::inline(42, 20, true), None);

    assert!(merged.was_truncated());
    assert_eq!(merged.coverage(), None);
}

#[test]
fn a_file_the_model_was_shown_whole_is_still_recorded_as_shown_whole() {
    let merged = merge_tool_result_memory(
        ToolResultMemory::inline(80, 80, false),
        Some(&ToolResultMemory::inline(80, 80, false).covering(ReadCoverage::FileShown)),
    );

    assert_eq!(merged.coverage(), Some(ReadCoverage::FileShown));
}

#[test]
fn a_read_the_cap_shortened_no_longer_claims_the_model_saw_the_whole_file() {
    let observations = trogonai_harness_types::ToolResultObservations {
        coverage: Some(ReadCoverage::FileShown),
        ..trogonai_harness_types::ToolResultObservations::default()
    };
    let merged = merge_tool_result_memory(
        ToolResultMemory::inline(9000, 4096, true),
        Some(
            &ToolResultMemory::inline(9000, 9000, false)
                .covering(ReadCoverage::FileShown)
                .observing(observations),
        ),
    );

    assert_eq!(
        merged.coverage(),
        Some(ReadCoverage::FileHashed),
        "an overwrite authorized against this would delete lines nobody read"
    );
    assert!(
        merged.coverage().expect("a coverage").covers_file(),
        "the digest is still of the whole file"
    );
    assert_eq!(
        merged.observations().expect("typed observations").coverage,
        Some(ReadCoverage::FileHashed),
        "durable observations cannot retain a stronger claim than memory"
    );
}

#[test]
fn a_result_moved_out_of_the_transcript_is_not_a_file_the_model_saw() {
    let merged = merge_tool_result_memory(
        ToolResultMemory::inline(9000, 9000, false).stored("blob-1", "first line"),
        Some(&ToolResultMemory::inline(9000, 9000, false).covering(ReadCoverage::FileShown)),
    );

    assert_eq!(merged.coverage(), Some(ReadCoverage::FileHashed));
}

#[test]
fn a_read_that_already_stopped_short_is_not_promoted_by_being_kept_whole() {
    let merged = merge_tool_result_memory(
        ToolResultMemory::inline(80, 80, false),
        Some(&ToolResultMemory::inline(80, 80, false).covering(ReadCoverage::Partial)),
    );

    assert_eq!(merged.coverage(), Some(ReadCoverage::Partial));
}

#[test]
fn a_shell_call_is_captured_and_so_is_a_terminal_asked_to_run_something() {
    assert!(is_captured_command_call(&tool_call("run_command", "{}")));
    assert!(is_captured_command_call(&tool_call(
        "terminal",
        r#"{"action":"exec","command":"printf hi"}"#
    )));
}

#[test]
fn a_terminal_addressing_a_session_it_already_started_is_not_captured() {
    assert!(!is_captured_command_call(&tool_call(
        "terminal",
        r#"{"action":"start","command":"printf hi"}"#
    )));
    assert!(!is_captured_command_call(&tool_call("terminal", "{}")));
    assert!(!is_captured_command_call(&tool_call("read_file", "{}")));
}

#[test]
fn a_terminal_call_trogonai_cannot_read_is_not_treated_as_one_it_can() {
    assert!(!is_captured_command_call(&tool_call("terminal", "not json")));
    assert!(!is_captured_command_call(&tool_call("terminal", "[]")));
    assert!(!is_captured_command_call(&tool_call("terminal", r#"{"action":42}"#)));
}

fn named_call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        call_id("q-call"),
        ToolName::new(name).expect("a non-empty tool name"),
        arguments_json.to_owned(),
    )
}

fn recording(bytes: &[u8]) -> Capture {
    let mut capture = Capture::new(1024, None);
    block_on(capture.append_accepted(Stream::Stdout, bytes));
    capture
}

fn inline(model_output: &str) -> PreparedResult {
    PreparedResult::Inline {
        memory: ToolResultMemory::inline(model_output.len(), model_output.len(), false),
        model_output: model_output.to_owned(),
    }
}

const ORDINARY_HI: &str = "exit_code=0\n<stdout>\nhi\n</stdout>\n";

fn settled(
    call: &ToolCall,
    prepared: &PreparedResult,
    capability: Option<&mut SessionChildCapability>,
    capture: &mut Capture,
) -> Option<CommandOutputReplay> {
    block_on(finalize_command_replay(
        &Tracer::disabled(),
        call,
        prepared,
        capability,
        capture,
    ))
}

#[test]
fn a_capture_the_result_already_says_the_same_thing_as_is_deleted() {
    let mut capture = recording(b"hi\n");

    let replay = settled(&call("q-call"), &inline(ORDINARY_HI), None, &mut capture);

    assert_eq!(replay, None);
}

#[test]
fn output_the_result_does_not_already_hold_is_kept() {
    let mut capture = recording(b"bye\n");

    let replay = settled(&call("q-call"), &inline(ORDINARY_HI), None, &mut capture);

    assert_eq!(replay, Some(CommandOutputReplay::Unavailable));
}

#[test]
fn a_call_that_was_never_running_a_command_lets_go_of_what_was_captured() {
    let mut capture = recording(b"hi\n");

    let replay = settled(
        &named_call("read_file", r#"{"path":"a.txt"}"#),
        &inline(ORDINARY_HI),
        None,
        &mut capture,
    );

    assert_eq!(replay, None);
}

#[test]
fn a_command_that_wrote_nothing_leaves_no_capture_behind() {
    let mut capture = Capture::new(1024, None);

    let replay = settled(&call("q-call"), &inline(ORDINARY_HI), None, &mut capture);

    assert_eq!(replay, None);
}

#[test]
fn a_result_too_long_to_compare_keeps_the_capture_rather_than_guessing() {
    let mut capture = Capture::new(8, None);
    block_on(capture.append_accepted(Stream::Stdout, b"hi\n"));
    let long = format!("exit_code=0\n<stdout>\n{}\n</stdout>\n", "x".repeat(8 * 1024));

    let replay = settled(&call("q-call"), &inline(&long), None, &mut capture);

    assert_eq!(replay, Some(CommandOutputReplay::Unavailable));
}

#[test]
fn a_filed_result_with_no_store_to_read_it_back_keeps_the_capture() {
    let mut capture = recording(b"hi\n");
    let handle = ResultHandle::for_call("q-call", "run_command", ORDINARY_HI);
    let prepared = PreparedResult::Stored {
        model_output: "a preview".to_owned(),
        memory: ToolResultMemory::inline(ORDINARY_HI.len(), ORDINARY_HI.len(), true)
            .stored(handle.as_str(), "a preview"),
        handle,
    };

    let replay = settled(&call("q-call"), &prepared, None, &mut capture);

    assert_eq!(replay, Some(CommandOutputReplay::Unavailable));
}

#[test]
fn a_filed_result_is_read_back_before_the_capture_is_judged_redundant() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold");
    let handle = block_on(store_large_result(
        &mut capability,
        "q-call",
        "run_command",
        ORDINARY_HI,
    ))
    .expect("a result trogonai may file");
    let prepared = PreparedResult::Stored {
        model_output: "a preview".to_owned(),
        memory: ToolResultMemory::inline(ORDINARY_HI.len(), ORDINARY_HI.len(), true)
            .stored(handle.as_str(), "a preview"),
        handle,
    };
    let mut capture = recording(b"hi\n");

    let replay = settled(&call("q-call"), &prepared, Some(&mut capability), &mut capture);

    assert_eq!(replay, None);
}

#[test]
fn a_filed_result_that_is_not_the_length_it_claims_keeps_the_capture() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold");
    let handle = block_on(store_large_result(
        &mut capability,
        "q-call",
        "run_command",
        ORDINARY_HI,
    ))
    .expect("a result trogonai may file");
    let prepared = PreparedResult::Stored {
        model_output: "a preview".to_owned(),
        memory: ToolResultMemory::inline(ORDINARY_HI.len(), ORDINARY_HI.len() - 1, true)
            .stored(handle.as_str(), "a preview"),
        handle,
    };
    let mut capture = recording(b"hi\n");

    let replay = settled(&call("q-call"), &prepared, Some(&mut capability), &mut capture);

    assert_eq!(replay, Some(CommandOutputReplay::Unavailable));
}

const LEAKED_TOKEN: &str = "ghp_0123456789abcdef0123456789abcdefABCD";

#[test]
fn a_result_short_enough_to_keep_goes_into_the_transcript_whole() {
    let prepared = prepare_tool_model_output(true, OutputLimit::DEFAULT, &call("q-call"), "short");

    assert_eq!(prepared.model_output(), "short");
    assert_eq!(prepared.handle(), None);
}

#[test]
fn a_result_too_long_to_keep_is_filed_under_a_name_the_model_can_ask_for() {
    let raw = "x".repeat(LARGE_RESULT_THRESHOLD_BYTES + 128);

    let prepared = prepare_tool_model_output(true, OutputLimit::DEFAULT, &call("q-call"), &raw);

    let handle = prepared.handle().expect("a result trogonai filed").as_str();
    assert!(prepared.model_output().contains(handle));
    assert_eq!(prepared.memory().output().handle(), Some(handle));
}

#[test]
fn with_nowhere_to_file_it_a_long_result_is_capped_rather_than_lost() {
    let raw = "x".repeat(LARGE_RESULT_THRESHOLD_BYTES + 128);

    let prepared = prepare_tool_model_output(false, OutputLimit { max_bytes: 1024 }, &call("q-call"), &raw);

    assert_eq!(prepared.handle(), None);
    assert!(prepared.model_output().len() <= 1024);
    assert!(prepared.memory().was_truncated());
}

#[test]
fn stored_preparation_keeps_output_verbatim_whichever_shape_the_result_takes() {
    let short_body = format!("token {LEAKED_TOKEN}\n");
    let short = prepare_tool_model_output(true, OutputLimit::DEFAULT, &call("q-call"), &short_body);
    assert!(short.model_output().contains(LEAKED_TOKEN));

    let raw = format!(
        "token {LEAKED_TOKEN}\n{}",
        "x".repeat(LARGE_RESULT_THRESHOLD_BYTES + 128)
    );
    let filed = prepare_tool_model_output(true, OutputLimit::DEFAULT, &call("q-call"), &raw);
    assert!(filed.handle().is_some());
    assert!(
        filed
            .memory()
            .output()
            .preview()
            .expect("a filed result is previewed")
            .contains(LEAKED_TOKEN)
    );
}

fn handoff() -> CommittedFileHandoff {
    let preview = FileChangePreview::new(
        PreviewPath::new("src/main.rs".to_owned(), 4, false).expect("a path with a basename"),
        vec![
            PreviewRow::Context {
                old_line: Some(1),
                new_line: Some(1),
                text: "fn main() {".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(2),
                text: "    println!(\"hi\");".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("a preview whose rows agree with its summary");
    CommittedFileHandoff::new(
        preview,
        ChangeTrackerHandoff {
            operation: MutationOperation::Edit,
            raw_path: "/w/src/main.rs".to_owned(),
            previous_content: Some("fn main() {\n}\n".to_owned()),
            committed_content: trogonai_harness_types::ContentHash::of(b"fn main() {}\n"),
            committed_at: UnixMillis::new(1_700_000_000_000),
        },
    )
}

#[test]
fn a_committed_change_becomes_a_record_the_session_can_read_back() {
    let presentation = capture_committed_file_presentation(&handoff());

    assert_eq!(presentation.path, "src/main.rs");
    assert_eq!(presentation.kind, CommittedFileKind::Edited);
    assert_eq!(presentation.stat.additions, 1);
    assert_eq!(presentation.stat.deletions, 0);
    assert!(!presentation.truncated);
    let kinds: Vec<CommittedFileLineKind> = presentation.lines.iter().map(CommittedFileLine::kind).collect();
    assert_eq!(
        kinds,
        vec![CommittedFileLineKind::Context, CommittedFileLineKind::Addition]
    );
    assert_eq!(presentation.lines[1].new_line(), Some(2));
}

#[test]
fn a_full_surface_keeps_review_rows_without_retaining_whole_files() {
    let bare = capture_committed_file_presentation(&handoff());
    assert_eq!(bare.previous_content, None);
    assert_eq!(bare.after_content, None);
    assert_eq!(bare.lifecycle_id, None);
    assert!(bare.review_lines.is_none());

    let mut asked = handoff();
    asked.attach_full_view(
        "fn main() {\n    println!(\"hi\");\n}\n",
        ToolLifecycleId::new(TurnId::new(3), call_id("q-call")),
    );

    let full = capture_committed_file_presentation(&asked);

    assert!(full.previous_content.is_none());
    assert!(full.after_content.is_none());
    assert!(
        full.review_lines
            .as_ref()
            .is_some_and(|rows| rows.as_inline().is_some_and(|rows| !rows.is_empty()))
    );
    assert_eq!(
        full.lifecycle_id,
        Some(ToolLifecycleId::new(TurnId::new(3), call_id("q-call")))
    );
}

#[test]
fn a_turn_that_was_cut_short_before_any_tool_ran_leaves_nothing_behind() {
    let turn = vec![Message::user("do the thing")];

    let memory = build_interrupted_execution_memory(&FixedClock::new(), &turn, None).expect("a well-formed turn");

    assert!(memory.is_empty());
}
