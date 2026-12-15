use serde_json::json;
use trogonai_harness_types::chat::Provenance;
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::execution::FileEvidenceAction;
use trogonai_harness_types::id::ModelId;
use trogonai_harness_types::persisted_result::PersistedToolStatus;
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};
use trogonai_harness_types::result::{CommittedFileContent, CommittedFileLineKind};
use trogonai_harness_types::{
    ContentHash, ReadCoverage, ToolLinkedResource, ToolOutputFragment, ToolReadEvidence, ToolResultObservations,
    ToolStructuredContent, ToolUsage,
};

use super::*;

fn call_id() -> ToolCallId {
    ToolCallId::new("c1").expect("a call id")
}

fn committed() -> CommittedFilePresentation {
    CommittedFilePresentation {
        path: "src/main.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::restored(
            CommittedFileLineKind::Addition,
            None,
            Some(4),
            "let answer = 42;",
        )],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("let answer = 41;")),
        after_content: None,
        lifecycle_id: Some(ToolLifecycleId::new(TurnId::new(3), call_id())),
        review_lines: None,
    }
}

fn result() -> PersistedToolResult {
    PersistedToolResult {
        call: call_id(),
        tool_name: ToolName::new("edit_file").expect("a tool name"),
        status: PersistedToolStatus::Success,
        output: "edited".to_owned(),
        memory: ToolResultMemory::inline(64, 6, true)
            .stored("blob-1", "edi")
            .committing(committed())
            .replayable(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
                handle: "run-7".to_owned(),
                framed_bytes: 4096,
            }))
            .ending(CommandProcessOutcome::Signaled { signal: 9 })
            .carrying_output_fragments(vec![
                ToolOutputFragment::Json(ToolStructuredContent::parse(r#"{"changed":true}"#).expect("a JSON value")),
                ToolOutputFragment::LinkedResource(
                    ToolLinkedResource::new("file:///src/main.rs", Some("text/plain".to_owned()), None)
                        .expect("a linked resource"),
                ),
            ])
            .covering(ReadCoverage::FileShown)
            .observing(ToolResultObservations {
                touched_paths: vec!["src/main.rs".into()],
                coverage: Some(ReadCoverage::FileShown),
                read: Some(ToolReadEvidence {
                    path: "src/main.rs".into(),
                    modified: Some(UnixMillis::new(1_700_000_000_000)),
                    content_hash: ContentHash::of(b"let answer = 41;"),
                }),
                usage: Some(ToolUsage {
                    input_tokens: 7,
                    output_tokens: 3,
                    web_search_requests: 0,
                }),
                selected_dynamic_tool: None,
            }),
        provider_native: false,
        review_feedback: false,
        created_at: Some(UnixMillis::new(1_700_000_000_000)),
        permission_feedback: vec!["allow once".to_owned()],
    }
}

fn execution() -> ExecutionMemory {
    ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: Some("editing".to_owned()),
            tool_calls: vec![ToolCall::local(
                call_id(),
                ToolName::new("edit_file").expect("a tool name"),
                r#"{"path":"src/main.rs"}"#.to_owned(),
            )],
            tool_results: vec![result()],
            ..ToolExecutionStep::default()
        }],
        files: vec![FileEvidence {
            path: "src/main.rs".to_owned(),
            new_path: None,
            call: call_id(),
            tool_name: ToolName::new("edit_file").expect("a tool name"),
            action: FileEvidenceAction::Edit,
            status: PersistedToolStatus::Success,
            model_view_covers_full_file: true,
            stale: false,
        }],
        ..ExecutionMemory::default()
    }
}

fn assistant_turn() -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn {
            text: "fix it".to_owned(),
            images: Vec::new(),
            work_id: Some(WorkId::new("job-9").expect("a work id")),
            message_id: None,
            operations: Vec::new(),
        },
        assistant: "done".to_owned(),
        execution: execution(),
        provider_replay: None,
    }))
}

fn round_trip(turn: &HistoryTurn) -> HistoryTurn {
    parse_durable_turn(&durable_turn_json(turn)).expect("a turn this wrote")
}

#[test]
fn everything_a_turn_did_is_still_there_after_it_has_been_written_and_read() {
    let turn = assistant_turn();
    assert_eq!(round_trip(&turn), turn);
}

#[test]
fn a_provider_executed_web_search_result_survives_a_durable_round_trip() {
    let search_call_id = ToolCallId::new("search-1").expect("a call id");
    let search_name = ToolName::new("web_search").expect("a tool name");
    let search_result_json = r#"{"results":[{"title":"Tokio","url":"https://tokio.rs"}]}"#;
    let call = ToolCall::provider_executed(
        search_call_id.clone(),
        search_name.clone(),
        r#"{"query":"rust async runtimes"}"#.to_owned(),
        search_result_json.to_owned(),
    );
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn {
            text: "search for rust async runtimes".to_owned(),
            images: Vec::new(),
            work_id: None,
            message_id: None,
            operations: Vec::new(),
        },
        assistant: "Here is what I found.".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![ToolExecutionStep {
                assistant: Some("searching".to_owned()),
                tool_calls: vec![call.clone()],
                tool_results: vec![
                    PersistedToolResult::new(
                        search_call_id,
                        search_name,
                        PersistedToolStatus::Success,
                        search_result_json,
                    )
                    .with_review_feedback(false),
                ],
                ..ToolExecutionStep::default()
            }],
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }));

    let restored = round_trip(&turn);

    // (e) the terminal result is visible: the provider-executed call
    // still carries the exact text the provider returned.
    let HistoryTurn::Assistant(assistant) = &restored else {
        panic!("expected an assistant turn");
    };
    let restored_call = &assistant.execution.tool_steps[0].tool_calls[0];
    let Provenance::ProviderExecuted { result } = &restored_call.provenance else {
        panic!("expected the call to stay provider-executed");
    };
    assert_eq!(result, search_result_json);
    // ...and it survives the whole durable round trip, byte for byte.
    assert_eq!(restored, turn);
}

#[test]
fn schema_ten_results_without_typed_fragments_still_read_back() {
    let mut record = durable_turn_json(&assistant_turn());
    record["execution"]["schema_version"] = 10.into();
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("output_fragments");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("tool_image_handle");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("observations");

    let HistoryTurn::Assistant(turn) = parse_durable_turn(&record).expect("a schema ten turn") else {
        panic!("an assistant turn reads back as one");
    };
    assert!(
        turn.execution.tool_steps[0].tool_results[0]
            .memory
            .output_fragments()
            .is_empty()
    );
}

#[test]
fn schema_eleven_results_without_image_handles_still_read_back() {
    let mut record = durable_turn_json(&assistant_turn());
    record["execution"]["schema_version"] = 11.into();
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("tool_image_handle");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("observations");

    let HistoryTurn::Assistant(turn) = parse_durable_turn(&record).expect("a schema eleven turn") else {
        panic!("an assistant turn reads back as one");
    };
    assert!(
        turn.execution.tool_steps[0].tool_results[0]
            .memory
            .image_handle()
            .is_none()
    );
}

#[test]
fn tool_image_handle_survives_durable_execution_memory_round_trip() {
    let mut turn = assistant_turn();
    let HistoryTurn::Assistant(assistant) = &mut turn else {
        panic!("an assistant turn");
    };
    assistant.execution.tool_steps[0].tool_results[0].memory = assistant.execution.tool_steps[0].tool_results[0]
        .memory
        .clone()
        .saving_images("image-result-shell-12345678-1234567890abcdef.txt");

    assert_eq!(round_trip(&turn), turn);
}

#[test]
fn schema_twelve_results_without_observations_still_read_back() {
    let mut record = durable_turn_json(&assistant_turn());
    record["execution"]["schema_version"] = 12.into();
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("observations");

    let HistoryTurn::Assistant(turn) = parse_durable_turn(&record).expect("a schema twelve turn") else {
        panic!("an assistant turn reads back as one");
    };
    assert!(
        turn.execution.tool_steps[0].tool_results[0]
            .memory
            .observations()
            .is_none()
    );
}

#[test]
fn a_record_carrying_a_field_this_trogonai_does_not_know_is_refused_rather_than_read_around() {
    let mut record = durable_turn_json(&assistant_turn());
    record
        .as_object_mut()
        .expect("an object")
        .insert("mood".to_owned(), "cheerful".into());
    assert_eq!(
        parse_durable_turn(&record),
        Err(SessionFormatError::Malformed),
        "a field a later trogonai added must not be dropped by this one"
    );
}

#[test]
fn a_turn_that_stopped_before_it_did_anything_does_not_claim_to_have_done_something() {
    let turn = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("stop"))));
    let record = durable_turn_json(&turn);
    assert!(
        !record.as_object().expect("an object").contains_key("execution"),
        "a turn with an empty memory writes no memory"
    );
    assert_eq!(round_trip(&turn), turn);
}

fn cancelled_command_turn() -> HistoryTurn {
    HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
        definition: None,
        user: UserTurn::new("run the server"),
        assistant: None,
        tool_call: Some(ToolCall::local(
            call_id(),
            ToolName::new("run_command").expect("a tool name"),
            "{}".to_owned(),
        )),
        completed_tool_names: Vec::new(),
        execution: ExecutionMemory::default(),
        cancelled_command: Some(CancelledCommandPresentation {
            output_replay: Some(CommandOutputReplay::Unavailable),
            command_artifact_handle: Some("artifact-2".to_owned()),
        }),
        terminal_reason: InterruptedTerminalReason::Cancelled,
        cancellation_origin: CancellationOrigin::Turn,
    }))
}

#[test]
fn what_was_left_of_a_stopped_command_survives_beside_the_command_it_was_left_by() {
    let turn = cancelled_command_turn();
    assert_eq!(round_trip(&turn), turn);
}

#[test]
fn a_turn_that_ran_no_command_cannot_claim_what_a_command_left_behind() {
    let mut record = durable_turn_json(&cancelled_command_turn());
    let entry = record.as_object_mut().expect("an object");
    entry.insert("tool_call".to_owned(), Value::Null);
    assert_eq!(parse_durable_turn(&record), Err(SessionFormatError::Malformed));

    let mut record = durable_turn_json(&cancelled_command_turn());
    let entry = record.as_object_mut().expect("an object");
    entry.insert("terminal_reason".to_owned(), "failed".into());
    assert_eq!(
        parse_durable_turn(&record),
        Err(SessionFormatError::Malformed),
        "a turn that broke did not have a command cancelled out from under it"
    );
}

#[test]
fn text_a_summary_replaced_is_not_written_and_is_not_claimed_to_be_complete() {
    let turn = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("so far", 3, 1));
    let record = durable_turn_json(&turn);
    assert_eq!(record.as_object().expect("an object").len(), 4);
    let HistoryTurn::CompactedSummary(read_back) = round_trip(&turn) else {
        panic!("a summary reads back as a summary");
    };
    assert!(read_back.legacy.root_user_messages.is_empty());
    assert!(
        !read_back.legacy.root_user_messages_complete,
        "turns were removed and none of their text was kept"
    );
}

#[test]
fn an_older_summary_that_kept_its_text_is_read_as_having_kept_all_of_it() {
    let record = json!({
        "kind": "compacted_summary",
        "summary": "so far",
        "removed_turn_count": 2,
        "compaction_count": 1,
        "root_user_messages": ["first", "second"],
    });
    let HistoryTurn::CompactedSummary(summary) = parse_durable_turn(&record).expect("an older summary") else {
        panic!("a summary reads back as a summary");
    };
    assert_eq!(summary.legacy.root_user_messages.len(), 2);
    assert!(summary.legacy.root_user_messages_complete);
    assert!(
        !summary.legacy.permission_feedback_complete,
        "turns were removed and no feedback was kept"
    );
}

#[test]
fn a_summary_that_carries_feedback_without_saying_whether_it_is_all_of_it_is_refused() {
    let record = json!({
        "kind": "compacted_summary",
        "summary": "so far",
        "removed_turn_count": 2,
        "compaction_count": 1,
        "root_user_messages": [],
        "root_user_messages_complete": true,
        "permission_feedback": ["allow once"],
    });
    assert_eq!(parse_durable_turn(&record), Err(SessionFormatError::Malformed));
}

#[test]
fn arguments_that_are_not_a_document_are_emptied_and_the_answer_beside_them_says_so() {
    let mut record = durable_turn_json(&assistant_turn());
    record["execution"]["tool_steps"][0]["tool_calls"][0]["arguments_json"] = "{not json".into();
    let HistoryTurn::Assistant(turn) = parse_durable_turn(&record).expect("a repaired turn") else {
        panic!("an assistant turn reads back as one");
    };
    let step = &turn.execution.tool_steps[0];
    assert_eq!(step.tool_calls[0].arguments_json, "{}");
    assert_eq!(step.tool_results[0].status, PersistedToolStatus::Failure);
    assert!(
        step.tool_results[0].output.contains("edit_file"),
        "the answer names the tool whose arguments could not be read"
    );
}

#[test]
fn a_snapshot_is_written_by_where_it_sits_in_the_session_not_where_it_was_captured() {
    let user = UserTurn {
        text: "look".to_owned(),
        images: vec![ImageAttachment {
            id: 1,
            path: "/home/somebody/shot.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: Some("/sessions/abc/images/shot.png".to_owned()),
            snapshot_sha256: Some("ab12".to_owned()),
        }],
        work_id: None,
        message_id: None,
        operations: Vec::new(),
    };
    let record = durable_user_turn_json(&user);
    assert_eq!(record["images"][0]["snapshot_path"], "images/shot.png");
    assert_eq!(
        parse_durable_user_turn(&record).expect("a turn this wrote").images[0]
            .snapshot_path
            .as_deref(),
        Some("images/shot.png")
    );
}

#[test]
fn an_image_that_names_a_snapshot_without_saying_what_was_in_it_is_refused() {
    let record = json!({
        "text": "look",
        "images": [{
            "id": 1,
            "path": "/home/somebody/shot.png",
            "media_type": "image/png",
            "snapshot_path": "images/shot.png",
        }],
    });
    assert_eq!(parse_durable_user_turn(&record), Err(SessionFormatError::Malformed));
}

#[test]
fn a_message_id_is_kept_beside_the_turn_and_read_back() {
    let named = UserTurn::new("go").named(MessageId::new("0123456789abcdef0123456789abcdef").expect("an id"));
    let record = durable_user_turn_json(&named);
    assert_eq!(record["message_id"], "0123456789abcdef0123456789abcdef");
    assert_eq!(parse_durable_user_turn(&record), Ok(named.clone()));

    let with_work = named.for_work(WorkId::new("job-9").expect("a work id"));
    assert_eq!(
        parse_durable_user_turn(&durable_user_turn_json(&with_work)),
        Ok(with_work)
    );
}

#[test]
fn the_prompts_a_client_named_are_kept_beside_the_turn_and_read_back() {
    let mut user = UserTurn::new("go");
    for answer in [None, Some(json!({ "messageId": "m1" }))] {
        user.operations.push(TurnOperation {
            id: OperationId::new("op-1").expect("an id"),
            fingerprint: ContentHash::of(b"go"),
            answer,
        });
    }
    let record = durable_user_turn_json(&user);
    assert_eq!(parse_durable_user_turn(&record), Ok(user));

    for broken in [
        json!([]),
        json!("op-1"),
        json!([{ "id": "op-1", "answer": null }]),
        json!([{ "id": "op-1", "fingerprint": "short", "answer": null }]),
        json!([{ "id": "", "fingerprint": ContentHash::of(b"go").to_string(), "answer": null }]),
    ] {
        let mut record = record.clone();
        record["operations"] = broken;
        assert_eq!(parse_durable_user_turn(&record), Err(SessionFormatError::Malformed));
    }
}

#[test]
fn a_turn_without_a_message_id_is_written_as_it_always_was() {
    let record = durable_user_turn_json(&UserTurn::new("go"));
    assert_eq!(record, json!({ "text": "go", "images": [] }));
    // Records written before ids were kept still read, with no id.
    for older in [
        json!({ "text": "go", "images": [] }),
        json!({ "text": "go", "images": [], "work_id": "job-9" }),
    ] {
        assert_eq!(
            parse_durable_user_turn(&older).expect("an older record").message_id,
            None
        );
    }
}

#[test]
fn a_user_turn_with_a_member_nobody_writes_is_still_refused() {
    let record = json!({ "text": "go", "images": [], "mood": "curious" });
    assert_eq!(parse_durable_user_turn(&record), Err(SessionFormatError::Malformed));
    let unnamed = json!({ "text": "go", "images": [], "message_id": "" });
    assert_eq!(parse_durable_user_turn(&unnamed), Err(SessionFormatError::Malformed));
}

#[test]
fn work_that_could_not_be_named_is_not_read_back_as_work() {
    let record = json!({ "text": "go", "images": [], "work_id": "" });
    assert_eq!(parse_durable_user_turn(&record), Err(SessionFormatError::Malformed));
}

#[test]
fn bytes_no_turn_can_hold_are_refused_rather_than_rewritten() {
    let mut record = durable_turn_json(&assistant_turn());
    record["execution"]["tool_steps"][0]["tool_results"][0]["output"] = json!({ "encoding": "base64", "data": "/wA=" });
    assert_eq!(
        parse_durable_turn(&record),
        Err(SessionFormatError::Malformed),
        "output the model was shown is text, and these bytes are not"
    );
}

#[test]
fn an_answer_kept_outside_the_transcript_needs_both_the_handle_and_the_preview() {
    let mut record = durable_turn_json(&assistant_turn());
    record["execution"]["tool_steps"][0]["tool_results"][0]["preview"] = Value::Null;
    assert_eq!(parse_durable_turn(&record), Err(SessionFormatError::Malformed));
}

#[test]
fn an_older_memory_written_before_feedback_was_recorded_reads_back_with_none() {
    let record = json!({
        "schema_version": 1,
        "tool_steps": [{
            "assistant": Value::Null,
            "tool_calls": [],
            "tool_results": [{
                "tool_call_id": "c1",
                "tool_name": "read_file",
                "status": "success",
                "output": "hi",
                "output_handle": Value::Null,
                "preview": Value::Null,
                "output_bytes": 2,
                "stored_output_bytes": 2,
                "truncated": false,
                "provider_native": false,
                "created_at_ms": 0,
            }],
        }],
        "files": [],
    });
    let memory = parse_durable_execution(&record).expect("an older memory");
    let result = &memory.tool_steps[0].tool_results[0];
    assert!(result.permission_feedback.is_empty());
    assert_eq!(result.created_at, None, "zero is not an instant");
}

#[test]
fn a_memory_written_under_a_schema_no_trogonai_wrote_is_refused() {
    let record = json!({ "schema_version": 10, "tool_steps": [], "files": [] });
    assert_eq!(parse_durable_execution(&record), Err(SessionFormatError::Malformed));
}

#[test]
fn a_record_identifier_spelled_another_way_is_not_one_this_wrote() {
    let mut record = legacy_background_record();
    record["background_record_id"] = "0123456789ABCDEF0123456789ABCDEF".into();
    assert_eq!(parse_durable_turn(&record), Err(SessionFormatError::Malformed));
}

/// The shape an older runtime wrote for a turn that left a command running.
fn legacy_background_record() -> Value {
    json!({
        "kind": "background_command",
        "user": { "text": "run", "images": [] },
        "log_path": "/tmp/log",
        "expect_url": false,
        "url": Value::Null,
        "background_record_id": Value::Null,
    })
}

#[test]
fn a_turn_an_older_trogonai_left_a_command_running_after_reads_as_one_the_model_answered() {
    let turn = parse_durable_turn(&legacy_background_record()).expect("a folded turn");

    let HistoryTurn::Assistant(assistant) = turn else {
        panic!("a background record reads back as an assistant turn");
    };
    assert_eq!(assistant.user.text, "run");
    assert_eq!(
        assistant.assistant,
        "[Historical command record: trogonai no longer owns or controls this process; \
             former log=/tmp/log]"
    );
    assert!(assistant.execution.is_empty());
}

#[test]
fn what_the_model_said_before_a_command_outlived_its_turn_is_kept_above_the_notice() {
    let mut record = legacy_background_record();
    let object = record.as_object_mut().expect("an object");
    object.insert("assistant".to_owned(), "started it".into());
    object.insert(
        "execution".to_owned(),
        durable_execution_json(&ExecutionMemory::default()),
    );
    object.insert("url".to_owned(), "http://localhost:3000".into());

    let turn = parse_durable_turn(&record).expect("a folded turn");

    let HistoryTurn::Assistant(assistant) = turn else {
        panic!("a background record reads back as an assistant turn");
    };
    assert_eq!(
        assistant.assistant,
        "started it\n[Historical command record: trogonai no longer owns or controls this \
             process; former log=/tmp/log; recorded url=http://localhost:3000]"
    );
}

#[test]
fn terminal_action_presentation_survives_being_written_and_read_back() {
    let cases = [
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Started),
        TerminalActionPresentation::Returned(TerminalReturnPresentation::ConditionMet),
        TerminalActionPresentation::Returned(TerminalReturnPresentation::SafetyCeiling),
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Cancelled),
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Exited { code: 7 }),
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Signaled { signal: 9 }),
        TerminalActionPresentation::Failed(
            trogonai_harness_types::result::TerminalFailurePresentation::SessionNotFound,
        ),
        TerminalActionPresentation::Failed(
            trogonai_harness_types::result::TerminalFailurePresentation::CapacityExceeded,
        ),
    ];
    for case in cases {
        let encoded = terminal_action_json(case);
        assert_eq!(
            parse_optional_terminal_action(&encoded).expect("a terminal action"),
            Some(case)
        );
    }
}

#[test]
fn provider_replay_survives_being_written_and_read_back_on_a_turn_and_a_step() {
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("anthropic/claude-opus-4").expect("a model"),
        },
        parts_json: r#"[{"type":"text","text":"done"}]"#.to_owned(),
    };
    let mut turn = assistant_turn();
    if let HistoryTurn::Assistant(assistant) = &mut turn {
        assistant.provider_replay = Some(replay.clone());
        assistant.execution.tool_steps[0].provider_replay = Some(replay.clone());
    }
    let read_back = round_trip(&turn);
    let HistoryTurn::Assistant(assistant) = read_back else {
        panic!("an assistant turn reads back as one");
    };
    assert_eq!(assistant.provider_replay.as_ref(), Some(&replay));
    assert_eq!(
        assistant.execution.tool_steps[0].provider_replay.as_ref(),
        Some(&replay)
    );

    let mut record = durable_turn_json(&turn);
    record.as_object_mut().expect("an object").remove("provider_replay");
    record["execution"]["schema_version"] = 8.into();
    record["execution"]["tool_steps"][0]
        .as_object_mut()
        .expect("a step")
        .remove("provider_replay");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("review_feedback");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("output_fragments");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("tool_image_handle");
    record["execution"]["tool_steps"][0]["tool_results"][0]
        .as_object_mut()
        .expect("a result")
        .remove("observations");
    let legacy = parse_durable_turn(&record).expect("a turn without replay fields");
    let HistoryTurn::Assistant(legacy_assistant) = legacy else {
        panic!("an assistant turn reads back as one");
    };
    assert!(legacy_assistant.provider_replay.is_none());
    assert!(legacy_assistant.execution.tool_steps[0].provider_replay.is_none());
}

#[test]
fn a_terminal_action_on_a_result_survives_being_written_and_read_back() {
    let mut turn = assistant_turn();
    let HistoryTurn::Assistant(assistant) = &mut turn else {
        panic!("an assistant turn");
    };
    assistant.execution.tool_steps[0].tool_results[0].memory = assistant.execution.tool_steps[0].tool_results[0]
        .memory
        .clone()
        .terminating(TerminalActionPresentation::Returned(
            TerminalReturnPresentation::ConditionMet,
        ));
    assert_eq!(round_trip(&turn), turn);
}

#[test]
fn review_feedback_survives_durable_execution_memory_round_trip() {
    for review_feedback in [false, true] {
        let mut turn = assistant_turn();
        let HistoryTurn::Assistant(assistant) = &mut turn else {
            panic!("an assistant turn");
        };
        assistant.execution.tool_steps[0].tool_results[0] = PersistedToolResult::new(
            call_id(),
            ToolName::new("shell").expect("a tool name"),
            PersistedToolStatus::Failure,
            "Security review held this action.",
        )
        .with_review_feedback(review_feedback);
        let encoded = durable_execution_json(&assistant.execution);
        let decoded = parse_durable_execution(&encoded).expect("execution memory");
        assert_eq!(decoded.tool_steps[0].tool_results[0].review_feedback, review_feedback);
        assert_eq!(
            decoded.tool_steps[0].tool_results[0].output,
            "Security review held this action."
        );
        assert_eq!(
            decoded.tool_steps[0].tool_results[0].status,
            PersistedToolStatus::Failure
        );
    }
}

fn ran_under(mut turn: HistoryTurn, definition: ContentHash) -> HistoryTurn {
    match &mut turn {
        HistoryTurn::Assistant(assistant) => assistant.definition = Some(definition),
        HistoryTurn::Interrupted(interrupted) => interrupted.definition = Some(definition),
        HistoryTurn::CompactedSummary(_) => panic!("a summary runs under no definition"),
    }
    turn
}

#[test]
fn a_turn_still_names_the_definition_it_ran_under_once_written_and_read() {
    let definition = ContentHash::of(b"the shipped definition");
    for turn in [
        ran_under(assistant_turn(), definition),
        ran_under(cancelled_command_turn(), definition),
        ran_under(
            HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("stop")))),
            definition,
        ),
    ] {
        let record = durable_turn_json(&turn);
        assert_eq!(record["definition"], definition.to_string());
        assert_eq!(round_trip(&turn), turn);
    }
}

#[test]
fn a_turn_that_ran_under_no_definition_is_written_as_before() {
    let record = durable_turn_json(&assistant_turn());
    assert!(
        !record.as_object().expect("an object").contains_key("definition"),
        "a turn with no definition writes no definition key, so older readers still read it"
    );
}

#[test]
fn a_definition_slot_holding_anything_but_a_digest_is_refused() {
    let turn = ran_under(assistant_turn(), ContentHash::of(b"the shipped definition"));
    let digest = durable_turn_json(&turn)["definition"]
        .as_str()
        .expect("a digest")
        .to_owned();
    for written in [json!(digest.to_uppercase()), json!("abc"), json!(null), json!(7)] {
        let mut record = durable_turn_json(&turn);
        record["definition"] = written.clone();
        assert_eq!(
            parse_durable_turn(&record),
            Err(SessionFormatError::Malformed),
            "{written} names no definition a runtime wrote"
        );
    }
}
