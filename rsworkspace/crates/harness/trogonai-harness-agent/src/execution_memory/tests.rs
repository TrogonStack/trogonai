use super::*;
use trogonai_harness_contracts::failure::ToolPermissionDenialReason;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::chat::ToolStatus;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::result::{CommittedFileContent, CommittedFileKind, CommittedFileLine, DiffStat};
use trogonai_harness_types::tool_output::{ToolReadEvidence, ToolResultObservations};
use trogonai_harness_types::{ToolName, TurnId};

fn clock() -> FixedClock {
    FixedClock::new()
}

#[test]
fn review_feedback_is_retained_only_for_review_denials() {
    assert!(review_feedback_for_denial(ToolPermissionDenialReason::ReviewCaution));
    assert!(review_feedback_for_denial(
        ToolPermissionDenialReason::ReviewEvidenceIncomplete
    ));
    assert!(review_feedback_for_denial(
        ToolPermissionDenialReason::ReviewUnavailable
    ));
    assert!(!review_feedback_for_denial(ToolPermissionDenialReason::UserDenied));
}

fn call_id(raw: &str) -> ToolCallId {
    ToolCallId::new(raw).expect("a non-empty call id")
}

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a non-empty tool name")
}

fn replay() -> ProviderReplay {
    ProviderReplay {
        source: trogonai_harness_types::provider::ProviderSelection {
            provider: trogonai_harness_types::provider::ProviderId::Gateway,
            model: trogonai_harness_types::ModelId::new("m").expect("model"),
        },
        parts_json: "[]".to_owned(),
    }
}

#[test]
fn an_answer_that_asked_for_nothing_is_kept_only_when_it_has_parts_to_replay() {
    let messages = [
        Message::Assistant {
            content: Some("plain".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: None,
            standalone_response: false,
        },
        Message::Assistant {
            content: Some("answered".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: Some(replay()),
            standalone_response: true,
        },
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a turn with no feedback");

    assert_eq!(memory.tool_steps.len(), 1);
    let step = &memory.tool_steps[0];
    assert_eq!(step.assistant.as_deref(), Some("answered"));
    assert_eq!(step.provider_replay.as_ref(), Some(&replay()));
    assert!(step.tool_calls.is_empty());
    assert!(step.tool_results.is_empty());
}

#[test]
fn parts_survive_a_round_persisted_verbatim() {
    let secret = "the key is sk-abcdefghijklmnopqrstuvwx";
    let messages = [Message::Assistant {
        content: Some(secret.to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(replay()),
        standalone_response: true,
    }];

    let memory = build_execution_memory(&clock(), &messages).expect("a turn with no feedback");

    let step = &memory.tool_steps[0];
    assert_eq!(step.provider_replay.as_ref(), Some(&replay()));
    assert_eq!(step.assistant.as_deref(), Some(secret));
}

#[test]
fn parts_are_dropped_when_a_call_the_turn_never_finished_is_left_out() {
    let calls = vec![
        call("c1", "read_file", r#"{"path":"a.txt"}"#),
        call("c2", "read_file", r#"{"path":"b.txt"}"#),
    ];
    let messages = [
        Message::Assistant {
            content: None,
            tool_calls: calls,
            provider_replay: Some(replay()),
            standalone_response: false,
        },
        result("c1", "read_file", "a"),
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a turn with no feedback");

    let step = &memory.tool_steps[0];
    assert_eq!(step.tool_calls.len(), 1);
    assert!(step.provider_replay.is_none());
}

#[test]
fn parts_survive_a_round_only_the_argument_spelling_of_which_changed() {
    assert_eq!(
        unchanged_provider_replay(
            Some(&replay()),
            Some("said"),
            Some("said"),
            &[call("c1", "read_file", r#"{"path":"a.txt","lines":2}"#)],
            &[call("c1", "read_file", r#"{ "lines": 2, "path": "a.txt" }"#)],
        ),
        Some(replay())
    );
}

fn call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(call_id(id), tool(name), arguments_json.to_owned())
}

fn result(id: &str, name: &str, content: &str) -> Message {
    Message::ToolResult {
        tool_call_id: call_id(id),
        tool_name: tool(name),
        content: content.to_owned(),
        status: ToolStatus::Success,
        memory: None,
        created_at: None,
    }
}

#[test]
fn an_id_with_nothing_to_hide_is_written_down_as_itself() {
    let id = call_id("call_42");
    assert_eq!(durable_call_id(&id), id);
}

#[test]
fn an_id_that_carried_a_credential_is_replaced_by_a_digest_of_itself() {
    let id = call_id("sk-abcdefghijklmnopqrstuvwx");
    let durable = durable_call_id(&id);

    assert!(
        durable.as_str().starts_with("redacted-"),
        "got {durable}, which still names the call by its secret"
    );
    assert_eq!(durable.as_str().len(), "redacted-".len() + 24);
    assert_eq!(
        durable,
        durable_call_id(&id),
        "a result has to find the call it answers on a second reading"
    );
}

#[test]
fn two_ids_that_differ_only_inside_the_secret_stay_two_ids() {
    let first = durable_call_id(&call_id("sk-aaaaaaaaaaaaaaaaaaaaaaaa"));
    let second = durable_call_id(&call_id("sk-bbbbbbbbbbbbbbbbbbbbbbbb"));

    assert_ne!(
        first, second,
        "masking alone would collapse these, and a result would be filed against the wrong call"
    );
}

#[test]
fn a_value_whose_key_says_it_is_a_credential_never_travels() {
    let redacted = redacted_arguments_json(
        "run_command",
        r#"{"command":"deploy","API_Key":"totally-ordinary-looking","count":3}"#,
    );

    assert!(redacted.contains(r#""API_Key":"[REDACTED]""#), "got {redacted}");
    assert!(redacted.contains(r#""command":"deploy""#), "got {redacted}");
    assert!(redacted.contains(r#""count":3"#), "got {redacted}");
}

#[test]
fn a_credential_that_looks_like_one_is_masked_wherever_it_sits() {
    let redacted = redacted_arguments_json(
        "run_command",
        r#"{"command":"curl -H 'Bearer sk-abcdefghijklmnopqrstuvwx'"}"#,
    );

    assert!(!redacted.contains("sk-abcdefghijkl"), "got {redacted}");
    assert!(redacted.contains("[redacted]"), "got {redacted}");
}

#[test]
fn a_web_fetch_url_keeps_its_destination_and_loses_what_signs_it() {
    let redacted = redacted_arguments_json(
        WEB_FETCH,
        r#"{"url":"https://user:hunter2@example.test/report?page=2&sig=abc123"}"#,
    );

    assert!(redacted.contains("example.test/report"), "got {redacted}");
    assert!(redacted.contains("page=2"), "got {redacted}");
    assert!(!redacted.contains("hunter2"), "got {redacted}");
    assert!(!redacted.contains("abc123"), "got {redacted}");
}

#[test]
fn a_url_argument_to_anything_else_is_only_masked() {
    let redacted = redacted_arguments_json(
        "read_file",
        r#"{"url":"https://user:hunter2@example.test/report?sig=abc123"}"#,
    );

    assert!(
        !redacted.contains("hunter2"),
        "userinfo is a credential wherever it appears, got {redacted}"
    );
    assert!(
        redacted.contains("sig=abc123"),
        "only web_fetch reads a url as a url, got {redacted}"
    );
}

#[test]
fn arguments_that_are_not_json_are_still_cleaned_before_they_are_kept() {
    let redacted = redacted_arguments_json("run_command", "not json at all sk-abcdefghijklmnopqrstuvwx");

    assert!(!redacted.contains("sk-abcdefghijkl"), "got {redacted}");
}

#[test]
fn a_credential_inside_an_array_is_masked_like_any_other_string() {
    let redacted = redacted_arguments_json("run_command", r#"{"args":["--auth","sk-abcdefghijklmnopqrstuvwx"]}"#);

    assert!(!redacted.contains("sk-abcdefghijkl"), "got {redacted}");
}

#[test]
fn a_read_names_the_file_it_read() {
    let evidence = file_evidence_for_tool(
        &call("c1", "read_file", r#"{"path":"src/main.rs"}"#),
        PersistedToolStatus::Success,
        None,
    )
    .expect("a read names a path");

    assert_eq!(evidence.path, "src/main.rs");
    assert_eq!(evidence.action, FileEvidenceAction::Read);
    assert!(!evidence.model_view_covers_full_file);
}

#[test]
fn a_search_falls_back_through_the_names_it_could_have_used() {
    for (arguments, expected) in [
        (r#"{"path":"src"}"#, "src"),
        (r#"{"directory":"lib"}"#, "lib"),
        (r#"{"query":"needle"}"#, "needle"),
    ] {
        let evidence = file_evidence_for_tool(&call("c1", "grep_files", arguments), PersistedToolStatus::Success, None)
            .expect("a search names something");
        assert_eq!(evidence.path, expected, "for {arguments}");
    }
}

#[test]
fn a_search_with_a_missing_or_empty_root_records_the_root_it_searched() {
    for arguments in [r#"{"pattern":"needle","path":""}"#, r#"{"pattern":"*.rs"}"#] {
        let evidence = file_evidence_for_tool(&call("c1", "grep_files", arguments), PersistedToolStatus::Success, None)
            .expect("a search without an explicit root searched the workspace root");

        assert_eq!(evidence.path, ".", "for {arguments}");
        assert_eq!(evidence.action, FileEvidenceAction::Search);
    }
}

#[test]
fn a_non_search_file_tool_with_an_empty_path_records_no_evidence() {
    let evidence = file_evidence_for_tool(
        &call("c1", "read_file", r#"{"path":""}"#),
        PersistedToolStatus::Success,
        None,
    );

    assert!(evidence.is_none());
}

#[test]
fn a_call_that_touches_no_file_leaves_no_evidence_about_one() {
    assert!(
        file_evidence_for_tool(
            &call("c1", "run_command", r#"{"command":"ls"}"#),
            PersistedToolStatus::Success,
            None,
        )
        .is_none()
    );
}

#[test]
fn arguments_trogonai_cannot_read_name_no_file() {
    assert!(
        file_evidence_for_tool(
            &call("c1", "read_file", "{not json"),
            PersistedToolStatus::Success,
            None,
        )
        .is_none()
    );
    assert!(
        file_evidence_for_tool(
            &call("c1", "read_file", r#"{"lines":12}"#),
            PersistedToolStatus::Success,
            None,
        )
        .is_none()
    );
}

#[test]
fn only_a_read_that_reached_the_model_whole_claims_to_have() {
    let whole = ToolResultMemory::inline(10, 10, false).covering(ReadCoverage::FileShown);
    let cases = [
        (whole.clone(), true),
        (
            ToolResultMemory::inline(10, 10, true).covering(ReadCoverage::FileShown),
            false,
        ),
        (whole.clone().stored("handle", "preview"), true),
        (
            ToolResultMemory::inline(10, 10, false).covering(ReadCoverage::FileHashed),
            false,
        ),
        (ToolResultMemory::inline(10, 10, false), false),
    ];

    for (memory, expected) in cases {
        let evidence = file_evidence_for_tool(
            &call("c1", "read_file", r#"{"path":"a.txt"}"#),
            PersistedToolStatus::Success,
            Some(&memory),
        )
        .expect("a read names a path");
        assert_eq!(evidence.model_view_covers_full_file, expected, "for {memory:?}");
    }
}

#[test]
fn a_read_that_failed_never_claims_to_have_seen_the_file() {
    let memory = ToolResultMemory::inline(10, 10, false).covering(ReadCoverage::FileShown);
    let evidence = file_evidence_for_tool(
        &call("c1", "read_file", r#"{"path":"a.txt"}"#),
        PersistedToolStatus::Failure,
        Some(&memory),
    )
    .expect("a read names a path");

    assert!(!evidence.model_view_covers_full_file);
    assert_eq!(evidence.status, PersistedToolStatus::Failure);
}

#[test]
fn a_write_makes_every_earlier_read_of_that_file_stale() {
    let mut files = vec![
        FileEvidence::new("a.txt", call_id("c1"), tool("read_file"), FileEvidenceAction::Read),
        FileEvidence::new("b.txt", call_id("c2"), tool("read_file"), FileEvidenceAction::Read),
        FileEvidence::new("a.txt", call_id("c3"), tool("write_file"), FileEvidenceAction::Write),
    ];

    mark_stale_file_evidence(&mut files);

    assert!(files[0].stale, "the read this write invalidated");
    assert!(!files[1].stale, "a read of a file nobody wrote");
    assert!(!files[2].stale, "the write itself is not stale evidence");
}

#[test]
fn a_write_that_failed_invalidates_nothing() {
    let mut files = vec![
        FileEvidence::new("a.txt", call_id("c1"), tool("read_file"), FileEvidenceAction::Read),
        FileEvidence::new("a.txt", call_id("c2"), tool("write_file"), FileEvidenceAction::Write).failed(),
    ];

    mark_stale_file_evidence(&mut files);

    assert!(!files[0].stale, "the file is as it was read");
}

#[test]
fn a_read_after_a_write_is_not_made_stale_by_it() {
    let mut files = vec![
        FileEvidence::new("a.txt", call_id("c1"), tool("write_file"), FileEvidenceAction::Write),
        FileEvidence::new("a.txt", call_id("c2"), tool("read_file"), FileEvidenceAction::Read),
    ];

    mark_stale_file_evidence(&mut files);

    assert!(!files[1].stale, "this read is of the file as the write left it");
}

#[test]
fn a_round_records_what_was_asked_what_came_back_and_what_was_said() {
    let messages = vec![
        Message::user("do the thing"),
        Message::assistant(
            Some("running it".to_owned()),
            vec![call("c1", "read_file", r#"{"path":"a.txt"}"#)],
        ),
        result("c1", "read_file", "file contents"),
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    assert_eq!(memory.tool_steps.len(), 1);
    let step = &memory.tool_steps[0];
    assert_eq!(step.assistant.as_deref(), Some("running it"));
    assert_eq!(step.tool_calls.len(), 1);
    assert_eq!(step.tool_results.len(), 1);
    assert_eq!(step.tool_results[0].output, "file contents");
    assert_eq!(memory.files.len(), 1);
    assert_eq!(memory.files[0].path, "a.txt");
}

#[test]
fn a_round_where_nothing_came_back_is_not_a_round() {
    let messages = vec![Message::assistant(
        Some("running it".to_owned()),
        vec![call("c1", "read_file", r#"{"path":"a.txt"}"#)],
    )];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    assert!(memory.tool_steps.is_empty());
}

#[test]
fn a_call_nobody_answered_is_left_out_of_the_calls_that_are_kept() {
    let messages = vec![
        Message::assistant(
            None,
            vec![
                call("c1", "read_file", r#"{"path":"a.txt"}"#),
                call("c2", "read_file", r#"{"path":"b.txt"}"#),
            ],
        ),
        result("c1", "read_file", "first"),
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    let calls = &memory.tool_steps[0].tool_calls;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id.as_str(), "c1");
}

#[test]
fn a_result_for_a_call_this_round_never_made_is_ignored() {
    let messages = vec![
        Message::assistant(None, vec![call("c1", "read_file", r#"{"path":"a.txt"}"#)]),
        result("c9", "read_file", "from somewhere else"),
        result("c1", "read_file", "first"),
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    assert_eq!(memory.tool_steps[0].tool_results.len(), 1);
    assert_eq!(memory.tool_steps[0].tool_results[0].output, "first");
}

#[test]
fn feedback_that_names_a_call_is_filed_against_that_call() {
    let messages = vec![
        Message::assistant(
            None,
            vec![
                call("c1", "read_file", r#"{"path":"a.txt"}"#),
                call("c2", "read_file", r#"{"path":"b.txt"}"#),
            ],
        ),
        result("c1", "read_file", "first"),
        result("c2", "read_file", "second"),
        Message::PermissionFeedback {
            content: "about the first".to_owned(),
            tool_call_id: Some(call_id("c1")),
        },
        Message::user("an ordinary aside"),
        Message::PermissionFeedback {
            content: "about the second".to_owned(),
            tool_call_id: Some(call_id("c2")),
        },
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    let results = &memory.tool_steps[0].tool_results;
    assert_eq!(results[0].permission_feedback, ["about the first"]);
    assert_eq!(results[1].permission_feedback, ["about the second"]);
}

#[test]
fn feedback_that_names_no_call_belongs_to_the_last_result() {
    let messages = vec![
        Message::assistant(
            None,
            vec![
                call("c1", "read_file", r#"{"path":"a.txt"}"#),
                call("c2", "read_file", r#"{"path":"b.txt"}"#),
            ],
        ),
        result("c1", "read_file", "first"),
        result("c2", "read_file", "second"),
        Message::PermissionFeedback {
            content: "go ahead".to_owned(),
            tool_call_id: None,
        },
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    let results = &memory.tool_steps[0].tool_results;
    assert!(results[0].permission_feedback.is_empty());
    assert_eq!(results[1].permission_feedback, ["go ahead"]);
}

#[test]
fn feedback_naming_a_call_with_no_result_is_dropped_rather_than_misfiled() {
    let messages = vec![
        Message::assistant(None, vec![call("c1", "read_file", r#"{"path":"a.txt"}"#)]),
        result("c1", "read_file", "first"),
        Message::PermissionFeedback {
            content: "about a call that never came back".to_owned(),
            tool_call_id: Some(call_id("c9")),
        },
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");

    assert!(memory.tool_steps[0].tool_results[0].permission_feedback.is_empty());
}

#[test]
fn feedback_before_any_result_is_a_turn_trogonai_refuses_to_write_down() {
    let messages = vec![
        Message::assistant(None, vec![call("c1", "read_file", r#"{"path":"a.txt"}"#)]),
        Message::PermissionFeedback {
            content: "about nothing".to_owned(),
            tool_call_id: None,
        },
    ];

    assert_eq!(
        build_execution_memory(&clock(), &messages),
        Err(ExecutionMemoryError::FeedbackWithoutResult)
    );
}

#[test]
fn execution_memory_persists_secret_bearing_arguments_results_and_provider_output_verbatim() {
    let arguments_json = r#"{"command":"echo ok && AI_GATEWAY_KEY=abcdefghijklmnop","api_key":"secret-value-123456"}"#;
    let provider_result = "provider echoed sk-abcdefghijklmnopqrstuvwxyz123456";
    let result_output = "TOOL_DATA_TOKEN=abcdefghijklmnopqrstuvwxyz\nBearer abcdefghijklmnopqrstuvwxyz1234";
    let messages = vec![
        Message::assistant(
            None,
            vec![ToolCall::provider_executed(
                call_id("call_secret"),
                tool("run_command"),
                arguments_json.to_owned(),
                provider_result.to_owned(),
            )],
        ),
        Message::ToolResult {
            tool_call_id: call_id("call_secret"),
            tool_name: tool("run_command"),
            content: result_output.to_owned(),
            status: ToolStatus::Success,
            memory: None,
            created_at: None,
        },
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a well-formed turn");
    let persisted_call = &memory.tool_steps[0].tool_calls[0];
    let persisted_result = &memory.tool_steps[0].tool_results[0];
    assert_eq!(persisted_result.output, result_output);
    let Provenance::ProviderExecuted { result } = &persisted_call.provenance else {
        panic!("expected provider executed call");
    };
    assert_eq!(result.as_str(), provider_result);
    let parsed: Value = serde_json::from_str(&persisted_call.arguments_json).expect("json");
    assert_eq!(
        parsed.get("api_key").and_then(Value::as_str),
        Some("secret-value-123456")
    );
}

#[test]
fn a_result_says_how_big_it_was_before_anything_was_taken_out_of_it() {
    let raw = "printed sk-abcdefghijklmnopqrstuvwx";
    let record = persisted_tool_result(
        &clock(),
        &call_id("c1"),
        tool("run_command"),
        PersistedToolStatus::Success,
        raw,
        None,
    );

    assert_eq!(record.output, raw);
    assert_eq!(record.memory.output_bytes(), raw.len());
    assert_eq!(record.memory.stored_output_bytes(), raw.len());
    assert!(!record.memory.was_truncated());
}

#[test]
fn a_result_that_already_knew_its_own_size_keeps_the_size_it_knew() {
    let preview = "sk-abcdefghijklmnopqrstuvwx";
    let memory = ToolResultMemory::inline(9_000, 64, true).stored("handle-1", preview);
    let record = persisted_tool_result(
        &clock(),
        &call_id("c1"),
        tool("run_command"),
        PersistedToolStatus::Success,
        "clamped",
        Some(&memory),
    );

    assert_eq!(record.memory.output_bytes(), 9_000);
    assert_eq!(record.memory.stored_output_bytes(), 64);
    assert!(record.memory.was_truncated());
    assert_eq!(record.memory.output().handle(), Some("handle-1"));
    assert_eq!(record.memory.output().preview(), Some(preview));
}

#[test]
fn a_round_is_written_down_at_the_moment_the_host_reports() {
    let record = persisted_tool_result(
        &clock(),
        &call_id("c1"),
        tool("run_command"),
        PersistedToolStatus::Success,
        "done",
        None,
    );

    assert!(record.created_at.is_some());
}

#[test]
fn a_provider_run_call_carries_its_answer_into_the_record_verbatim() {
    let provider_result = "found sk-abcdefghijklmnopqrstuvwx";
    let call = ToolCall::provider_executed(
        call_id("c1"),
        tool("web_search"),
        "{}".to_owned(),
        provider_result.to_owned(),
    );

    let Provenance::ProviderExecuted { result } = persisted_tool_call(&call).provenance else {
        panic!("a provider-run call stays a provider-run call");
    };
    assert_eq!(result, provider_result);
}

#[test]
fn committed_file_presentation_is_persisted_verbatim_under_the_durable_call_id() {
    let secret_id = call_id("ghp_abcdefghijklmnopqrstuvwxyz12345678901234");
    let secret_text = "API_KEY=abcdefghijklmnopqrstuvwxyz";
    let committed = CommittedFilePresentation {
        path: "secrets/notes.txt".to_owned(),
        kind: CommittedFileKind::Added,
        lines: vec![CommittedFileLine::addition(1, secret_text)],
        stat: DiffStat {
            additions: 120,
            deletions: 0,
        },
        truncated: true,
        previous_content: None,
        after_content: Some(CommittedFileContent::inline(format!("{secret_text}\n"))),
        lifecycle_id: Some(ToolLifecycleId::new(TurnId::new(8), secret_id.clone())),
        review_lines: None,
    };
    let memory = ToolResultMemory::inline(15, 15, false).committing(committed);

    let result = persisted_tool_result(
        &clock(),
        &secret_id,
        tool("write_file"),
        PersistedToolStatus::Success,
        "wrote notes.txt",
        Some(&memory),
    );
    let presentation = result.memory.committed_file().expect("the committed presentation");

    assert_eq!(presentation.path, "secrets/notes.txt");
    assert_eq!(presentation.lines[0].text(), secret_text);
    assert_eq!(
        presentation
            .after_content
            .as_ref()
            .and_then(CommittedFileContent::as_inline),
        Some("API_KEY=abcdefghijklmnopqrstuvwxyz\n")
    );
    assert_eq!(
        presentation.lifecycle_id.as_ref().map(|id| &id.call),
        Some(&result.call)
    );
    assert_ne!(result.call, secret_id);
}

#[test]
fn display_masking_preserves_benign_secret_like_words() {
    let input = "The tokenizer counts ordinary tokens.\n\
            A token is a lexical unit.\n\
            Authorization is an HTTP header.\n\
            A cookie policy can be public.";
    let masked = mask_text_for_display(input);
    assert_eq!(masked, input);
}

fn reported_read(path: &str) -> ToolResultMemory {
    ToolResultMemory::inline(10, 10, false)
        .covering(ReadCoverage::FileShown)
        .observing(ToolResultObservations {
            coverage: Some(ReadCoverage::FileShown),
            read: Some(ToolReadEvidence {
                path: path.into(),
                modified: None,
                content_hash: ContentHash::from_bytes([7; 32]),
            }),
            ..ToolResultObservations::default()
        })
}

fn declared_change(path: &str, kind: CommittedFileKind) -> ToolResultMemory {
    ToolResultMemory::inline(10, 10, false).committing(CommittedFilePresentation::new(
        path,
        kind,
        Vec::new(),
        DiffStat::default(),
    ))
}

fn asking(calls: Vec<ToolCall>) -> Message {
    Message::Assistant {
        content: None,
        tool_calls: calls,
        provider_replay: None,
        standalone_response: false,
    }
}

fn evidence(
    path: &str,
    name: &str,
    action: FileEvidenceAction,
    status: PersistedToolStatus,
    whole_file: bool,
) -> FileEvidence {
    let mut evidence = FileEvidence::new(path, call_id("c1"), tool(name), action);
    evidence.status = status;
    evidence.model_view_covers_full_file = whole_file;
    evidence
}

#[test]
fn a_reader_with_another_name_that_reports_a_read_records_read_evidence() {
    let memory = reported_read("/workspace/src/lib.rs");

    let named = file_evidence_for_tool(
        &call("c1", "peek_source", r#"{"path":"src/lib.rs"}"#),
        PersistedToolStatus::Success,
        Some(&memory),
    );
    let unnamed = file_evidence_for_tool(
        &call("c1", "peek_source", r#"{"file":"src/lib.rs"}"#),
        PersistedToolStatus::Success,
        Some(&memory),
    );

    assert_eq!(
        named,
        Some(evidence(
            "src/lib.rs",
            "peek_source",
            FileEvidenceAction::Read,
            PersistedToolStatus::Success,
            true,
        ))
    );
    assert_eq!(
        unnamed,
        Some(evidence(
            "/workspace/src/lib.rs",
            "peek_source",
            FileEvidenceAction::Read,
            PersistedToolStatus::Success,
            true,
        ))
    );
}

#[test]
fn a_writer_with_another_name_that_declares_a_mutation_records_change_evidence() {
    for (kind, action) in [
        (CommittedFileKind::Added, FileEvidenceAction::Write),
        (CommittedFileKind::Edited, FileEvidenceAction::Edit),
    ] {
        let memory = declared_change("notes/today.md", kind);

        let named = file_evidence_for_tool(
            &call("c1", "save_note", r#"{"path":"notes/today.md"}"#),
            PersistedToolStatus::Success,
            Some(&memory),
        );
        let unnamed = file_evidence_for_tool(
            &call("c1", "save_note", r#"{"target":"notes/today.md"}"#),
            PersistedToolStatus::Success,
            Some(&memory),
        );

        let expected = evidence(
            "notes/today.md",
            "save_note",
            action,
            PersistedToolStatus::Success,
            false,
        );
        assert_eq!(named, Some(expected.clone()), "for {kind:?}");
        assert_eq!(unnamed, Some(expected), "for {kind:?}");
    }
}

#[test]
fn the_result_declaration_decides_the_action_over_the_calls_name() {
    let written = file_evidence_for_tool(
        &call("c1", "read_file", r#"{"path":"src/lib.rs"}"#),
        PersistedToolStatus::Success,
        Some(&declared_change("src/lib.rs", CommittedFileKind::Added)),
    )
    .expect("a declared write is evidence whatever the call is named");
    let read = file_evidence_for_tool(
        &call("c1", "write_file", r#"{"path":"src/lib.rs"}"#),
        PersistedToolStatus::Success,
        Some(&reported_read("/workspace/src/lib.rs")),
    )
    .expect("a reported read is evidence whatever the call is named");

    assert_eq!(written.action, FileEvidenceAction::Write);
    assert_eq!(read.action, FileEvidenceAction::Read);
}

#[test]
fn a_change_declared_under_another_name_makes_an_earlier_read_stale() {
    let read = call("c1", "peek_source", r#"{"path":"src/lib.rs"}"#);
    let change = call("c2", "save_note", r#"{"path":"src/lib.rs"}"#);
    let answered = |call: &ToolCall, memory: ToolResultMemory| Message::ToolResult {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: "done".to_owned(),
        status: ToolStatus::Success,
        memory: Some(memory),
        created_at: None,
    };
    let messages = [
        asking(vec![read.clone()]),
        answered(&read, reported_read("/workspace/src/lib.rs")),
        asking(vec![change.clone()]),
        answered(&change, declared_change("src/lib.rs", CommittedFileKind::Edited)),
    ];

    let memory = build_execution_memory(&clock(), &messages).expect("a turn with no feedback");

    let actions: Vec<_> = memory.files.iter().map(|file| (file.action, file.stale)).collect();
    assert_eq!(
        actions,
        [(FileEvidenceAction::Read, true), (FileEvidenceAction::Edit, false)]
    );
}

#[test]
fn paths_a_call_only_touched_leave_no_evidence() {
    let memory = ToolResultMemory::inline(10, 10, false).observing(ToolResultObservations {
        touched_paths: vec!["build".into()],
        ..ToolResultObservations::default()
    });

    let evidence = file_evidence_for_tool(
        &call("c1", "create_folder", r#"{"path":"build"}"#),
        PersistedToolStatus::Success,
        Some(&memory),
    );

    assert_eq!(evidence, None);
}

#[test]
fn builtin_evidence_is_the_same_whether_or_not_the_result_reports_it() {
    let success = PersistedToolStatus::Success;
    let failure = PersistedToolStatus::Failure;
    let cases = [
        (
            "read_file",
            r#"{"path":"a.rs"}"#,
            success,
            Some(reported_read("/workspace/a.rs")),
            evidence("a.rs", "read_file", FileEvidenceAction::Read, success, true),
        ),
        (
            "read_file",
            r#"{"path":"a.rs"}"#,
            failure,
            None,
            evidence("a.rs", "read_file", FileEvidenceAction::Read, failure, false),
        ),
        (
            "write_file",
            r#"{"path":"a.rs","content":"x"}"#,
            success,
            Some(declared_change("a.rs", CommittedFileKind::Added)),
            evidence("a.rs", "write_file", FileEvidenceAction::Write, success, false),
        ),
        (
            "write_file",
            r#"{"path":"a.rs","content":"x"}"#,
            failure,
            None,
            evidence("a.rs", "write_file", FileEvidenceAction::Write, failure, false),
        ),
        (
            "edit_file",
            r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
            success,
            Some(declared_change("a.rs", CommittedFileKind::Edited)),
            evidence("a.rs", "edit_file", FileEvidenceAction::Edit, success, false),
        ),
        (
            "edit_file",
            r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
            failure,
            None,
            evidence("a.rs", "edit_file", FileEvidenceAction::Edit, failure, false),
        ),
        (
            "grep_files",
            r#"{"pattern":"x","path":"src"}"#,
            success,
            Some(ToolResultMemory::inline(10, 10, false)),
            evidence("src", "grep_files", FileEvidenceAction::Search, success, false),
        ),
        (
            "glob_files",
            r#"{"pattern":"*.rs"}"#,
            success,
            None,
            evidence(".", "glob_files", FileEvidenceAction::Search, success, false),
        ),
    ];

    for (name, arguments, status, memory, expected) in cases {
        let recorded = file_evidence_for_tool(&call("c1", name, arguments), status, memory.as_ref());
        assert_eq!(recorded, Some(expected), "for {name} {arguments} {status:?}");
    }
}
