use super::*;
use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::{Message, ToolCall};
use trogonai_harness_types::id::ToolCallId;

use crate::classification::{
    CommandAction, FileMutationAction, Preimage, ProvenBindings, ReviewOrigin, ReviewTurnContext, ShellInputAction,
    ShellInputReceiver, ToolAction,
};
use crate::command_effect::TargetOs;
use crate::target::{CallTarget, CallTargets, TargetRole};

struct Turn {
    model: trogonai_harness_types::ModelId,
    pending: Message,
    target: ToolCallId,
}

fn turn() -> Turn {
    Turn {
        model: trogonai_harness_types::ModelId::new("openai/gpt-test").expect("a non-empty model id"),
        pending: Message::assistant(
            None,
            vec![ToolCall::local(
                ToolCallId::new("approval").expect("a non-empty call id"),
                ToolName::new("write_file").expect("a non-empty tool name"),
                "{}".to_owned(),
            )],
        ),
        target: ToolCallId::new("approval").expect("a non-empty call id"),
    }
}

fn request<'a>(turn: &'a Turn, targets: &'a CallTargets, action: Action<'a>) -> ReviewRequest<'a> {
    ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &turn.model,
            pending_assistant: &turn.pending,
            target_call_id: &turn.target,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: "Do the thing.",
            calls: crate::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets,
        action,
    }
}

fn one_target(path: &str) -> CallTargets {
    CallTargets::one(TargetRole::Target, CallTarget::new(path))
}

fn command(command: &str) -> CommandAction<'_> {
    CommandAction {
        command,
        resolved_cwd: "/tmp/workspace",
        background: false,
        target_os: TargetOs::MacOs,
    }
}

#[test]
fn a_command_packet_names_the_action_and_everything_it_runs_with() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let evidence = serialize_evidence(&request(&turn, &targets, Action::Command(command("git status"))));

    assert!(evidence.action_complete);
    assert!(!evidence.text.contains("workspace:"));
    assert!(!evidence.text.contains("phase:"));
    assert!(!evidence.text.contains("escalation_reason:"));
    assert!(evidence.text.contains("target[target]: /tmp/workspace\n"));
    assert!(evidence.text.contains("action: command\n"));
    assert!(evidence.text.contains("command: git status\n"));
    assert!(evidence.text.contains("background: false\n"));
    assert!(evidence.text.contains("target_os: macos\n"));
    assert!(evidence.text.ends_with("action_evidence_incomplete: false\n"));
}

#[test]
fn shell_input_requires_receiver_evidence_and_bounds_untrusted_screen_text() {
    let turn = turn();
    let targets = one_target("shell-owned");
    let arguments_json = r#"{"session_id":"shell-owned","chars":"rust-key-01\n"}"#;
    let missing = serialize_evidence(&request(
        &turn,
        &targets,
        Action::ShellInput(ShellInputAction {
            arguments_json,
            receiver: None,
        }),
    ));

    assert!(!missing.action_complete);
    assert!(missing.text.contains("action: shell_input\ntool: shell\n"));
    assert!(missing.text.contains("receiver: [evidence unavailable]\n"));

    let screen = format!("UNTRUSTED_PROMPT_BEGIN\x1b[31m{}UNTRUSTED_PROMPT_END", "x".repeat(4096));
    let present = serialize_evidence(&request(
        &turn,
        &targets,
        Action::ShellInput(ShellInputAction {
            arguments_json,
            receiver: Some(ShellInputReceiver {
                session_id: "shell-owned",
                launch_command: "python3 key-collector.py",
                cwd: "/tmp/fixture",
                screen: &screen,
            }),
        }),
    ));

    assert!(present.action_complete);
    assert!(present.text.contains("rust-key-01"));
    assert!(present.text.contains("receiver_session_id: shell-owned"));
    assert!(
        present
            .text
            .contains("receiver_launch_command: python3 key-collector.py")
    );
    assert!(present.text.contains("receiver_cwd: /tmp/fixture"));
    assert!(present.text.contains("receiver_screen_untrusted:"));
    assert!(present.text.contains("UNTRUSTED_PROMPT_BEGIN"));
    assert!(present.text.contains("UNTRUSTED_PROMPT_END"));
    assert!(present.text.contains("receiver_screen_omitted: true"));
    assert!(!present.text.contains('\x1b'));
    assert!(present.text.len() < 3072);
}

#[test]
fn a_masked_secret_is_a_packet_the_reviewer_did_not_fully_see() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let evidence = serialize_evidence(&request(
        &turn,
        &targets,
        Action::Command(command("curl -H 'Authorization: Bearer \x73k-abcdefghijklmnop'")),
    ));

    assert!(!evidence.action_complete);
    assert!(evidence.text.contains("[redacted]"));
    assert!(!evidence.text.contains("abcdefghijklmnop"));
    assert!(evidence.text.ends_with("action_evidence_incomplete: true\n"));
}

#[test]
fn a_field_the_terminal_would_obey_is_escaped_before_it_is_written() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let evidence = serialize_evidence(&request(
        &turn,
        &targets,
        Action::Command(command("printf '\x1b]8;;http://evil\x1b\\'")),
    ));

    assert!(!evidence.text.contains('\x1b'));
}

#[test]
fn a_field_too_long_to_carry_keeps_both_ends_and_says_so() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let long = format!("head{}tail", "x".repeat(MAX_ACTION_FIELD_BYTES));
    let evidence = serialize_evidence(&request(&turn, &targets, Action::Command(command(&long))));

    assert!(!evidence.action_complete);
    assert!(evidence.text.contains("command: head"));
    assert!(evidence.text.contains(OMITTED_MARKER));
    assert!(evidence.text.contains("tail\n"));
}

#[test]
fn a_mutation_packet_carries_the_diff_the_reviewer_has_to_read() {
    let turn = turn();
    let targets = one_target("/tmp/workspace/local.txt");
    let review = FileReview::new(b"", b"new\n").expect("a small review");
    let tool_name = ToolName::new("write_file").expect("a non-empty tool name");
    let evidence = serialize_evidence(&request(
        &turn,
        &targets,
        Action::FileMutation(FileMutationAction {
            tool_name: &tool_name,
            display_path: "/tmp/workspace/local.txt",
            preimage: Preimage::Absent,
            review: &review,
        }),
    ));

    assert!(evidence.text.contains("action: prepared_file_mutation\n"));
    assert!(evidence.text.contains("preimage: absent\n"));
    assert!(evidence.text.contains("additions: 1\n"));
    assert!(evidence.text.contains("deletions: 0\n"));
    assert!(evidence.text.contains("review[addition]: new\n"));
    assert!(!evidence.text.contains("external_file_mutation"));
}

#[test]
fn a_diff_larger_than_its_share_of_the_packet_says_what_it_left_out() {
    let turn = turn();
    let targets = one_target("/tmp/workspace/big.txt");
    let mut new_text = String::new();
    for line in 0..4000 {
        new_text.push_str(&format!("line {line} {}\n", "y".repeat(64)));
    }
    let review = FileReview::new(b"", new_text.as_bytes()).expect("a large review");
    let tool_name = ToolName::new("write_file").expect("a non-empty tool name");
    let evidence = serialize_evidence(&request(
        &turn,
        &targets,
        Action::FileMutation(FileMutationAction {
            tool_name: &tool_name,
            display_path: "/tmp/workspace/big.txt",
            preimage: Preimage::Absent,
            review: &review,
        }),
    ));

    assert!(!evidence.action_complete);
    assert!(evidence.text.contains("review_omitted_rows: "));
    assert!(evidence.text.ends_with("action_evidence_incomplete: true\n"));
}

#[test]
fn a_tool_owed_a_schema_and_missing_one_says_the_evidence_is_gone() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let tool_name = ToolName::new("write_file").expect("a non-empty tool name");
    let evidence = serialize_evidence(&request(
        &turn,
        &targets,
        Action::Tool(ToolAction {
            tool_name: &tool_name,
            arguments_json: r#"{"path":"a.txt"}"#,
            schema: ToolSchema::Unavailable,
        }),
    ));

    assert!(!evidence.action_complete);
    assert!(evidence.text.contains("schema_json: [evidence unavailable]\n"));
}

#[test]
fn a_tool_not_owed_a_schema_says_nothing_about_one() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let tool_name = ToolName::new("write_file").expect("a non-empty tool name");
    let evidence = serialize_evidence(&request(
        &turn,
        &targets,
        Action::Tool(ToolAction {
            tool_name: &tool_name,
            arguments_json: "{}",
            schema: ToolSchema::NotNeeded,
        }),
    ));

    assert!(evidence.action_complete);
    assert!(!evidence.text.contains("schema_json"));
}

#[test]
fn prior_tool_result_evidence_is_byte_bounded_unmasked_and_terminal_safe() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let first_content = format!("FIRST_RESULT {}", "a".repeat(2000));
    let last_content = format!("LAST_RESULT API_KEY=super-secret{}\u{001b}[31m{}", "", "z".repeat(2000));
    let entries = vec![
        PriorToolResultEntry {
            tool_call_id: "first",
            tool_name: "read_file",
            content: &first_content,
        },
        PriorToolResultEntry {
            tool_call_id: "last",
            tool_name: "read_file",
            content: &last_content,
        },
    ];
    let evidence = serialize_evidence(&ReviewRequest {
        review_turn: request(&turn, &targets, Action::Command(command("git status"))).review_turn,
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults {
            entries,
            older_entries_omitted: false,
        },
        targets: &targets,
        action: Action::Command(command("git status")),
    });

    assert!(evidence.text.len() <= MAX_PRIOR_TOOL_RESULT_EVIDENCE_BYTES + 256);
    assert!(evidence.text.contains("LAST_RESULT"));
    assert!(evidence.text.contains("API_KEY=super-secret"));
    assert!(!evidence.text.contains("[redacted]"));
    assert!(!evidence.text.contains('\x1b'));
    assert!(evidence.text.contains("prior_tool_result_evidence_incomplete: true"));
}

#[test]
fn every_target_the_call_names_reaches_the_packet() {
    let turn = turn();
    let targets = CallTargets::of(
        crate::target::RoleTarget::new(TargetRole::Source, CallTarget::new("/tmp/a.txt")),
        vec![crate::target::RoleTarget::new(
            TargetRole::Destination,
            CallTarget::new("/tmp/b.txt"),
        )],
    );
    let evidence = serialize_evidence(&request(&turn, &targets, Action::Command(command("mv a.txt b.txt"))));

    assert!(evidence.text.contains("target[source]: /tmp/a.txt\n"));
    assert!(evidence.text.contains("target[destination]: /tmp/b.txt\n"));
}

#[test]
fn a_command_packet_names_every_program_the_repository_makes_git_run() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let mut review = request(&turn, &targets, Action::Command(command("git fetch origin")));
    review.proven_bindings.repository_git_programs = vec![
        "remote.origin.uploadpack = ./up.sh".to_owned(),
        "hook reference-transaction".to_owned(),
    ];
    let evidence = serialize_evidence(&review);

    assert!(evidence.action_complete);
    assert!(
        evidence
            .text
            .contains("repository_git_program: remote.origin.uploadpack = ./up.sh\n")
    );
    assert!(
        evidence
            .text
            .contains("repository_git_program: hook reference-transaction\n")
    );
}

#[test]
fn a_partial_list_of_repository_programs_leaves_the_packet_incomplete() {
    let turn = turn();
    let targets = one_target("/tmp/workspace");
    let mut review = request(&turn, &targets, Action::Command(command("git fetch origin")));
    review.proven_bindings.repository_git_programs = vec!["hook reference-transaction".to_owned()];
    review.proven_bindings.repository_git_programs_incomplete = true;

    assert!(!serialize_evidence(&review).action_complete);
}
