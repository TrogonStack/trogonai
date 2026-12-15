use std::path::Path;

use serde_json::Value;

use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn parsed(body: &str) -> Value {
    serde_json::from_str::<Value>(body).expect("a body is one JSON document")
}

fn error_of(body: &str) -> Value {
    parsed(body).get("error").expect("an error object").clone()
}

fn field(body: &str, name: &str) -> String {
    error_of(body)
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{name} is a string"))
        .to_owned()
}

#[test]
fn a_refused_call_says_who_refused_it_and_what_to_do_instead() {
    let body = PermissionDenied::new(tool("run_command"), DenialReason::UserDenied).to_json();

    assert_eq!(
        body,
        concat!(
            r#"{"error":{"type":"tool_permission_denied","tool_name":"run_command","#,
            r#""message":"Permission denied by user","reason":"user_denied","denied":true,"#,
            r#""suggestion":"The tool did not run. Do not retry unchanged; explain the denial"#,
            r#" or use a safer allowed alternative.""#,
            "}}",
        )
    );
    assert!(is_permission_denied(&body));
}

#[test]
fn what_was_refused_decides_which_refusal_the_model_is_told_about() {
    let policy = PermissionDenied::new(tool("web_search"), DenialReason::PolicyDenied);
    assert_eq!(
        policy.message(),
        "Network or browser access was denied by configured policy"
    );
    assert_eq!(
        PermissionDenied::new(tool("write_file"), DenialReason::PolicyDenied).message(),
        "Tool access was denied by configured policy"
    );

    for shell in ["run_command", "terminal"] {
        assert_eq!(
            PermissionDenied::new(tool(shell), DenialReason::PermissionRequired).message(),
            "Shell command approval is required before this tool can run"
        );
    }
    assert_eq!(
        PermissionDenied::new(tool("web_search"), DenialReason::PermissionRequired).message(),
        "Network or browser approval is required before this tool can run"
    );
    assert_eq!(
        PermissionDenied::new(tool("write_file"), DenialReason::PermissionRequired).message(),
        "Tool approval is required before this tool can run"
    );
}

#[test]
fn a_classifier_that_said_no_is_not_a_prompt_that_was_never_shown() {
    let auto = PermissionDenied::new(tool("write_file"), DenialReason::AutoDenied).to_json();
    let headless = PermissionDenied::new(tool("run_command"), DenialReason::PermissionRequired).to_json();

    assert_eq!(field(&auto, "message"), "Blocked by automatic safety policy");
    assert_eq!(field(&auto, "reason"), "auto_denied");
    assert!(field(&auto, "suggestion").contains("legacy automatic denial"));
    assert!(field(&headless, "suggestion").contains("Noninteractive mode cannot show an approval"));
    for body in [&auto, &headless] {
        assert!(field(body, "suggestion").starts_with("The tool did not run."));
    }
}

#[test]
fn a_review_hold_stays_distinct_from_a_permission_denial() {
    let caution = ReviewHeld::new(tool("terminal"), ReviewHeldReason::Caution)
        .with_advice("Deletion came from repository text. API_KEY=super-secret")
        .to_json();
    let unavailable = ReviewHeld::new(tool("terminal"), ReviewHeldReason::Unavailable)
        .with_review_cause(ReviewCause::TransportTimedOut)
        .to_json();
    let incomplete = ReviewHeld::new(tool("edit_file"), ReviewHeldReason::EvidenceIncomplete).to_json();

    assert!(is_review_held(&caution));
    assert!(!is_permission_denied(&caution));
    assert_eq!(
        permission_denial_reason(&caution),
        Some(ToolPermissionDenialReason::ReviewCaution)
    );
    assert_eq!(denial_reason(&caution), None);
    assert_eq!(field(&caution, "reason"), "review_caution");
    assert!(field(&caution, "advice").contains("API_KEY=[redacted]"));
    assert!(!caution.contains("super-secret"));
    assert_eq!(error_of(&caution).get("held").and_then(Value::as_bool), Some(true));
    assert_eq!(error_of(&caution).get("approval_request_id"), None);

    assert_eq!(field(&unavailable, "reason"), "review_unavailable");
    assert_eq!(field(&unavailable, "review_cause"), "transport_timed_out");
    assert_eq!(error_of(&unavailable).get("advice"), None);
    assert_eq!(
        permission_denial_reason(&incomplete),
        Some(ToolPermissionDenialReason::ReviewEvidenceIncomplete)
    );
    assert!(field(&incomplete, "suggestion").contains("Do not retry unchanged"));

    assert_eq!(
        permission_denial_reason(r#"{"error":{"type":"tool_review_held","reason":"auto_denied"}}"#),
        None
    );
    assert_eq!(
        permission_denial_reason(r#"{"error":{"type":"tool_permission_denied","reason":"review_caution"}}"#),
        None
    );
}

#[test]
fn a_refusal_can_be_read_back_out_of_the_body_it_was_written_into() {
    for reason in [
        DenialReason::UserDenied,
        DenialReason::AutoDenied,
        DenialReason::PolicyDenied,
        DenialReason::PermissionRequired,
    ] {
        let body = PermissionDenied::new(tool("run_command"), reason).to_json();
        assert_eq!(denial_reason(&body), Some(reason));
    }

    assert_eq!(denial_reason("not json"), None);
    assert_eq!(
        denial_reason(r#"{"error":{"type":"different","reason":"auto_denied"}}"#),
        None
    );
    assert_eq!(
        denial_reason(r#"{"error":{"type":"tool_permission_denied","reason":"invented"}}"#),
        None
    );
}

#[test]
fn a_failure_carries_its_details_in_the_types_they_were_given_in() {
    let body = ExecutionFailure::new(tool("run_command"), "Command exited with non-zero status")
        .with_detail(Detail::text("command", "printf hello"))
        .with_detail(Detail::integer("exit_code", 1))
        .with_detail(Detail::unsigned("output_bytes", u64::MAX))
        .with_detail(Detail::boolean("truncated", true))
        .suggesting("Inspect stderr and adjust the command.")
        .to_json();

    let details = error_of(&body).get("details").expect("details").clone();
    assert_eq!(details.get("command").and_then(Value::as_str), Some("printf hello"));
    assert_eq!(details.get("exit_code").and_then(Value::as_i64), Some(1));
    assert_eq!(details.get("output_bytes").and_then(Value::as_u64), Some(u64::MAX));
    assert_eq!(details.get("truncated").and_then(Value::as_bool), Some(true));
    assert_eq!(field(&body, "type"), EXECUTION_FAILED_TYPE);
    assert!(is_execution_failure(&body));
    assert!(is_failure(&body));
}

#[test]
fn a_failure_that_reports_nothing_reports_no_empty_details() {
    let body = ExecutionFailure::new(tool("read_file"), "no").to_json();

    assert_eq!(
        body,
        r#"{"error":{"type":"tool_execution_failed","tool_name":"read_file","message":"no"}}"#
    );
}

#[test]
fn a_secret_a_command_printed_does_not_reach_the_body_it_failed_in() {
    let body = ExecutionFailure::new(tool("run_command"), "failed: sk-0123456789abcdefghi\x6a")
        .with_detail(Detail::text("stderr", "bad AKIA0123456789ABCDE\x46"))
        .suggesting("retry without GITHUB_TOKEN=ghp_0123456789abcdefghij0123456789abcde\x66")
        .to_json();

    assert_eq!(field(&body, "message"), "failed: [redacted]");
    assert_eq!(
        error_of(&body)
            .get("details")
            .and_then(|details| details.get("stderr"))
            .and_then(Value::as_str),
        Some("bad [redacted]")
    );
    assert!(field(&body, "suggestion").contains("GITHUB_TOKEN=[redacted]"));
    assert!(!body.contains("AKIA0123456789ABCDE\x46"));
    assert!(!body.contains("ghp_"));
}

#[test]
fn a_tool_name_is_masked_wherever_a_body_carries_one() {
    let named = tool("Bearer sk-0123456789abcdefghi\x6a");
    let refused = PermissionDenied::new(named.clone(), DenialReason::UserDenied).to_json();
    let failed = ExecutionFailure::new(named, "failed").to_json();

    for body in [&refused, &failed] {
        assert_eq!(field(body, "tool_name"), "[redacted]");
        assert!(!body.contains("sk-0123456789abcdefghi\x6a"));
    }
}

#[test]
fn an_error_name_reaches_the_model_as_the_detail_that_names_it() {
    let body = ExecutionFailure::from_error_name(tool("read_file"), "FileNotFound").to_json();

    assert_eq!(field(&body, "type"), EXECUTION_FAILED_TYPE);
    assert_eq!(field(&body, "tool_name"), "read_file");
    assert_eq!(field(&body, "message"), "Tool execution failed");
    assert_eq!(
        error_of(&body)
            .get("details")
            .and_then(|details| details.get("error"))
            .and_then(Value::as_str),
        Some("FileNotFound")
    );
    assert_eq!(error_of(&body).get("suggestion"), None);
}

#[test]
fn a_form_that_timed_out_says_input_was_still_pending() {
    let body = ExecutionFailure::from_error_name(tool("mcp_server_tool"), MCP_INPUT_TIMED_OUT).to_json();

    assert!(field(&body, "message").contains("user input was pending"));
    assert!(field(&body, "suggestion").contains("form timed out with input pending"));
}

#[test]
fn an_authority_change_asks_for_a_retry_on_the_next_step() {
    let body = ExecutionFailure::from_error_name(tool("mcp_server_tool"), MCP_AUTHORITY_CHANGED).to_json();

    assert!(field(&body, "message").contains("authority changed before execution"));
    assert!(field(&body, "suggestion").contains("next model step"));
}

#[test]
fn an_operating_system_refusal_keeps_the_path_and_what_to_ask_for() {
    assert!(is_access_denied(&HostFailureError::PermissionDenied));
    assert!(!is_access_denied(&HostFailureError::NotFound));

    let body = ExecutionFailure::access_denied(
        tool("list_files"),
        Path::new("/tmp/blocked"),
        HostFailureError::PermissionDenied.name(),
    )
    .to_json();
    let details = error_of(&body).get("details").expect("details").clone();
    let suggestion = field(&body, "suggestion");

    assert_eq!(field(&body, "type"), EXECUTION_FAILED_TYPE);
    assert_eq!(field(&body, "tool_name"), "list_files");
    assert_eq!(details.get("path").and_then(Value::as_str), Some("/tmp/blocked"));
    assert_eq!(details.get("error").and_then(Value::as_str), Some("PermissionDenied"));
    assert!(suggestion.contains("Do not retry"));
    assert!(suggestion.contains("symlink"));
    assert!(suggestion.contains("trogonai-agent permissions"));
    assert!(suggestion.contains("correct OS filesystem permissions"));
    if cfg!(target_os = "macos") {
        assert!(suggestion.contains("If the path is in a protected folder"));
        assert!(suggestion.contains("Files and Folders"));
    }
    assert!(is_failure(&body));
}

#[test]
fn arguments_that_were_not_json_ask_for_the_schema_again() {
    let body = ExecutionFailure::malformed_arguments(tool("ask_user_question")).to_json();

    assert_eq!(field(&body, "tool_name"), "ask_user_question");
    assert!(field(&body, "message").contains("valid JSON"));
    assert!(field(&body, "suggestion").contains("tool schema"));
}

#[test]
fn a_diagnosed_malformed_body_locates_the_failure_without_quoting_the_source() {
    let raw = "{\"request\":{\"task\":\"TROGONAI_REJECTED_SOURCE_SENTINEL and more";
    let diagnostic = ArgumentDiagnostic::of(raw).expect("malformed");
    let body = ExecutionFailure::diagnosed_malformed_arguments(tool("subagent"), diagnostic).to_json();

    assert!(!body.contains("TROGONAI_REJECTED_SOURCE_SENTINEL"), "{body}");
    assert!(is_failure(&body));
    assert!(field(&body, "message").contains("ended before the JSON was complete"));
    assert!(field(&body, "message").contains("{}"));
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
    let details = &parsed["error"]["details"];
    assert_eq!(details["failure"], "truncated");
    assert_eq!(details["received_bytes"], raw.len());
    assert_eq!(details["error_offset"], raw.len());

    let syntax = ArgumentDiagnostic::of("{\"path\":\"a\",}").expect("malformed");
    let body = ExecutionFailure::diagnosed_malformed_arguments(tool("read_file"), syntax).to_json();
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["error"]["details"]["failure"], "syntax_error");
    assert_eq!(parsed["error"]["details"]["error_offset"], 12);
    assert!(field(&body, "suggestion").contains("error_offset"));

    let rejected = ArgumentDiagnostic::of("{\"a\":1,\"a\":2}").expect("malformed");
    let body = ExecutionFailure::diagnosed_malformed_arguments(tool("read_file"), rejected).to_json();
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["error"]["details"]["failure"], "rejected_value");
    assert!(parsed["error"]["details"].get("error_offset").is_none());
}

#[test]
fn an_undiagnosed_malformed_body_carries_no_details() {
    let body = ExecutionFailure::malformed_arguments(tool("ask_user_question")).to_json();
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert!(parsed["error"].get("details").is_none(), "{body}");
}

#[test]
fn arguments_that_are_not_an_object_say_the_call_did_not_run() {
    let body = ExecutionFailure::non_object_arguments(tool("ask_user_question")).to_json();

    assert!(field(&body, "message").contains("must be a JSON object"));
    assert!(field(&body, "message").contains("not executed"));
    assert!(field(&body, "suggestion").contains("JSON object"));
}

#[test]
fn a_hook_that_stopped_a_call_says_so_in_its_own_words() {
    let body = ExecutionFailure::blocked_before_use(tool("write_file"), "the repository is frozen").to_json();

    assert_eq!(field(&body, "message"), "the repository is frozen");
    assert!(field(&body, "suggestion").contains("Do not retry the same tool call unchanged"));
    assert!(is_failure(&body));
}

#[test]
fn a_lifecycle_check_that_could_not_decide_refuses() {
    let body = ExecutionFailure::failed_closed(tool("write_file")).to_json();

    assert!(field(&body, "message").contains("lifecycle check failed"));
    assert!(field(&body, "suggestion").contains("Do not retry unchanged"));
}

#[test]
fn a_failure_sentence_an_older_tool_wrote_is_still_a_failure() {
    assert_eq!(
        ToolOutputClassification::of("Tool read_file failed: file not found"),
        ToolOutputClassification::ActiveLegacyFailure
    );
    assert!(is_failure("Tool read_file failed: file not found"));
    assert_eq!(
        ToolOutputClassification::of(
            r#"{"error":{"type":"tool_execution_failed","tool_name":"read_file","message":"failed"}}"#
        ),
        ToolOutputClassification::StructuredExecutionFailure
    );
}

#[test]
fn a_tool_saying_it_could_not_answered_rather_than_failed() {
    let sentences = [
        "Unsupported tool: legacy_tool",
        "read_file failed: missing.txt",
        "edit_file failed: old_string not found",
        "open_url not supported on this OS",
        "failed to open https://example.test",
    ];

    for sentence in sentences {
        assert_eq!(
            ToolOutputClassification::of(sentence),
            ToolOutputClassification::AdapterSemanticFailure,
            "{sentence}"
        );
        assert!(!is_failure(sentence), "{sentence}");
    }
}

#[test]
fn nothing_that_is_not_a_failure_is_read_as_one() {
    let outputs = [
        "",
        "{",
        "[]",
        "null",
        r#"{"error":"tool_execution_failed"}"#,
        r#"{"error":{"type":"tool_permission_denied"}}"#,
        r#"{"error":{"type":42}}"#,
        "Tool read_file failed",
        "Tooling read_file failed:",
        "prefix read_file failed: missing.txt",
        "Browser not reachable (snapshot): NoTargetsFound",
        "delete_file failed: path not found: missing.txt",
        "rename_file failed: source.txt",
        "copy_file failed: source.txt",
        "create_folder failed: target exists",
        "file_info failed: not found: missing.txt",
        "open_file not supported on this OS",
        "Navigated to https://example.test",
    ];

    for output in outputs {
        assert_eq!(
            ToolOutputClassification::of(output),
            ToolOutputClassification::NonFailure,
            "{output}"
        );
        assert!(!is_execution_failure(output), "{output}");
        assert!(!is_failure(output), "{output}");
    }
}

#[test]
fn a_refusal_is_not_counted_as_a_call_that_ran_and_failed() {
    let body = PermissionDenied::new(tool("run_command"), DenialReason::UserDenied).to_json();

    assert!(is_permission_denied(&body));
    assert!(!is_execution_failure(&body));
    assert!(!is_failure(&body));
}

#[test]
fn a_correction_names_the_action_and_every_field_that_was_wrong() {
    let correction = FieldCorrection {
        action: "write".to_owned(),
        invalid_fields: vec!["rows".to_owned(), "cols".to_owned()],
        missing_fields: vec!["input".to_owned()],
        allowed_fields: vec!["input".to_owned(), "session_id".to_owned()],
        conflicts: vec![FieldConflict::new("input", "keys")],
    };

    let body = correction.to_json();
    assert_eq!(
        body,
        concat!(
            r#"{"error":{"code":"invalid_action_fields","action":"write","#,
            r#""invalid_fields":["rows","cols"],"missing_fields":["input"],"#,
            r#""allowed_fields":["input","session_id"],"conflicts":[["input","keys"]]"#,
            "}}",
        )
    );
    assert_eq!(
        FieldCorrection::inspect(&body).map(FieldCorrectionView::invalid_field_count),
        Some(2)
    );
}

#[test]
fn a_body_that_is_not_a_correction_reads_back_as_none() {
    let outputs = [
        "not json",
        "[]",
        r#"{"error":{"code":"other","action":"write","invalid_fields":[]}}"#,
        r#"{"error":{"code":"invalid_action_fields","invalid_fields":[]}}"#,
        r#"{"error":{"code":"invalid_action_fields","action":42,"invalid_fields":[]}}"#,
        r#"{"error":{"code":"invalid_action_fields","action":"write","invalid_fields":{}}}"#,
        &PermissionDenied::new(tool("terminal"), DenialReason::UserDenied).to_json(),
    ];

    for output in outputs {
        assert_eq!(FieldCorrection::inspect(output), None, "{output}");
    }
}

#[test]
fn a_legacy_shell_correction_counts_only_unexecuted_string_problems() {
    let correction =
        r#"{"error":{"code":"invalid_shell_request","executed":false,"problems":["bad action","unknown field"]}}"#;
    assert_eq!(
        FieldCorrection::inspect(correction).map(FieldCorrectionView::invalid_field_count),
        Some(2)
    );

    for output in [
        r#"{"error":{"code":"invalid_shell_request","executed":true,"problems":["bad"]}}"#,
        r#"{"error":{"code":"invalid_shell_request","executed":false,"problems":[]}}"#,
        r#"{"error":{"code":"invalid_shell_request","executed":false,"problems":[1]}}"#,
    ] {
        assert_eq!(FieldCorrection::inspect(output), None);
    }
}

#[test]
fn a_refusal_by_a_rule_names_the_rule_and_what_its_author_said_to_do_instead() {
    let rule = DenyingRule::new("bash", "git push *", Some("Open a pull request instead."));
    let body = PermissionDenied::new(tool("run_command"), DenialReason::PolicyDenied)
        .with_rule(Some(rule))
        .to_json();

    assert_eq!(field(&body, "rule"), "bash: git push *");
    assert_eq!(field(&body, "fix"), "Open a pull request instead.");
    assert!(field(&body, "suggestion").contains("do what the rule's fix says instead"));
    assert!(is_permission_denied(&body));
    assert_eq!(denial_reason(&body), Some(DenialReason::PolicyDenied));
}

#[test]
fn a_rule_without_a_fix_is_named_and_keeps_the_general_advice() {
    let body = PermissionDenied::new(tool("run_command"), DenialReason::PolicyDenied)
        .with_rule(Some(DenyingRule::new("bash", "rm *", None)))
        .to_json();

    assert_eq!(field(&body, "rule"), "bash: rm *");
    assert!(error_of(&body).get("fix").is_none());
    assert_eq!(
        field(&body, "suggestion"),
        PermissionDenied::new(tool("run_command"), DenialReason::PolicyDenied).suggestion()
    );
}

#[test]
fn a_secret_written_into_a_rule_does_not_reach_the_model() {
    let token = "ghp_0123456789abcdefghijklmnopqrstuvwxyzAB";
    let body = PermissionDenied::new(tool("run_command"), DenialReason::PolicyDenied)
        .with_rule(Some(DenyingRule::new(
            "bash",
            &format!("curl -H {token} *"),
            Some(&format!("use {token}")),
        )))
        .to_json();

    assert!(!body.contains(token), "{body}");
}

#[test]
fn a_rule_that_keeps_refusing_says_so_in_a_body_that_is_still_a_refusal() {
    let refused = |count| {
        PermissionDenied::new(tool("run_command"), DenialReason::PolicyDenied)
            .with_rule(Some(DenyingRule::new(
                "bash",
                "git push *",
                Some("Open a pull request instead."),
            )))
            .with_refusals_this_turn(count)
            .to_json()
    };

    let first = refused(1);
    let repeated = refused(3);

    assert!(error_of(&first).get("refused_this_turn").is_none());
    assert_eq!(error_of(&repeated).get("refused_this_turn"), Some(&Value::from(3)));
    assert!(field(&repeated, "suggestion").contains("Stop trying variations"));
    assert_eq!(field(&repeated, "fix"), "Open a pull request instead.");
    assert!(is_permission_denied(&repeated));
}

#[test]
fn a_count_without_a_rule_to_count_against_is_not_shown() {
    let body = PermissionDenied::new(tool("run_command"), DenialReason::UserDenied)
        .with_refusals_this_turn(4)
        .to_json();

    assert!(error_of(&body).get("refused_this_turn").is_none());
}

#[test]
fn a_refusal_followed_by_a_runtime_note_is_still_a_refusal() {
    let body = PermissionDenied::new(tool("run_command"), DenialReason::UserDenied).to_json();
    let noted = format!("{body}\n\n<context-note kind=\"runtime-guidance\">Steps left: 1 of 8.</context-note>");

    assert!(is_permission_denied(&noted));
    assert!(!is_permission_denied("Steps left: 1 of 8."));
}
