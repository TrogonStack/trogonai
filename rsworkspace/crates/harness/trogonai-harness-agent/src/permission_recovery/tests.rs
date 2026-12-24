use super::*;
use trogonai_harness_types::PersistedToolStatus;
use trogonai_harness_types::execution::{FileEvidence, FileEvidenceAction, ToolExecutionStep};
use trogonai_harness_types::persisted_result::PersistedToolResult;
use trogonai_harness_types::{ToolCallId, ToolName};

const DENIED: &str = r#"{"error":{"type":"tool_permission_denied","reason":"auto_denied"}}"#;

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a call id"),
        ToolName::new("run_command").expect("a tool name"),
        "{}".to_owned(),
    )
}

fn result(id: &str, content: &str, status: ToolStatus) -> Message {
    Message::tool_result(
        ToolCallId::new(id).expect("a call id"),
        ToolName::new("run_command").expect("a tool name"),
        content,
        status,
    )
}

fn denied_round(id: &str) -> Vec<Message> {
    vec![
        Message::assistant(None, vec![call(id)]),
        result(id, DENIED, ToolStatus::Error),
    ]
}

#[test]
fn counts_completed_rounds_and_starts_over_after_a_success() {
    let mut messages: Vec<Message> = Vec::new();
    for id in ["one", "two", "three"] {
        messages.extend(denied_round(id));
    }
    messages.push(Message::assistant(None, vec![call("current")]));
    assert!(automatic_recovery_exhausted(&messages));

    let mut reset: Vec<Message> = messages[..6].to_vec();
    reset.push(Message::assistant(None, vec![call("safe")]));
    reset.push(result("safe", "ok", ToolStatus::Success));
    reset.extend(denied_round("blocked"));
    assert!(
        !automatic_recovery_exhausted(&reset),
        "a round that got something done clears the tally"
    );
}

#[test]
fn parallel_denials_in_one_round_count_once() {
    let calls = vec![call("one"), call("two")];
    let messages = vec![
        Message::assistant(None, calls.clone()),
        result("one", DENIED, ToolStatus::Error),
        result("two", DENIED, ToolStatus::Error),
        Message::assistant(None, calls),
    ];
    assert!(!automatic_recovery_exhausted(&messages));
}

#[test]
fn a_mixed_round_is_blocked_whichever_result_lands_first() {
    let calls = vec![call("safe"), call("blocked")];
    let success = result("safe", "ok", ToolStatus::Success);
    let denial = result("blocked", DENIED, ToolStatus::Error);

    let mut success_first: Vec<Message> = Vec::new();
    let mut denial_first: Vec<Message> = Vec::new();
    for _ in 0..3 {
        success_first.push(Message::assistant(None, calls.clone()));
        success_first.push(success.clone());
        success_first.push(denial.clone());
        denial_first.push(Message::assistant(None, calls.clone()));
        denial_first.push(denial.clone());
        denial_first.push(success.clone());
    }
    success_first.push(Message::assistant(None, vec![call("current")]));
    denial_first.push(Message::assistant(None, vec![call("current")]));

    assert!(automatic_recovery_exhausted(&success_first));
    assert!(automatic_recovery_exhausted(&denial_first));
}

#[test]
fn an_unanswered_round_is_the_turn_in_progress_not_a_refusal() {
    let mut messages: Vec<Message> = Vec::new();
    for id in ["one", "two"] {
        messages.extend(denied_round(id));
    }
    messages.push(Message::assistant(None, vec![call("three")]));
    assert!(
        !automatic_recovery_exhausted(&messages),
        "the third round has no result yet"
    );
}

#[test]
fn the_plan_respects_the_ordinary_step_budget() {
    let mut messages: Vec<Message> = Vec::new();
    for id in ["one", "two", "three"] {
        messages.extend(denied_round(id));
    }

    assert_eq!(
        permission_recovery_plan(&messages, MaxAgentSteps::from_count(0), 3),
        PermissionRecoveryPlan::FinalModelResponse
    );
    assert_eq!(
        permission_recovery_plan(&messages, MaxAgentSteps::from_count(4), 3),
        PermissionRecoveryPlan::FinalModelResponse
    );
    assert_eq!(
        permission_recovery_plan(&messages, MaxAgentSteps::from_count(3), 3),
        PermissionRecoveryPlan::LocalFallback
    );
}

#[test]
fn a_turn_that_merely_ran_long_says_the_step_limit_stopped_it() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(3));
    let ending = exhausted_turn(&denied_round("one"), &budget, 3);

    assert_eq!(ending.notice, budget.notice);
    assert_eq!(ending.trace_outcome, PromptOutcome::StepLimit);
}

#[test]
fn a_turn_that_ran_out_while_recovering_says_the_blocked_action_did_not_run() {
    let mut messages: Vec<Message> = Vec::new();
    for id in ["one", "two", "three"] {
        messages.extend(denied_round(id));
    }
    let budget = StepBudget::of(MaxAgentSteps::from_count(3));

    let ending = exhausted_turn(&messages, &budget, 3);

    assert_eq!(ending.notice, PERMISSION_RECOVERY_FALLBACK);
    assert_eq!(ending.trace_outcome, PromptOutcome::PermissionRecoveryFallback);
}

#[test]
fn a_recovering_turn_with_a_step_left_is_still_the_step_limits_to_announce() {
    let mut messages: Vec<Message> = Vec::new();
    for id in ["one", "two", "three"] {
        messages.extend(denied_round(id));
    }
    let budget = StepBudget::of(MaxAgentSteps::from_count(9));

    let ending = exhausted_turn(&messages, &budget, 3);

    assert_eq!(
        ending.notice, budget.notice,
        "a turn with a step left answers with it rather than for itself"
    );
}

#[test]
fn a_turn_that_has_not_looped_keeps_its_tools() {
    assert_eq!(
        permission_recovery_plan(&denied_round("one"), MaxAgentSteps::from_count(0), 0),
        PermissionRecoveryPlan::ContinueWithTools
    );
}

#[test]
fn only_the_persons_own_words_reach_the_execution_context() {
    let root = RootUserContext::from_history("ship it", &[]).expect("a context from one prompt");
    let within = vec![
        Message::permission_feedback("only under tmp"),
        Message::assistant(Some("I will be careful".to_owned()), Vec::new()),
        Message::permission_feedback(""),
    ];
    let pending = vec![Message::user("and hurry")];

    let built = build_tool_execution_root_user_context(&root, &within, &pending).expect("a context with feedback");
    assert!(built.as_str().contains("only under tmp"));
    assert!(
        !built.as_str().contains("I will be careful"),
        "a model's account of the call is not evidence about the call"
    );
    assert!(!built.as_str().contains("and hurry"));
}

fn evidence(path: &str, action: FileEvidenceAction) -> FileEvidence {
    FileEvidence::new(
        path,
        ToolCallId::new("c").unwrap(),
        ToolName::new("edit_file").unwrap(),
        action,
    )
}

fn recording(files: Vec<FileEvidence>) -> ExecutionMemory {
    ExecutionMemory {
        files,
        ..ExecutionMemory::default()
    }
}

/// A round of one call to `tool` that ended as `status`.
fn called(id: &str, tool: &str, arguments: &str, status: PersistedToolStatus) -> ToolExecutionStep {
    let id = ToolCallId::new(id).unwrap();
    let name = ToolName::new(tool).unwrap();
    ToolExecutionStep::new(
        vec![ToolCall::local(id.clone(), name.clone(), arguments.into())],
        vec![PersistedToolResult::new(id, name, status, "")],
    )
}

#[test]
fn a_report_due_notice_names_each_file_the_turn_changed_once() {
    let mut failed = evidence("calq/broken.py", FileEvidenceAction::Edit);
    failed.status = PersistedToolStatus::Failure;
    let mut execution = recording(vec![
        evidence("calq/parser.py", FileEvidenceAction::Write),
        evidence("SPEC.md", FileEvidenceAction::Read),
        evidence("calq/parser.py", FileEvidenceAction::Edit),
        failed,
    ]);
    execution.tool_steps = vec![
        called(
            "r",
            "rename_file",
            r#"{"old_path":"calq/old.py","new_path":"calq/lexer.py"}"#,
            PersistedToolStatus::Success,
        ),
        called(
            "d",
            "delete_file",
            r#"{"path":"calq/tmp.py"}"#,
            PersistedToolStatus::Success,
        ),
        called(
            "c",
            "copy_file",
            r#"{"source":"calq/template.py","destination":"calq/runtime.py"}"#,
            PersistedToolStatus::Success,
        ),
        called(
            "x",
            "delete_file",
            r#"{"path":"calq/kept.py"}"#,
            PersistedToolStatus::Denied,
        ),
    ];

    assert_eq!(
        report_due_notice(&execution),
        format!(
            "{} Files it changed: calq/parser.py, calq/old.py, calq/lexer.py, calq/tmp.py, calq/runtime.py.",
            crate::constants::REPORT_DUE_FALLBACK
        ),
        "a copy's source and a refused delete changed nothing"
    );
}

#[test]
fn a_report_due_notice_with_no_changes_is_the_plain_fallback() {
    let execution = recording(vec![evidence("SPEC.md", FileEvidenceAction::Read)]);

    assert_eq!(report_due_notice(&execution), crate::constants::REPORT_DUE_FALLBACK);
}

#[test]
fn a_report_due_notice_counts_the_files_past_its_limit() {
    let execution = recording(
        (0..crate::constants::MAX_NAMED_CHANGED_FILES + 3)
            .map(|n| evidence(&format!("f{n}.py"), FileEvidenceAction::Write))
            .collect(),
    );

    let notice = report_due_notice(&execution);

    assert!(notice.ends_with(", and 3 more."), "{notice}");
    assert!(!notice.contains(&format!("f{}.py", crate::constants::MAX_NAMED_CHANGED_FILES)));
}
