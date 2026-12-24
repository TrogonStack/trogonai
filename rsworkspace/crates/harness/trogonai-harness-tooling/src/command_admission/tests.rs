use trogonai_harness_contracts::{CommandEnvironment, DenialReason, ShellProfile};
use trogonai_harness_permissions::command_effect::{ApprovalReason, TargetOs};

use super::{
    AdmissionFingerprint, CommandContext, DefaultApproval, HumanApprovalProvenance, PermissionOutcome,
    ToolExecutionAuthority, default_for_run_command,
};

fn context(command: &str) -> CommandContext {
    CommandContext::new(command, "/workspace", false, TargetOs::MacOs)
}

#[test]
fn normalized_default_emits_direct_only_only_for_a_direct_plan() {
    let direct = context("pwd");
    match default_for_run_command(&direct) {
        DefaultApproval::DirectOnly(fingerprint) => assert!(fingerprint.matches(&direct)),
        DefaultApproval::ApprovalRequired(reason) => {
            panic!("a read-only command needs no approval, got {reason:?}")
        }
    }

    assert_eq!(
        default_for_run_command(&context("touch created.txt")),
        DefaultApproval::ApprovalRequired(ApprovalReason::FilesystemWrite)
    );
}

#[test]
fn explicit_user_environment_always_requires_shell_authority() {
    let user = context("pwd").with_environment(CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"));

    assert_eq!(
        default_for_run_command(&user),
        DefaultApproval::ApprovalRequired(ApprovalReason::DynamicShell)
    );
}

#[test]
fn a_fingerprint_only_matches_the_request_it_was_taken_from() {
    let decided = context("pwd");
    let fingerprint = AdmissionFingerprint::new(&decided);

    assert!(fingerprint.matches(&decided));
    assert!(!fingerprint.matches(&context("pwd -P")));
    assert!(!fingerprint.matches(&CommandContext::new("pwd", "/elsewhere", false, TargetOs::MacOs,)));
    assert!(!fingerprint.matches(&decided.clone().with_environment(CommandEnvironment::WorkspaceClean)));
    assert_eq!(fingerprint, AdmissionFingerprint::new(&decided));
}

#[test]
fn an_unfinished_outcome_refuses() {
    let outcome = PermissionOutcome::tool_failure("the tool could not say what it would do");

    assert!(outcome.is_denied());
    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
    assert!(outcome.execution_authority().is_none());
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::None);
}

#[test]
fn an_admitted_outcome_carries_what_it_may_do() {
    let outcome = PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary);

    assert!(!outcome.is_denied());
    assert!(outcome.denial_reason().is_none());
    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
    assert!(outcome.feedback().is_none());
    assert!(outcome.auto_review().is_none());
}

mod mutation_approver_tests;
