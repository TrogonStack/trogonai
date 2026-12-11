#![allow(clippy::expect_used, clippy::panic)]

//! Which changes may be judged by a reviewer, and which by nobody at all.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{FileApprovalIntent, MutationInput};
use trogonai_harness_contracts::{
    FileMutationTool, PermissionAction, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::target::TargetRole;
use trogonai_harness_permissions::{FileTargetPolicy, authorize_prepared, evaluate_prepared};
use trogonai_harness_tooling::mutation::{FileExecutionAuthorization, MutationBinding};
use trogonai_harness_tooling::{
    AuthorizedChange, Registry, approved_change, auto_reviewable_change, creation_may_bypass_auto_review,
    file_mutation_permission_targets, may_bypass_auto_review, path_contains_component_sequence,
    prepare_file_mutation_call, prepared_mutation, sensitive_auto_write_target,
};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

/// The tool whose call is a change to a file.
struct Writing(ToolSpec);

#[async_trait(?Send)]
impl Tool for Writing {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for Writing {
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
    registry
        .register(Arc::new(Writing(ToolSpec {
            name: ToolName::new("write_file").expect("a static tool name"),
            description: String::new(),
            input_schema: serde_json::json!({}),
            risk: ToolRisk::Irreversible,
            permission_target: PermissionTarget::PathCreateParent,
            permission_category: None,
        })))
        .expect("the registry is empty");
    registry
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/ws").expect("an absolute root")
}

fn call(path: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new("write_file").expect("a static tool name"),
        format!(r#"{{"path":"{path}","content":"after\n"}}"#),
    )
}

/// An authorization for writing to a path, judged against these rules.
fn authorization_for(
    files: &MemoryFileSystem,
    path: &str,
    rules: &PermissionRuleSet,
) -> (MutationChangeHolder, MutationInput) {
    let root = root();
    let call = call(path);
    let prepared = block_on(prepare_file_mutation_call(
        &registry(),
        &FileTargetPreparer::new(Arc::new(files.clone())),
        &root,
        &call,
    ))
    .expect("the call is a change to a file");
    let (input, targets) = prepared.into_parts();
    let policy_targets = if rules == &PermissionRuleSet::default() {
        authorize_prepared(targets)
    } else {
        match evaluate_prepared(
            &root,
            input.operation(),
            targets,
            rules,
            &SessionGrants::new(),
            &SessionGrants::new(),
        ) {
            FileTargetPolicy::Allowed(targets) | FileTargetPolicy::ApprovalRequired(targets) => targets,
            FileTargetPolicy::Denied { .. } => panic!("no rule here refuses"),
        }
    };
    let change = block_on(approved_change(files, &input, &policy_targets)).expect("the file can be read");
    (MutationChangeHolder { change, policy_targets }, input)
}

/// The change an authorization borrows, kept alive beside it.
struct MutationChangeHolder {
    change: trogonai_harness_tooling::MutationChange,
    policy_targets: trogonai_harness_contracts::mutation::PolicyEvaluatedFileTargets,
}

impl MutationChangeHolder {
    fn authorize(&self, input: MutationInput) -> FileExecutionAuthorization<'_> {
        let prepared = prepared_mutation(
            &self.change,
            MutationBinding::new("q-call", r#"{"path":"note.txt"}"#),
            &input,
            self.policy_targets.clone(),
        )
        .expect("the change can be shown");
        FileExecutionAuthorization::from_prepared(input, prepared).with_approval_intent(FileApprovalIntent::Mutation)
    }
}

fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/ws/note.txt", "before\n")
        .with_file("/ws/.git/hooks/pre-commit", "before\n")
        .with_file("/outside/note.txt", "before\n")
}

fn scope() -> AccessScope {
    AccessScope::primary_only(root())
}

#[test]
fn an_ordinary_write_inside_the_workspace_needs_neither_a_reviewer_nor_a_person() {
    let files = workspace();
    let (holder, input) = authorization_for(&files, "note.txt", &PermissionRuleSet::default());
    let authorization = holder.authorize(input);

    assert!(matches!(
        auto_reviewable_change(&authorization),
        Some(AuthorizedChange::Prepared(_))
    ));
    assert!(may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_change_nobody_has_been_asked_about_yet_is_not_reviewed_automatically() {
    let files = workspace();
    let (holder, input) = authorization_for(&files, "note.txt", &PermissionRuleSet::default());
    let prepared = holder.authorize(input);
    let authorization = FileExecutionAuthorization::new(prepared.input().clone(), prepared.policy_targets().clone());

    assert!(auto_reviewable_change(&authorization).is_none());
    assert!(!may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_change_shown_for_some_other_reason_is_not_reviewed_automatically() {
    let files = workspace();
    let (holder, input) = authorization_for(&files, "note.txt", &PermissionRuleSet::default());
    let authorization = holder
        .authorize(input)
        .with_approval_intent(FileApprovalIntent::EqualityDisclosure);

    assert!(auto_reviewable_change(&authorization).is_none());
    assert!(!may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_path_the_user_wrote_a_rule_about_is_never_reviewed_automatically() {
    let files = workspace();
    let rules = PermissionRuleSet::new(vec![PermissionRule::new(
        "write_file".to_owned(),
        "**".to_owned(),
        PermissionAction::Ask,
    )]);
    let (holder, input) = authorization_for(&files, "note.txt", &rules);
    let authorization = holder.authorize(input);

    assert!(auto_reviewable_change(&authorization).is_none());
    assert!(!may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_change_that_tells_the_model_what_a_file_holds_still_gets_a_reviewer() {
    let files = workspace();
    let (holder, input) = authorization_for(&files, "note.txt", &PermissionRuleSet::default());
    let authorization = holder.authorize(input).requiring_read_disclosure();

    assert!(matches!(
        auto_reviewable_change(&authorization),
        Some(AuthorizedChange::Prepared(_))
    ));
    assert!(!may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_write_outside_every_reachable_directory_gets_a_reviewer_and_no_more() {
    let files = workspace();
    let (holder, input) = authorization_for(&files, "/outside/note.txt", &PermissionRuleSet::default());
    let authorization = holder.authorize(input);

    assert!(matches!(
        auto_reviewable_change(&authorization),
        Some(AuthorizedChange::Prepared(_))
    ));
    assert!(!may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_write_to_what_the_next_checkout_runs_is_never_unwatched() {
    let files = workspace();
    let (holder, input) = authorization_for(&files, ".git/hooks/pre-commit", &PermissionRuleSet::default());
    let authorization = holder.authorize(input);

    assert!(matches!(
        auto_reviewable_change(&authorization),
        Some(AuthorizedChange::Prepared(_))
    ));
    assert!(!may_bypass_auto_review(&scope(), &authorization));
}

#[test]
fn a_write_to_a_nested_git_directory_is_never_unwatched() {
    let files = workspace()
        .with_file("/ws/sub/.git", "gitdir: ../.git/modules/sub\n")
        .with_file("/ws/.git/modules/sub/config", "before\n")
        .with_file("/ws/.git/modules/sub/hooks/post-checkout", "before\n")
        .with_file("/ws/.git/worktrees/wt/config.worktree", "before\n");

    for path in [
        ".git/modules/sub/config",
        ".git/modules/sub/hooks/post-checkout",
        ".git/worktrees/wt/config.worktree",
        "sub/.git",
    ] {
        let (holder, input) = authorization_for(&files, path, &PermissionRuleSet::default());
        let authorization = holder.authorize(input);

        assert!(
            matches!(
                auto_reviewable_change(&authorization),
                Some(AuthorizedChange::Prepared(_))
            ),
            "{path}"
        );
        assert!(!may_bypass_auto_review(&scope(), &authorization), "{path}");
    }
}

#[test]
fn every_path_through_a_git_component_is_sensitive() {
    assert!(sensitive_auto_write_target("/ws/.git/modules/sub/config"));
    assert!(sensitive_auto_write_target(
        "/ws/.git/modules/a/modules/b/hooks/post-checkout"
    ));
    assert!(sensitive_auto_write_target("/ws/.git/worktrees/wt/config.worktree"));
    assert!(sensitive_auto_write_target("/ws/sub/.git"));
    assert!(sensitive_auto_write_target("/ws/.GIT/hooks/pre-commit"));
    assert!(sensitive_auto_write_target(r"C:\ws\.Git\config"));
    assert!(!sensitive_auto_write_target("/ws/.github/workflows/ci.yml"));
    assert!(!sensitive_auto_write_target("/ws/.gitignore"));
    assert!(!sensitive_auto_write_target("/ws/docs/git/config"));
}

#[test]
fn the_files_that_decide_what_runs_next_are_the_sensitive_ones() {
    assert!(sensitive_auto_write_target("/ws/.git/config"));
    assert!(sensitive_auto_write_target("/home/me/.ssh/authorized_keys"));
    assert!(sensitive_auto_write_target("/home/me/.config/fish/config.fish"));
    assert!(sensitive_auto_write_target("/home/me/.zshrc"));
    assert!(sensitive_auto_write_target("/home/me/Library/LaunchAgents/thing.plist"));
    assert!(!sensitive_auto_write_target("/ws/src/main.rs"));
    assert!(!sensitive_auto_write_target("/ws/.gitignore"));
    assert!(!sensitive_auto_write_target("/ws/zshrc"));
}

#[test]
fn a_sequence_is_matched_component_by_component_and_never_across_one() {
    assert!(path_contains_component_sequence("/a/.git/hooks", &[".git", "hooks"]));
    assert!(!path_contains_component_sequence(
        "/a/.github/hooks",
        &[".git", "hooks"]
    ));
    assert!(!path_contains_component_sequence("/a/.git/x/hooks", &[".git", "hooks"]));
    assert!(path_contains_component_sequence(
        "/a/.git/.git/hooks",
        &[".git", "hooks"]
    ));
    assert!(!path_contains_component_sequence("/a/b", &[]));
}

#[test]
fn a_backslash_does_not_smuggle_a_component_past_the_check() {
    assert!(path_contains_component_sequence(r"a\.git\hooks", &[".git", "hooks"]));
}

#[test]
fn the_targets_shown_are_the_file_and_the_directory_that_holds_it() {
    let files = workspace();
    let (holder, _input) = authorization_for(&files, "note.txt", &PermissionRuleSet::default());
    let targets = file_mutation_permission_targets(&holder.policy_targets);

    let shown = targets
        .iter()
        .map(|entry| (entry.role, entry.target.as_str().to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        vec![
            (TargetRole::Target, "/ws/note.txt".to_owned()),
            (TargetRole::Parent, "/ws".to_owned()),
        ]
    );
    assert!(Path::new(targets.primary().target.as_str()).is_absolute());
}

/// A tool that answers with a directory it would make.
struct Making(ToolSpec);

#[async_trait(?Send)]
impl Tool for Making {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn created_directory(&self, arguments: &serde_json::Value) -> Option<String> {
        arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }
}

fn making() -> Making {
    Making(ToolSpec {
        name: ToolName::new("create_folder").expect("a valid tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: ToolRisk::Reversible,
        permission_target: PermissionTarget::PathCreateParent,
        permission_category: None,
    })
}

fn bypasses(tool: &dyn Tool, path: &str) -> bool {
    let files = Arc::new(workspace());
    let resolver = PathResolver::new(files);
    block_on(creation_may_bypass_auto_review(
        &scope(),
        &resolver,
        tool,
        &serde_json::json!({ "path": path }),
    ))
}

#[test]
fn an_ordinary_directory_is_made_without_a_reviewer() {
    assert!(bypasses(&making(), "build/artifacts"));
}

#[test]
fn a_directory_the_next_checkout_would_run_is_never_made_unwatched() {
    assert!(!bypasses(&making(), ".git/hooks"));
}

#[test]
fn a_directory_named_relatively_is_judged_where_it_lands() {
    assert!(!bypasses(&making(), "src/../.git/hooks"));
}

#[test]
fn a_tool_that_makes_no_directory_never_bypasses_a_reviewer() {
    let writing = Writing(ToolSpec {
        name: ToolName::new("write_file").expect("a static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: ToolRisk::Irreversible,
        permission_target: PermissionTarget::PathCreateParent,
        permission_category: None,
    });

    assert!(!bypasses(&writing, "build/artifacts"));
}

#[test]
fn a_directory_that_cannot_be_resolved_is_left_to_the_rest_of_the_ladder() {
    assert!(!bypasses(&making(), "../outside/build"));
}
