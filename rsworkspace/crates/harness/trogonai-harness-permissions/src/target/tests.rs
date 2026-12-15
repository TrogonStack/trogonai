use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionMode, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn spec(name: &str, permission_target: PermissionTarget) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: ToolRisk::ReadOnly,
        permission_target,
        permission_category: None,
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn from_arguments(
    name: &str,
    target: PermissionTarget,
    arguments: serde_json::Value,
) -> Result<CallTarget, TargetError> {
    block_on(ArgumentTargets.resolve(&spec(name, target), &arguments, &context()))
}

fn tree() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/src/lib.rs", "")
        .with_file("/w/notes/today.md", "")
        .with_file("/etc/passwd", "")
}

fn from_workspace(
    name: &str,
    target: PermissionTarget,
    arguments: serde_json::Value,
) -> Result<CallTarget, TargetError> {
    let resolver = WorkspaceTargets::new(PathResolver::new(Arc::new(tree())));
    block_on(resolver.resolve(&spec(name, target), &arguments, &context()))
}

fn every_target(
    name: &str,
    target: PermissionTarget,
    arguments: serde_json::Value,
) -> Result<CallTargets, TargetError> {
    let resolver = WorkspaceTargets::new(PathResolver::new(Arc::new(tree())));
    block_on(resolver.resolve_all(&spec(name, target), &arguments, &context()))
}

fn scoped_context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        workspace_roots: vec![PathBuf::from("/w"), PathBuf::from("/shared")],
        home: None,
        tool_result_store: None,
        ..context()
    }
}

fn resolver() -> WorkspaceTargets {
    WorkspaceTargets::new(PathResolver::new(Arc::new(tree().with_file("/shared/docs/api.md", ""))))
}

fn roles(targets: &CallTargets) -> Vec<(&'static str, &str)> {
    targets
        .iter()
        .map(|entry| (entry.role.as_str(), entry.target.as_str()))
        .collect()
}

#[test]
fn a_search_is_judged_as_one_permission_not_as_its_query() {
    let target = from_arguments(
        "web_search",
        PermissionTarget::ToolName,
        serde_json::json!({"query": "anything"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "web_search");
}

#[test]
fn a_fetch_is_judged_as_the_host_it_reaches() {
    let target = from_arguments(
        "web_fetch",
        PermissionTarget::Url,
        serde_json::json!({"url": "https://Example.COM/a?b"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "domain:example.com");
}

#[test]
fn a_command_is_judged_together_with_where_it_runs() {
    let target = from_arguments(
        "run_command",
        PermissionTarget::CommandCwd,
        serde_json::json!({"command": "git status"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w::git status");
}

#[test]
fn an_installed_skill_is_judged_by_source_and_name() {
    let target = from_arguments(
        "install_skill",
        PermissionTarget::ToolName,
        serde_json::json!({"source": "github.com/o/r", "skill": "review"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "github.com/o/r#review");
}

#[test]
fn a_tool_with_no_target_is_judged_by_its_own_name() {
    let target = from_arguments("list_sessions", PermissionTarget::ToolName, serde_json::json!({}));
    assert_eq!(target.expect("resolved").as_str(), "list_sessions");
}

#[test]
fn a_missing_required_argument_is_named() {
    let target = from_arguments("web_fetch", PermissionTarget::Url, serde_json::json!({}));
    assert!(matches!(
        target,
        Err(TargetError::MissingArgument { argument: "url", .. })
    ));
}

/// Whether a tool is a file mutation is read from its declaration by the caller
/// holding the tool, so planning never refuses a call for what it is named.
#[test]
fn a_mutation_name_alone_is_planned_like_any_other_tool() {
    let target = from_workspace(
        "write_file",
        PermissionTarget::PathCreateParent,
        serde_json::json!({"path": "src/lib.rs"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w/src");
}

#[test]
fn a_resolver_without_a_filesystem_refuses_a_path_rather_than_guessing() {
    let target = from_arguments(
        "read_file",
        PermissionTarget::PathExisting,
        serde_json::json!({"path": "../../etc/passwd"}),
    );
    assert!(matches!(target, Err(TargetError::NeedsPathResolution(_))));
}

#[test]
fn a_path_is_judged_after_its_dot_segments_are_collapsed() {
    let target = from_workspace(
        "read_file",
        PermissionTarget::PathExisting,
        serde_json::json!({"path": "notes/../src/lib.rs"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w/src/lib.rs");
}

#[test]
fn a_read_outside_the_workspace_is_judged_as_where_it_lands() {
    let target = from_workspace(
        "read_file",
        PermissionTarget::PathExisting,
        serde_json::json!({"path": "/etc/passwd"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/etc/passwd");
}

#[test]
fn only_the_active_file_tools_may_name_external_paths() {
    for tool in [
        "read_file",
        "list_files",
        "glob_files",
        "grep_files",
        "write_file",
        "edit_file",
    ] {
        assert!(reaches_outside_the_workspace(tool), "{tool}");
    }
    for tool in ["run_command", "skill", "web_fetch", "missing_tool"] {
        assert!(!reaches_outside_the_workspace(tool), "{tool}");
    }
}

#[test]
fn a_tool_that_may_not_leave_the_workspace_is_refused_rather_than_judged() {
    let target = from_workspace(
        "run_command",
        PermissionTarget::PathExisting,
        serde_json::json!({"path": "../etc/passwd"}),
    );
    assert!(matches!(
        target,
        Err(TargetError::Resolve(ResolveError::PathOutsideWorkspace(_)))
    ));
}

#[test]
fn a_creation_is_judged_by_the_directory_it_lands_in() {
    let target = from_workspace(
        "unknown_tool",
        PermissionTarget::PathCreateParent,
        serde_json::json!({"path": "src/generated/out"}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w/src/generated");
}

#[test]
fn a_command_with_its_own_directory_is_judged_where_that_directory_resolves() {
    let target = from_workspace(
        "run_command",
        PermissionTarget::CommandCwd,
        serde_json::json!({"command": "git status", "cwd": "notes/.."}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w::git status");
}

#[test]
fn an_empty_optional_path_is_judged_as_the_workspace_itself() {
    let target = from_arguments(
        "glob_files",
        PermissionTarget::PathOptionalExisting,
        serde_json::json!({"path": ""}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w");
}

#[test]
fn a_textual_null_command_directory_uses_the_workspace() {
    let target = from_arguments(
        "run_command",
        PermissionTarget::CommandCwd,
        serde_json::json!({"command": "ls", "cwd": " NULL "}),
    );
    assert_eq!(target.expect("resolved").as_str(), "/w::ls");
}

#[test]
fn a_call_that_names_one_thing_is_still_answered_with_a_list() {
    let targets = every_target(
        "read_file",
        PermissionTarget::PathExisting,
        serde_json::json!({"path": "src/lib.rs"}),
    )
    .expect("resolved");

    assert_eq!(targets.count(), 1);
    assert_eq!(roles(&targets), vec![("target", "/w/src/lib.rs")]);
}

#[test]
fn a_mutation_name_alone_names_its_targets_like_any_other_tool() {
    let targets = every_target(
        "write_file",
        PermissionTarget::PathCreateParent,
        serde_json::json!({"path": "src/lib.rs"}),
    );
    assert!(targets.is_ok(), "{targets:?}");
}

#[test]
fn a_copy_names_where_it_reads_from_and_where_it_writes_to() {
    let targets = every_target(
        "copy_file",
        PermissionTarget::PathExisting,
        serde_json::json!({ "source": "src/lib.rs", "destination": "notes/copy.rs" }),
    )
    .expect("resolved");

    assert_eq!(
        roles(&targets),
        vec![("source", "/w/src/lib.rs"), ("destination", "/w/notes/copy.rs")]
    );
}

#[test]
fn a_move_names_both_ends_and_refuses_a_destination_outside_the_workspace() {
    let targets = every_target(
        "rename_file",
        PermissionTarget::PathExisting,
        serde_json::json!({ "old_path": "src/lib.rs", "new_path": "src/moved.rs" }),
    )
    .expect("resolved");
    assert_eq!(
        roles(&targets),
        vec![("source", "/w/src/lib.rs"), ("destination", "/w/src/moved.rs")]
    );

    assert!(
        every_target(
            "rename_file",
            PermissionTarget::PathExisting,
            serde_json::json!({ "old_path": "src/lib.rs", "new_path": "../escape.rs" }),
        )
        .is_err(),
        "a move out of the workspace is not a target the rules can be asked about"
    );
}

#[test]
fn a_move_of_a_missing_source_is_still_judged_where_it_would_be() {
    let targets = every_target(
        "rename_file",
        PermissionTarget::PathExisting,
        serde_json::json!({ "old_path": "never.txt", "new_path": "new.txt" }),
    )
    .expect("a missing source is the tool's to report, not the rules'");
    assert_eq!(
        roles(&targets),
        vec![("source", "/w/never.txt"), ("destination", "/w/new.txt")]
    );
}

#[test]
fn a_tool_that_merely_carries_move_shaped_arguments_is_not_treated_as_a_move() {
    // Whether a call names several things is keyed on the tool, not on which
    // arguments happen to be present. Reading it off the arguments would let
    // any tool acquire a second, differently judged target by naming a key.
    let targets = every_target(
        "run_command",
        PermissionTarget::PathExisting,
        serde_json::json!({
            "path": "src/lib.rs",
            "old_path": "src/lib.rs",
            "new_path": "../escape.rs",
        }),
    )
    .expect("resolved");

    assert_eq!(roles(&targets), vec![("target", "/w/src/lib.rs")]);
}

#[test]
fn grep_may_name_an_explicit_external_directory() {
    let target = block_on(resolver().resolve(
        &spec("grep_files", PermissionTarget::PathOptionalExisting),
        &serde_json::json!({"path": "/shared/docs/api.md"}),
        &scoped_context(),
    ))
    .expect("grep accepts an explicit external path");
    assert_eq!(target.as_str(), "/shared/docs/api.md");
}

#[test]
fn an_ordinary_read_is_judged_against_the_root_alone_even_with_more_in_scope() {
    // `read_file` reaches outside the workspace on purpose, so this is not a
    // refusal: the same path the search tool has in scope is judged here as
    // somewhere the rules have to be asked about separately.
    let target = block_on(resolver().resolve(
        &spec("read_file", PermissionTarget::PathExisting),
        &serde_json::json!({"path": "/shared/docs/api.md"}),
        &scoped_context(),
    ))
    .expect("an external path resolves for a tool allowed to name one");
    assert_eq!(target.as_str(), "/shared/docs/api.md");

    let refused = block_on(resolver().resolve(
        &spec("open_in_editor", PermissionTarget::PathExisting),
        &serde_json::json!({"path": "/shared/docs/api.md"}),
        &scoped_context(),
    ));
    assert!(
        matches!(
            refused,
            Err(TargetError::Resolve(ResolveError::PathOutsideWorkspace(_)))
        ),
        "a tool confined to the workspace does not inherit the wider scope: {refused:?}"
    );
}

#[test]
fn a_relative_grep_path_may_resolve_outside_the_root() {
    let target = block_on(resolver().resolve(
        &spec("grep_files", PermissionTarget::PathOptionalExisting),
        &serde_json::json!({"path": "../shared/docs/api.md"}),
        &scoped_context(),
    ))
    .expect("grep accepts relative paths that resolve externally");
    assert_eq!(target.as_str(), "/shared/docs/api.md");
}

#[test]
fn a_file_that_is_not_there_is_still_named_by_where_it_would_be() {
    let target = block_on(resolver().missing_path_target(
        &spec("read_file", PermissionTarget::PathExisting),
        &serde_json::json!({"path": "src/gone.rs"}),
        &context(),
    ))
    .expect("a missing entry inside an existing directory still has a location");
    assert_eq!(target.as_str(), "/w/src/gone.rs");
}

#[test]
fn a_request_whose_whole_directory_is_gone_is_named_without_asking_the_host() {
    let target = resolver()
        .unresolved_path_target(
            &spec("read_file", PermissionTarget::PathExisting),
            &serde_json::json!({"path": "no/such/place/./notes.md"}),
            &context(),
        )
        .expect("a request inside the workspace is named by the request");
    assert_eq!(target.as_str(), "/w/no/such/place/notes.md");
}

#[test]
fn a_request_that_climbs_out_of_every_reachable_directory_is_refused() {
    let refused = resolver().unresolved_path_target(
        &spec("read_file", PermissionTarget::PathExisting),
        &serde_json::json!({"path": "../../etc/passwd"}),
        &context(),
    );
    assert!(
        matches!(
            refused,
            Err(TargetError::Resolve(ResolveError::PathOutsideWorkspace(_)))
        ),
        "naming a failed lookup must not name somewhere out of scope: {refused:?}"
    );
}

#[test]
fn a_failed_lookup_in_a_reachable_directory_is_named_by_that_directory() {
    let target = resolver()
        .unresolved_path_target(
            &spec("read_file", PermissionTarget::PathExisting),
            &serde_json::json!({"path": "/shared/gone/api.md"}),
            &scoped_context(),
        )
        .expect("an additional directory is in scope");
    assert_eq!(target.as_str(), "/shared/gone/api.md");
}

#[test]
fn a_home_relative_request_is_refused_rather_than_guessed_at() {
    let refused = resolver().unresolved_path_target(
        &spec("read_file", PermissionTarget::PathExisting),
        &serde_json::json!({"path": "~/notes.md"}),
        &context(),
    );
    assert!(
        matches!(refused, Err(TargetError::Resolve(ResolveError::InvalidPath { .. }))),
        "the host that would have expanded ~ is the one that just failed: {refused:?}"
    );
}
