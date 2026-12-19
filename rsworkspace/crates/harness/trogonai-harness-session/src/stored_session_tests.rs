use super::*;
use crate::session_json::render_session_json;

fn call_id(raw: &str) -> ToolCallId {
    ToolCallId::new(raw).expect("a call id")
}

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a tool name")
}

fn session_id() -> SessionId {
    SessionId::new("round-trip").expect("a session id")
}

fn language() -> ConversationLanguage {
    ConversationLanguage::new("en").expect("a language tag")
}

fn render(history: &[HistoryTurn], usage: SessionTokenUsage) -> String {
    render_session_json(
        &session_id(),
        UnixMillis::new(10),
        UnixMillis::new(20),
        &language(),
        WorkspaceRoot::new("/home/user/project").as_ref(),
        history,
        usage,
    )
}

fn stored(history: &[HistoryTurn]) -> StoredSession {
    parse_stored_session(&render(history, SessionTokenUsage::default())).expect("a record trogonai just wrote")
}

fn worked_step() -> ToolExecutionStep {
    ToolExecutionStep {
        assistant: Some("reading it now".to_owned()),
        tool_calls: vec![ToolCall::local(
            call_id("c1"),
            tool("read_file"),
            r#"{"path":"a.txt"}"#.to_owned(),
        )],
        tool_results: vec![
            PersistedToolResult::new(call_id("c1"), tool("read_file"), PersistedToolStatus::Success, "hello")
                .recorded_at(UnixMillis::new(99)),
        ],
        ..ToolExecutionStep::default()
    }
}

#[test]
fn a_record_trogonai_wrote_reads_back_as_the_session_it_was_written_from() {
    let history = vec![
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
            definition: None,
            user: UserTurn {
                text: "read a.txt".to_owned(),
                images: vec![ImageAttachment {
                    id: 0,
                    path: "/home/user/shot.png".to_owned(),
                    media_type: "image/png".to_owned(),
                    snapshot_path: Some("images/shot.png".to_owned()),
                    snapshot_sha256: Some("abc123".to_owned()),
                }],
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            },
            assistant: "here it is".to_owned(),
            execution: ExecutionMemory {
                tool_steps: vec![worked_step()],
                files: vec![FileEvidence {
                    path: "a.txt".to_owned(),
                    new_path: None,
                    call: call_id("c1"),
                    tool_name: tool("read_file"),
                    action: FileEvidenceAction::Read,
                    status: PersistedToolStatus::Success,
                    model_view_covers_full_file: true,
                    stale: false,
                }],
                ..ExecutionMemory::default()
            },
            provider_replay: None,
        })),
        HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
            definition: None,
            user: UserTurn::new("and b.txt"),
            assistant: None,
            tool_call: Some(ToolCall::local(
                call_id("c2"),
                tool("read_file"),
                r#"{"path":"b.txt"}"#.to_owned(),
            )),
            completed_tool_names: vec![tool("read_file")],
            execution: ExecutionMemory::default(),
            cancelled_command: None,
            terminal_reason: InterruptedTerminalReason::Failed,
            cancellation_origin: CancellationOrigin::Turn,
        })),
    ];

    let usage = SessionTokenUsage {
        input: 12,
        output: 34,
        web_search_requests: 2,
    };
    let read = parse_stored_session(&render(&history, usage)).expect("a record trogonai just wrote");

    assert_eq!(read.id, session_id());
    assert_eq!(read.workspace_root, WorkspaceRoot::new("/home/user/project"));
    assert_eq!(read.created_at, UnixMillis::new(10));
    assert_eq!(read.conversation_language, language());
    assert_eq!(read.token_usage, usage);
    assert_eq!(read.history, history);
}

#[test]
fn a_change_a_call_committed_survives_being_written_down_and_read_back() {
    let committed = CommittedFilePresentation {
        path: "a.txt".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![
            CommittedFileLine::context(1, 1, "unchanged"),
            CommittedFileLine::deletion(2, "gone"),
            CommittedFileLine::addition(2, "new"),
            CommittedFileLine::elision("2 lines not shown"),
        ],
        stat: DiffStat {
            additions: 1,
            deletions: 1,
        },
        truncated: true,
        previous_content: Some(CommittedFileContent::inline("before")),
        after_content: None,
        lifecycle_id: Some(ToolLifecycleId::new(TurnId::new(7), call_id("c1"))),
        review_lines: None,
    };
    let history = vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("edit it"),
        assistant: "done".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![ToolExecutionStep {
                assistant: None,
                tool_calls: vec![ToolCall::local(call_id("c1"), tool("edit_file"), "{}".to_owned())],
                tool_results: vec![
                    PersistedToolResult::new(call_id("c1"), tool("edit_file"), PersistedToolStatus::Success, "edited")
                        .remembering(ToolResultMemory::inline(6, 6, false).committing(committed.clone())),
                ],
                ..ToolExecutionStep::default()
            }],
            files: Vec::new(),
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))];

    assert_eq!(stored(&history).history, history);
}

#[test]
fn an_answer_held_outside_the_transcript_keeps_both_halves_of_where_it_is() {
    let history = vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("run it"),
        assistant: "done".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![ToolExecutionStep {
                assistant: None,
                tool_calls: vec![ToolCall::local(call_id("c1"), tool("run_command"), "{}".to_owned())],
                tool_results: vec![
                    PersistedToolResult::new(
                        call_id("c1"),
                        tool("run_command"),
                        PersistedToolStatus::Success,
                        "first lines",
                    )
                    .remembering(ToolResultMemory::inline(9000, 64, true).stored("handle-1", "first lines")),
                ],
                ..ToolExecutionStep::default()
            }],
            files: Vec::new(),
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))];

    assert_eq!(stored(&history).history, history);
}

#[test]
fn an_answer_naming_where_it_lives_with_nothing_to_show_of_it_is_refused() {
    let text = one_step_session(r#""output_handle":"h","#);

    assert_eq!(parse_stored_session(&text), Err(SessionFormatError::Malformed));
}

fn one_step_turn(extra_result_fields: &str) -> String {
    format!(
        concat!(
            r#"{{"kind":"assistant","user":{{"text":"go","images":[]}},"assistant":"ok","#,
            r#""execution":{{"schema_version":2,"tool_steps":[{{"assistant":null,"#,
            r#""tool_calls":[{{"id":"c1","name":"read_file","arguments_json":"{{}}","provider_result":null}}],"#,
            r#""tool_results":[{{"tool_call_id":"c1","tool_name":"read_file","status":"success","output":"hi",{}"#,
            r#""output_bytes":2,"stored_output_bytes":2,"truncated":false,"provider_native":false,"#,
            r#""created_at_ms":0,"permission_feedback":[]}}]}}],"files":[]}}}}"#
        ),
        extra_result_fields
    )
}

fn one_step_session(extra_result_fields: &str) -> String {
    render(&[], SessionTokenUsage::default()).replace(
        r#""history_len":0,"history":[]"#,
        &format!(r#""history_len":1,"history":[{}]"#, one_step_turn(extra_result_fields)),
    )
}

#[test]
fn a_call_whose_arguments_were_never_readable_is_told_so_where_its_answer_was() {
    let text = one_step_session("").replace(r#""arguments_json":"{}""#, r#""arguments_json":"{\"path\":""#);

    let read = parse_stored_session(&text).expect("a record with one unreadable call");
    let HistoryTurn::Assistant(turn) = &read.history[0] else {
        panic!("the record holds one assistant turn");
    };
    let step = &turn.execution.tool_steps[0];

    assert_eq!(step.tool_calls[0].arguments_json, "{}");
    assert_eq!(step.tool_results[0].status, PersistedToolStatus::Failure);
    assert!(step.tool_results[0].output.contains("not valid JSON"));
    assert_eq!(
        step.tool_results[0].memory.output_bytes(),
        step.tool_results[0].output.len()
    );
}

#[test]
fn an_unreadable_call_nothing_answered_is_refused_rather_than_guessed_at() {
    let text = one_step_session("")
        .replace(r#""arguments_json":"{}""#, r#""arguments_json":"{\"path\":""#)
        .replace(r#""tool_call_id":"c1""#, r#""tool_call_id":"c9""#);

    assert_eq!(parse_stored_session(&text), Err(SessionFormatError::Malformed));
}

#[test]
fn an_answer_from_a_different_tool_cannot_stand_in_for_the_one_that_was_asked() {
    let text = one_step_session("")
        .replace(r#""arguments_json":"{}""#, r#""arguments_json":"{\"path\":""#)
        .replace(
            r#""tool_name":"read_file","status""#,
            r#""tool_name":"write_file","status""#,
        );

    assert_eq!(parse_stored_session(&text), Err(SessionFormatError::Malformed));
}

#[test]
fn a_record_written_under_a_schema_this_trogonai_does_not_know_says_which_one() {
    let text = render(&[], SessionTokenUsage::default()).replace(r#""schema_version":1"#, r#""schema_version":7"#);

    assert_eq!(
        parse_stored_session(&text),
        Err(SessionFormatError::UnsupportedSchema { version: 7 })
    );
    assert_eq!(
        parse_schema_version(&text),
        Err(SessionFormatError::UnsupportedSchema { version: 7 })
    );
}

#[test]
fn a_history_shorter_than_the_record_claims_is_a_history_with_turns_missing() {
    let text = render(&[], SessionTokenUsage::default()).replace(r#""history_len":0"#, r#""history_len":3"#);

    assert_eq!(parse_stored_session(&text), Err(SessionFormatError::Malformed));
}

#[test]
fn a_record_from_before_feedback_was_kept_reads_as_having_none() {
    let text = one_step_session("")
        .replace(
            r#"{"schema_version":2,"tool_steps""#,
            r#"{"schema_version":1,"tool_steps""#,
        )
        .replace(r#","permission_feedback":[]"#, "");

    let read = parse_stored_session(&text).expect("a record an older trogonai wrote");
    let HistoryTurn::Assistant(turn) = &read.history[0] else {
        panic!("the record holds one assistant turn");
    };

    assert!(
        turn.execution.tool_steps[0].tool_results[0]
            .permission_feedback
            .is_empty()
    );
}

#[test]
fn steering_from_a_v3_execution_memory_keeps_its_round_and_prefix() {
    let text = render(&[], SessionTokenUsage::default()).replace(
        r#""history_len":0,"history":[]"#,
        concat!(
            r#""history_len":1,"history":[{"kind":"assistant","user":{"text":"inspect","images":[]},"#,
            r#""assistant":"done","execution":{"schema_version":3,"tool_steps":[{"assistant":"checking","#,
            r#""tool_calls":[{"id":"q-call-put","name":"write_file","arguments_json":"{}","provider_result":null}],"#,
            r#""tool_results":[{"tool_call_id":"q-call-put","tool_name":"write_file","status":"success","#,
            r#""output":"wrote","output_bytes":5,"stored_output_bytes":5,"truncated":false,"provider_native":false,"#,
            r#""created_at_ms":1,"permission_feedback":["read it after writing"]}]}],"files":[],"#,
            r#""steering":[{"text":"focus on rendering","assistant_prefix":"partial assistant","#,
            r#""after_tool_step_count":1}]}}]"#
        ),
    );

    let read = parse_stored_session(&text).expect("a v3 memory with steering");
    let HistoryTurn::Assistant(turn) = &read.history[0] else {
        panic!("the record holds one assistant turn");
    };
    assert_eq!(turn.execution.steering.len(), 1);
    assert_eq!(turn.execution.steering[0].text, "focus on rendering");
    assert_eq!(
        turn.execution.steering[0].assistant_prefix.as_deref(),
        Some("partial assistant")
    );
    assert_eq!(turn.execution.steering[0].after_tool_steps, 1);
}

#[test]
fn legacy_string_steering_is_pinned_to_the_end_of_the_turn() {
    let text = render(&[], SessionTokenUsage::default()).replace(
        r#""history_len":0,"history":[]"#,
        concat!(
            r#""history_len":1,"history":[{"kind":"assistant","user":{"text":"inspect","images":[]},"#,
            r#""assistant":"done","execution":{"schema_version":2,"tool_steps":[{"assistant":null,"#,
            r#""tool_calls":[],"tool_results":[]}],"files":[],"steering":["legacy steer"]}}]"#
        ),
    );

    let read = parse_stored_session(&text).expect("a v2 memory with string steering");
    let HistoryTurn::Assistant(turn) = &read.history[0] else {
        panic!("the record holds one assistant turn");
    };
    assert_eq!(turn.execution.steering.len(), 1);
    assert_eq!(turn.execution.steering[0].text, "legacy steer");
    assert_eq!(turn.execution.steering[0].after_tool_steps, 1);
    assert!(turn.execution.steering[0].assistant_prefix.is_none());
}

#[test]
fn a_summary_that_stood_in_for_turns_and_kept_none_of_them_says_so() {
    let text = render(&[], SessionTokenUsage::default()).replace(
        r#""history_len":0,"history":[]"#,
        concat!(
            r#""history_len":1,"history":[{"kind":"compacted_summary","summary":"what happened","#,
            r#""removed_turn_count":4,"compaction_count":1}]"#
        ),
    );

    let read = parse_stored_session(&text).expect("a record with one summary");
    let HistoryTurn::CompactedSummary(summary) = &read.history[0] else {
        panic!("the record holds one summary");
    };

    assert!(!summary.legacy.root_user_messages_complete);
    assert!(!summary.legacy.permission_feedback_complete);
}

#[test]
fn a_summary_that_stood_in_for_nothing_has_nothing_left_to_be_missing() {
    let text = render(&[], SessionTokenUsage::default()).replace(
        r#""history_len":0,"history":[]"#,
        concat!(
            r#""history_len":1,"history":[{"kind":"compacted_summary","summary":"nothing yet","#,
            r#""removed_turn_count":0,"compaction_count":0}]"#
        ),
    );

    let read = parse_stored_session(&text).expect("a record with one summary");
    let HistoryTurn::CompactedSummary(summary) = &read.history[0] else {
        panic!("the record holds one summary");
    };

    assert!(summary.legacy.root_user_messages_complete);
    assert!(summary.legacy.permission_feedback_complete);
}

#[test]
fn an_image_recorded_as_snapshotted_without_saying_what_of_is_refused() {
    let text = render(&[], SessionTokenUsage::default()).replace(
        r#""history_len":0,"history":[]"#,
        concat!(
            r#""history_len":1,"history":[{"kind":"assistant","user":{"text":"look","#,
            r#""images":[{"path":"/a.png","media_type":"image/png","#,
            r#""snapshot_path":"images/a.png","snapshot_sha256":null}]},"assistant":"ok"}]"#
        ),
    );

    assert_eq!(parse_stored_session(&text), Err(SessionFormatError::Malformed));
}

#[test]
fn where_a_session_belongs_can_be_read_without_reading_the_session() {
    let text = render(&[], SessionTokenUsage::default()).replace(r#""schema_version":1"#, r#""schema_version":41"#);

    assert_eq!(
        parse_workspace_root(&text).expect("an object"),
        WorkspaceRoot::new("/home/user/project")
    );
}

#[test]
fn a_listing_reads_the_head_of_a_record_and_never_its_history() {
    let history = vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("hello"),
        assistant: "hi".to_owned(),
        execution: ExecutionMemory::default(),
        provider_replay: None,
    }))];
    let text = render(&history, SessionTokenUsage::default());
    let summary = parse_session_summary(&text).expect("a record trogonai just wrote");
    let stored = stored(&history);

    assert_eq!(summary.id, stored.id);
    assert_eq!(summary.workspace_root, stored.workspace_root);
    assert_eq!(summary.created_at, stored.created_at);
    assert_eq!(summary.updated_at, stored.updated_at);
    assert_eq!(summary.conversation_language, stored.conversation_language);
    assert_eq!(summary.history_len, stored.history.len());
    assert_eq!(summary.schema_version, SchemaVersion::V1);
}

#[test]
fn a_head_that_is_whole_is_read_without_looking_at_what_is_under_it() {
    let text = concat!(
        r#"{"schema_version":1,"id":"early","workspace_root":null,"created_at_ms":1,"#,
        r#""updated_at_ms":2,"conversation_language":"en","history_len":9,"#,
        r#""history":[ this is not a history at all"#
    );
    let summary = parse_session_summary(text).expect("a head that is whole");

    assert_eq!(summary.id.as_str(), "early");
    assert_eq!(summary.history_len, 9);
    assert_eq!(parse_stored_session(text), Err(SessionFormatError::Malformed));
}

#[test]
fn a_head_written_under_the_history_is_still_read() {
    let text = r#"{"schema_version":1,"history":[{"role":"user","content":"hi"}],
            "id":"late","workspace_root":null,"created_at_ms":1,"updated_at_ms":2,
            "conversation_language":"en","history_len":1}"#;
    let summary = parse_session_summary(text).expect("a record that names its head last");

    assert_eq!(summary.id.as_str(), "late");
    assert_eq!(summary.workspace_root, None);
    assert_eq!(summary.history_len, 1);
}

#[test]
fn a_record_that_says_the_same_thing_twice_is_refused() {
    let text =
        render(&[], SessionTokenUsage::default()).replace(r#""history_len":0"#, r#""history_len":0,"id":"twice""#);

    assert_eq!(parse_session_summary(&text), Err(SessionFormatError::Malformed));
}

#[test]
fn a_head_missing_something_a_listing_needs_is_refused() {
    let text = render(&[], SessionTokenUsage::default()).replace(r#""conversation_language":"en","#, "");

    assert_eq!(parse_session_summary(&text), Err(SessionFormatError::Malformed));
}

#[test]
fn a_head_written_under_a_schema_this_trogonai_does_not_read_says_which() {
    let text = render(&[], SessionTokenUsage::default()).replace(r#""schema_version":1"#, r#""schema_version":7"#);

    assert_eq!(
        parse_session_summary(&text),
        Err(SessionFormatError::UnsupportedSchema { version: 7 })
    );
}

#[test]
fn a_session_that_named_nowhere_fixed_belongs_nowhere() {
    let text = render(&[], SessionTokenUsage::default())
        .replace(r#""workspace_root":"/home/user/project""#, r#""workspace_root":"""#);

    assert_eq!(parse_workspace_root(&text).expect("an object"), None);
    assert_eq!(
        parse_stored_session(&text)
            .expect("a record with no project")
            .workspace_root,
        None
    );
}

fn renamed_call_session(issued_id: &str) -> String {
    one_step_session("").replace(
        r#""provider_result":null"#,
        &format!(
            r#""provider_result":null,"issued_as":{{"id":"{issued_id}","source":{{"provider":"gateway","model":"m"}}}}"#
        ),
    )
}

#[test]
fn a_renamed_call_is_read_back_with_the_id_its_provider_issued() {
    let read = parse_stored_session(&renamed_call_session("call_0")).expect("a record with one renamed call");
    let calls: Vec<_> = read
        .history
        .iter()
        .filter_map(trogonai_harness_types::HistoryTurn::execution)
        .flat_map(|execution| &execution.tool_steps)
        .flat_map(|step| &step.tool_calls)
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id.as_str(), "c1");
    assert_eq!(calls[0].wire_id().as_str(), "call_0");
}

#[test]
fn an_issued_id_no_record_can_hold_is_malformed() {
    for id in [
        String::new(),
        "n".repeat(trogonai_harness_types::MAX_CONVERSATION_IDENTITY_BYTES + 1),
    ] {
        assert_eq!(
            parse_stored_session(&renamed_call_session(&id)),
            Err(SessionFormatError::Malformed)
        );
    }
}
