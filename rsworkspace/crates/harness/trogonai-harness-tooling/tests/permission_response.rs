#![allow(clippy::expect_used, clippy::panic)]

//! What a call becomes once a person has answered about it.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    CapturedCommandHost, DenialReason, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_tooling::command_admission::{
    CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome, ShellAuthorizationSource,
    ToolExecutionAuthority,
};
use trogonai_harness_tooling::{CommandHost, Registry, outcome_for_response};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that either spends command authority or does not.
struct Declared {
    spec: ToolSpec,
    commands: bool,
}

#[async_trait(?Send)]
impl Tool for Declared {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.commands
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }
}

fn declared(name: &str, commands: bool) -> Arc<dyn Tool> {
    Arc::new(Declared {
        spec: ToolSpec {
            name: ToolName::new(name).expect("a static tool name"),
            description: String::new(),
            input_schema: serde_json::json!({}),
            risk: ToolRisk::ReadOnly,
            permission_target: if commands {
                PermissionTarget::CommandCwd
            } else {
                PermissionTarget::ToolName
            },
            permission_category: None,
        },
        commands,
    })
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(declared("run_command", true))
        .expect("a distinct name");
    registry
        .register(declared("list_models", false))
        .expect("a distinct name");
    registry
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new().with_directory("/w")
}

/// Answers about one call, as though a person had just said so.
fn answered(
    tool: &str,
    arguments: &serde_json::Value,
    response: PromptResponse,
    source: ShellAuthorizationSource,
) -> PermissionOutcome<'static> {
    let registry = registry();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    block_on(outcome_for_response(
        &registry,
        &ToolName::new(tool).expect("a static tool name"),
        arguments,
        &host,
        response,
        source,
    ))
}

fn ran(command: &str) -> serde_json::Value {
    serde_json::json!({ "command": command })
}

fn shell_source(outcome: &PermissionOutcome<'_>) -> ShellAuthorizationSource {
    let Some(ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, .. })) =
        outcome.execution_authority()
    else {
        panic!("a command a person allowed runs through a shell")
    };
    *source
}

#[test]
fn an_answer_given_for_this_once_carries_the_command_on_that_authority() {
    let outcome = answered(
        "run_command",
        &ran("cargo test"),
        PromptResponse::new(PromptAnswer::Once, None),
        ShellAuthorizationSource::InteractiveOnce,
    );

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::InteractiveOnce);
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
    assert_eq!(outcome.feedback(), None);
}

#[test]
fn an_answer_meant_to_be_remembered_says_so() {
    let outcome = answered(
        "run_command",
        &ran("cargo test"),
        PromptResponse::new(PromptAnswer::Always, None),
        ShellAuthorizationSource::InteractiveAlways,
    );

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::InteractiveAlways);
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
}

#[test]
fn a_refusal_a_person_gave_is_named_as_theirs() {
    let outcome = answered(
        "run_command",
        &ran("cargo test"),
        PromptResponse::new(PromptAnswer::Deny, None),
        ShellAuthorizationSource::InteractiveOnce,
    );

    assert_eq!(outcome.denial_reason(), Some(DenialReason::UserDenied));
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::None);
}

#[test]
fn a_call_that_runs_nothing_is_authorized_only_as_itself() {
    let outcome = answered(
        "list_models",
        &serde_json::json!({}),
        PromptResponse::new(PromptAnswer::Once, None),
        ShellAuthorizationSource::InteractiveOnce,
    );

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
}

#[test]
fn a_note_typed_alongside_an_answer_travels_with_it() {
    let outcome = answered(
        "run_command",
        &ran("cargo test"),
        PromptResponse::new(PromptAnswer::Once, Some("only the unit tests".to_owned())),
        ShellAuthorizationSource::InteractiveOnce,
    );

    assert_eq!(outcome.feedback(), Some("only the unit tests"));
}

#[test]
fn a_note_typed_alongside_a_refusal_travels_too() {
    let outcome = answered(
        "run_command",
        &ran("rm -rf /"),
        PromptResponse::new(PromptAnswer::Deny, Some("never that one".to_owned())),
        ShellAuthorizationSource::InteractiveOnce,
    );

    assert_eq!(outcome.denial_reason(), Some(DenialReason::UserDenied));
    assert_eq!(outcome.feedback(), Some("never that one"));
}

#[test]
fn an_empty_note_is_no_note() {
    let outcome = answered(
        "run_command",
        &ran("cargo test"),
        PromptResponse::new(PromptAnswer::Once, Some(String::new())),
        ShellAuthorizationSource::InteractiveOnce,
    );

    assert_eq!(outcome.feedback(), None);
}
