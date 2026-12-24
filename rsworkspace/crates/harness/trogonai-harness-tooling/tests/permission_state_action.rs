#![allow(clippy::expect_used)]

//! What one call would be remembered as, once somebody confirms an answer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    CallPresentation, CapturedCommandHost, FileMutationTool, LabelArgKind, PermissionAction, PermissionMode,
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_permissions::{RuleKind, session_state::RuleKey};
use trogonai_harness_tooling::{
    CallJudgement, CommandHost, MutationSubject, NoDynamicTools, PermissionStateAction, PermissionStateError, Registry,
    prepare_permission_state_action,
};
use trogonai_harness_types::{SessionId, ToolActivityKind, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what keying a call asks it.
struct Declared {
    spec: ToolSpec,
    presentation: CallPresentation,
    runs_commands: bool,
    writes_files: bool,
}

impl Declared {
    fn new(name: &str, permission_target: PermissionTarget) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::ReadOnly,
                permission_target,
                permission_category: None,
            },
            presentation: CallPresentation::new(ToolActivityKind::Read),
            runs_commands: false,
            writes_files: false,
        }
    }

    fn running_commands(mut self) -> Self {
        self.runs_commands = true;
        self
    }

    fn writing_files(mut self) -> Self {
        self.writes_files = true;
        self.spec.risk = ToolRisk::Irreversible;
        self
    }

    fn named_by_a_path(mut self) -> Self {
        self.presentation.label_arg_kind = LabelArgKind::Path;
        self
    }
}

#[async_trait(?Send)]
impl Tool for Declared {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn presentation(&self) -> CallPresentation {
        self.presentation.clone()
    }

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.runs_commands
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.writes_files.then_some(self)
    }
}

impl FileMutationTool for Declared {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
        };
        Ok(MutationInput::Write {
            path: text("path")?,
            content: text("content")?,
        })
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("write_file", PermissionTarget::PathCreateParent).writing_files(),
        Declared::new("list_files", PermissionTarget::PathExisting).named_by_a_path(),
        Declared::new("save_note", PermissionTarget::PathCreateParent).writing_files(),
        Declared::new("edit_file", PermissionTarget::PathExisting).named_by_a_path(),
    ] {
        registry
            .register(Arc::new(tool) as Arc<dyn Tool>)
            .expect("a distinct name");
    }
    registry
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/note.txt", "before\n")
        .with_file("/w/other.txt", "elsewhere\n")
        .with_directory("/w/sub")
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("an absolute root")
}

fn call_of(name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_string(),
    )
}

/// What an answer about one call would be remembered as.
fn remembered(
    name: &str,
    arguments: &serde_json::Value,
    rules: &PermissionRuleSet,
) -> Result<PermissionStateAction, PermissionStateError> {
    let registry = registry();
    let stored = files();
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(stored.clone())));
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(stored.clone()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Ask,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let resolver = PathResolver::new(Arc::new(stored.clone()));
    let root = root();
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &host,
        dynamic: &NoDynamicTools,
    };
    let preparer = FileTargetPreparer::new(Arc::new(stored.clone()));
    let subject = MutationSubject {
        root: &root,
        rules,
        preparer: &preparer,
        tree: &stored,
    };
    block_on(prepare_permission_state_action(
        &judgement,
        &subject,
        &call_of(name, arguments),
        arguments,
    ))
}

fn unruled(name: &str, arguments: &serde_json::Value) -> PermissionStateAction {
    remembered(name, arguments, &PermissionRuleSet::default()).expect("a call that can be keyed")
}

fn shown(action: &PermissionStateAction) -> String {
    action
        .display_identity
        .text()
        .expect("a line a person reads")
        .to_owned()
}

fn keyed(action: &PermissionStateAction) -> RuleKey {
    action.key.clone()
}

fn writing(content: &str) -> serde_json::Value {
    serde_json::json!({ "path": "note.txt", "content": content })
}

#[test]
fn a_call_that_names_a_path_is_keyed_by_what_it_names() {
    let action = unruled("list_files", &serde_json::json!({ "path": "note.txt" }));

    assert_eq!(action.key.kind(), RuleKind::StructuredTool);
    assert!(
        shown(&action).contains("list_files"),
        "a person reads the label they would have been asked under: {}",
        shown(&action)
    );
}

#[test]
fn the_same_tool_reaching_a_different_path_is_a_different_question() {
    let one = unruled("list_files", &serde_json::json!({ "path": "note.txt" }));
    let other = unruled("list_files", &serde_json::json!({ "path": "other.txt" }));

    assert_ne!(keyed(&one), keyed(&other));
}

#[test]
fn a_command_is_keyed_by_the_request_it_settles_into() {
    let action = unruled("run_command", &serde_json::json!({ "command": "ls -l", "cwd": "." }));

    assert_eq!(action.key.kind(), RuleKind::Command);
    assert!(
        shown(&action).contains("ls -l"),
        "a command is shown as itself: {}",
        shown(&action)
    );
}

#[test]
fn the_same_command_somewhere_else_is_a_different_question() {
    let here = unruled("run_command", &serde_json::json!({ "command": "ls -l", "cwd": "." }));
    let there = unruled("run_command", &serde_json::json!({ "command": "ls -l", "cwd": "sub" }));

    assert_ne!(keyed(&here), keyed(&there));
}

#[test]
fn a_change_to_a_file_is_keyed_by_the_change_and_not_by_the_call() {
    let action = unruled("write_file", &writing("after\n"));

    assert_eq!(action.key.kind(), RuleKind::FileMutation);
    let line = shown(&action);
    assert!(line.starts_with("write_file note.txt "), "{line}");
    assert!(
        line.contains("preimage=") && line.contains("after="),
        "the line names both sides of the change: {line}"
    );
}

#[test]
fn a_tool_declaring_a_change_under_another_name_is_keyed_by_the_change() {
    let action = unruled("save_note", &writing("after\n"));

    assert_eq!(action.key.kind(), RuleKind::FileMutation);
    let line = shown(&action);
    assert!(
        line.contains("preimage=") && line.contains("after="),
        "the line names both sides of the change: {line}"
    );
}

#[test]
fn a_tool_named_like_a_change_without_declaring_one_is_keyed_by_what_it_names() {
    let action = unruled("edit_file", &serde_json::json!({ "path": "note.txt" }));

    assert_eq!(action.key.kind(), RuleKind::StructuredTool);
}

#[test]
fn writing_something_else_to_the_same_path_is_a_different_question() {
    let one = unruled("write_file", &writing("after\n"));
    let other = unruled("write_file", &writing("something else\n"));

    assert_ne!(
        keyed(&one),
        keyed(&other),
        "an answer about one write does not cover another"
    );
}

#[test]
fn a_change_a_rule_already_refuses_has_no_answer_to_remember() {
    let rules = PermissionRuleSet::new(vec![PermissionRule::new(
        "write_file".to_owned(),
        "note.txt".to_owned(),
        PermissionAction::Deny,
    )]);

    let refused = remembered("write_file", &writing("after\n"), &rules);

    assert!(
        matches!(refused, Err(PermissionStateError::Denied)),
        "a refused change is never put to anybody, so nothing is remembered"
    );
}

#[test]
fn a_write_nobody_can_prepare_is_refused_rather_than_keyed_by_its_call() {
    let refused = remembered(
        "write_file",
        &serde_json::json!({ "path": "note.txt" }),
        &PermissionRuleSet::default(),
    );

    assert!(matches!(refused, Err(PermissionStateError::Preparation)));
}

#[test]
fn a_call_naming_no_tool_at_all_cannot_be_keyed() {
    let refused = remembered(
        "nothing_registered",
        &serde_json::json!({}),
        &PermissionRuleSet::default(),
    );

    assert!(
        matches!(
            refused,
            Err(PermissionStateError::Unaskable(_) | PermissionStateError::Target(_))
        ),
        "a name nothing answers to is not a question"
    );
}
