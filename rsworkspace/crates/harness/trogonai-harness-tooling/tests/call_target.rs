#![allow(clippy::expect_used)]

//! What the rules are read against, for each of the three kinds of call.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    CapturedCommandHost, FileMutationTool, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_mcp::runtime::{
    Access, DynamicToolAdmission, DynamicToolCatalog as McpCatalog, RuntimeCapabilities, RuntimeError, SchemaPayload,
    SearchResult, ToolSchemaResult, ValidationResult,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetError, TargetRole, WorkspaceTargets};
use trogonai_harness_tooling::{
    AdvertisedDynamicTools, CallJudgement, CallTargetError, CommandHost, DynamicToolCatalog, NoDynamicTools, Registry,
};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what judging a call asks it.
struct Declared {
    spec: ToolSpec,
    commands: bool,
    edits: bool,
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
            commands: false,
            edits: false,
        }
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
        self
    }

    const fn editing_files(mut self) -> Self {
        self.edits = true;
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

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.commands
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.edits.then_some(self as &dyn FileMutationTool)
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
        Ok(MutationInput::Edit {
            path: text("path")?,
            old_string: text("old_string")?,
            new_string: text("new_string")?,
        })
    }
}

/// A protocol advertising one tool.
struct Advertised(&'static str);

#[async_trait(?Send)]
impl DynamicToolCatalog for Advertised {
    async fn is_available(&self, name: &ToolName) -> bool {
        name.as_str() == self.0
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("read_file", PermissionTarget::PathExisting),
        Declared::new("web_search", PermissionTarget::ToolName),
        Declared::new("patch_file", PermissionTarget::PathExisting).editing_files(),
        Declared::new("write_file", PermissionTarget::PathCreateParent),
    ] {
        registry
            .register(Arc::new(tool) as Arc<dyn Tool>)
            .expect("distinct names");
    }
    registry
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/w")
        .with_directory("/w/q::git log")
        .with_file("/w/src/lib.rs", "")
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn judged_by(
    catalog: &dyn DynamicToolCatalog,
    tool: &str,
    arguments: &serde_json::Value,
) -> Result<(CallTarget, CallTargets), CallTargetError> {
    let registry = registry();
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = context();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: catalog,
    };
    let tool = name(tool);
    let one = block_on(judgement.target(&tool, arguments))?;
    let all = block_on(judgement.targets(&tool, arguments))?;
    Ok((one, all))
}

fn judged(tool: &str, arguments: &serde_json::Value) -> Result<(CallTarget, CallTargets), CallTargetError> {
    judged_by(&NoDynamicTools, tool, arguments)
}

/// The same call, asked the way an inherited authority asks it.
///
/// Built alongside [`judged_by`] rather than folded into it, because the whole
/// point of these tests is that the two answers differ: a call `judged` refuses
/// is a call this one still has to produce a target for.
fn for_live_authority(tool: &str, arguments: &serde_json::Value) -> Result<CallTarget, CallTargetError> {
    let registry = registry();
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = context();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    block_on(judgement.live_authority_target(&name(tool), arguments))
}

fn patching() -> serde_json::Value {
    serde_json::json!({ "path": "src/lib.rs", "old_string": "a", "new_string": "b" })
}

#[test]
fn a_tool_declaring_a_change_under_another_name_is_judged_by_the_change_and_not_a_target() {
    let refused = judged("patch_file", &patching()).expect_err("a declared change has no target");

    assert!(
        matches!(
            &refused,
            CallTargetError::Target(TargetError::TypedMutationRequired(tool)) if tool.as_str() == "patch_file"
        ),
        "{refused:?}"
    );
    let inherited =
        for_live_authority("patch_file", &patching()).expect_err("nor does an inherited authority give one");
    assert!(
        matches!(
            &inherited,
            CallTargetError::Target(TargetError::TypedMutationRequired(_))
        ),
        "{inherited:?}"
    );
}

#[test]
fn a_tool_named_like_a_change_without_declaring_one_is_judged_by_its_path() {
    let (one, _) = judged(
        "write_file",
        &serde_json::json!({ "path": "src/new.rs", "content": "fn main() {}" }),
    )
    .expect("an undeclared tool is judged by the path it names");

    assert!(one.as_str().starts_with("/w/src"), "{}", one.as_str());
}

#[test]
fn a_call_that_names_a_path_is_judged_by_the_path() {
    let (one, all) = judged("read_file", &serde_json::json!({ "path": "src/lib.rs" })).expect("the file is there");

    assert_eq!(one.as_str(), "/w/src/lib.rs");
    assert_eq!(all.count(), 1);
    assert_eq!(all.primary().role, TargetRole::Target);
}

#[test]
fn a_command_is_judged_by_where_it_runs_and_what_it_is() {
    let (one, all) = judged("run_command", &serde_json::json!({ "command": "npm test" })).expect("the command settles");

    assert_eq!(one.as_str(), "/w::@trogonai-terminal-env:user:8:/bin/zsh::npm test");
    assert_eq!(all.count(), 1);
    assert_eq!(all.primary().target, one);
}

#[test]
fn a_command_whose_directory_holds_two_colons_is_not_judged() {
    // Read back at its first `::`, `/w/q::git log::<identity>` would be
    // matched against the rules as `git log::...`, which `bash: git *` allows.
    let judged = judged(
        "run_command",
        &serde_json::json!({ "command": "rm -rf x", "cwd": "q::git log" }),
    );

    assert!(
        matches!(judged, Err(CallTargetError::AmbiguousCommand(_))),
        "{judged:?}"
    );
}

#[test]
fn a_command_spelled_like_an_encoded_environment_is_not_judged() {
    // Stripped as if it were an encoded environment, this is matched against
    // the rules as `git status`, while the shell runs `rm -rf x`.
    for command in [
        "@trogonai-terminal-env:x:11:;rm -rf x;#::git status",
        "@trogonai-shell-mode:tty:git status",
    ] {
        let judged = judged("run_command", &serde_json::json!({ "command": command }));

        assert!(
            matches!(judged, Err(CallTargetError::AmbiguousCommand(_))),
            "{command}: {judged:?}"
        );
    }
}

#[test]
fn a_command_under_one_profile_is_not_a_command_under_another() {
    let (asked_for_nothing, _) =
        judged("run_command", &serde_json::json!({ "command": "npm test" })).expect("the command settles");
    let (clean, _) = judged(
        "run_command",
        &serde_json::json!({ "command": "npm test", "profile": "clean" }),
    )
    .expect("the command settles");

    assert_ne!(asked_for_nothing, clean);
    assert!(clean.as_str().starts_with("/w::@trogonai-terminal-env:clean:"));
    assert!(clean.as_str().ends_with("npm test"));
}

#[test]
fn a_command_in_another_directory_is_another_decision() {
    let (here, _) = judged("run_command", &serde_json::json!({ "command": "ls" })).expect("the command settles");
    let (there, _) =
        judged("run_command", &serde_json::json!({ "command": "ls", "cwd": "src" })).expect("the directory is there");

    assert_ne!(here, there);
    assert!(there.as_str().starts_with("/w/src::"));
}

#[test]
fn a_tool_that_arrived_over_a_protocol_is_judged_by_its_own_name() {
    let (one, all) =
        judged_by(&Advertised("mcp_notes"), "mcp_notes", &serde_json::json!({})).expect("the protocol advertises it");

    assert_eq!(one.as_str(), "mcp_notes");
    assert_eq!(all.count(), 1);
}

#[test]
fn a_name_nothing_answers_to_is_judged_by_nobody() {
    let refused = judged("nowhere", &serde_json::json!({})).expect_err("nothing answers to it");

    assert!(matches!(
        refused,
        CallTargetError::UnsupportedTool(named) if named.as_str() == "nowhere"
    ));
}

#[test]
fn a_registered_tool_is_never_taken_for_an_advertised_one() {
    let (one, _) = judged_by(
        &Advertised("read_file"),
        "read_file",
        &serde_json::json!({ "path": "src/lib.rs" }),
    )
    .expect("the built-in answers first");

    assert_eq!(one.as_str(), "/w/src/lib.rs");
}

#[test]
fn a_command_that_cannot_be_settled_is_judged_against_nothing() {
    let refused = judged("run_command", &serde_json::json!({})).expect_err("there is no command to judge");

    assert!(matches!(refused, CallTargetError::Command(_)));
}

#[test]
fn a_path_that_cannot_be_resolved_is_judged_against_nothing() {
    let refused = judged("read_file", &serde_json::json!({})).expect_err("there is no path to judge");

    assert!(matches!(refused, CallTargetError::Target(_)));
}

#[test]
fn a_read_of_something_that_is_not_there_is_still_judged_against_where_it_would_be() {
    let refused =
        judged("read_file", &serde_json::json!({ "path": "src/missing.rs" })).expect_err("nothing is at that path");
    assert!(matches!(refused, CallTargetError::Target(_)));

    let target = for_live_authority("read_file", &serde_json::json!({ "path": "src/missing.rs" }))
        .expect("an authority is still owed a decision about it");

    assert_eq!(target.as_str(), "/w/src/missing.rs");
}

#[test]
fn a_read_through_a_directory_that_is_not_there_is_judged_against_what_was_asked_for() {
    let target = for_live_authority("read_file", &serde_json::json!({ "path": "gone/missing.rs" }))
        .expect("an authority is still owed a decision about it");

    assert_eq!(target.as_str(), "/w/gone/missing.rs");
}

#[test]
fn a_call_that_can_be_judged_is_judged_the_same_way_either_way() {
    let arguments = serde_json::json!({ "path": "src/lib.rs" });
    let (ordinary, _) = judged("read_file", &arguments).expect("the file is there");

    assert_eq!(
        for_live_authority("read_file", &arguments).expect("the file is there"),
        ordinary,
        "the fallback is only reached by a call that could not be judged at all"
    );
}

#[test]
fn a_command_that_cannot_be_settled_is_still_judged_against_nothing() {
    let refused = for_live_authority("run_command", &serde_json::json!({})).expect_err("there is no command to judge");

    assert!(matches!(refused, CallTargetError::Command(_)));
}

#[test]
fn a_name_nothing_answers_to_is_judged_against_nothing_either_way() {
    let refused = for_live_authority("nowhere", &serde_json::json!({})).expect_err("nothing answers to it");

    assert!(matches!(
        refused,
        CallTargetError::UnsupportedTool(named) if named.as_str() == "nowhere"
    ));
}

// A step's advertised names, asked of the runtime that actually holds the tool.
//
// `AdvertisedDynamicTools` is the production implementor of
// `DynamicToolCatalog`. Everything above this line judges through a double, so
// nothing above it can fail when the real conjunction is wrong in either
// direction. These do.

/// A protocol runtime holding some tools and no others.
#[derive(Default)]
struct Holding(Vec<&'static str>);

#[async_trait(?Send)]
impl DynamicToolAdmission for Holding {
    async fn has(&self, name: &str, _access: Access<'_>) -> bool {
        self.0.contains(&name)
    }

    async fn validate(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        Ok(ValidationResult::NotAvailable)
    }
}

/// A catalogue answering one name and refusing another.
struct Schemas;

#[async_trait(?Send)]
impl McpCatalog for Schemas {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _access: Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        Ok(SearchResult::default())
    }

    async fn schema_for(
        &self,
        name: &str,
        _access: Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        match name {
            "selected_tool" => Ok(Some(ToolSchemaResult::Selected(SchemaPayload {
                model_output: "{\"type\":\"object\"}".to_owned(),
                notice: None,
                binding: None,
            }))),
            "rejected_tool" => Ok(Some(ToolSchemaResult::Rejected(SchemaPayload {
                model_output: "not selected".to_owned(),
                notice: None,
                binding: None,
            }))),
            "unreadable_tool" => Err(RuntimeError::failed("the server would not answer")),
            _ => Ok(None),
        }
    }
}

fn capabilities<'a>(
    admission: Option<&'a dyn DynamicToolAdmission>,
    catalog: Option<&'a dyn McpCatalog>,
) -> RuntimeCapabilities<'a> {
    RuntimeCapabilities {
        admission,
        caller: None,
        catalog,
        access: Access::Unrestricted,
    }
}

#[test]
fn a_tool_the_step_advertised_and_the_runtime_holds_can_be_judged_by_its_name() {
    let runtime = Holding(vec!["remote_tool"]);
    let catalog = AdvertisedDynamicTools::new(&["remote_tool"], capabilities(Some(&runtime), None));

    assert!(block_on(catalog.is_available(&name("remote_tool"))));
}

#[test]
fn a_name_the_model_advertised_that_no_runtime_holds_is_not_a_tool() {
    let runtime = Holding(vec!["something_else"]);
    let catalog = AdvertisedDynamicTools::new(&["remote_tool"], capabilities(Some(&runtime), None));

    assert!(
        !block_on(catalog.is_available(&name("remote_tool"))),
        "the advertised list is what the model selected, so trusting it alone \
         would let a model name a tool into existence on the path that decides \
         what it may do"
    );
}

#[test]
fn a_tool_the_runtime_holds_that_this_step_never_advertised_is_not_selected() {
    let runtime = Holding(vec!["remote_tool"]);
    let catalog = AdvertisedDynamicTools::new(&[], capabilities(Some(&runtime), None));

    assert!(
        !block_on(catalog.is_available(&name("remote_tool"))),
        "a connected server's whole catalogue is not callable without selection"
    );
}

#[test]
fn a_catalog_with_no_runtime_to_ask_answers_no_rather_than_taking_the_models_word() {
    let catalog = AdvertisedDynamicTools::new(&["remote_tool"], capabilities(None, None));

    assert!(!block_on(catalog.is_available(&name("remote_tool"))));
    assert!(!block_on(NoDynamicTools.is_available(&name("remote_tool"))));
}

#[test]
fn a_selected_tools_schema_is_what_a_reviewer_is_shown() {
    let runtime = Holding(vec!["selected_tool"]);
    let schemas = Schemas;
    let catalog = AdvertisedDynamicTools::new(&["selected_tool"], capabilities(Some(&runtime), Some(&schemas)));

    assert_eq!(
        block_on(catalog.schema(&name("selected_tool"))).as_deref(),
        Some("{\"type\":\"object\"}")
    );
}

#[test]
fn a_refused_schema_and_one_that_could_not_be_read_are_both_no_schema() {
    let runtime = Holding(vec!["rejected_tool", "unreadable_tool"]);
    let schemas = Schemas;
    let catalog = AdvertisedDynamicTools::new(
        &["rejected_tool", "unreadable_tool"],
        capabilities(Some(&runtime), Some(&schemas)),
    );

    assert_eq!(block_on(catalog.schema(&name("rejected_tool"))), None);
    assert_eq!(
        block_on(catalog.schema(&name("unreadable_tool"))),
        None,
        "a failure without a separate trait error channel is recorded as a refusal"
    );
}

#[test]
fn a_step_with_no_catalogue_shows_a_reviewer_nothing() {
    let runtime = Holding(vec!["remote_tool"]);
    let catalog = AdvertisedDynamicTools::new(&["remote_tool"], capabilities(Some(&runtime), None));

    assert_eq!(block_on(catalog.schema(&name("remote_tool"))), None);
}

#[test]
fn an_inherited_authority_is_asked_about_a_protocol_tool_under_its_own_name() {
    let runtime = Holding(vec!["remote_tool"]);
    let catalog = AdvertisedDynamicTools::new(&["remote_tool"], capabilities(Some(&runtime), None));

    let (one, _) = judged_by(&catalog, "remote_tool", &serde_json::json!({}))
        .expect("a tool the step selected and the runtime holds");

    assert_eq!(one, CallTarget::new("remote_tool"));
}

#[test]
fn a_child_calling_a_protocol_tool_no_runtime_holds_is_told_no_such_tool() {
    let catalog = AdvertisedDynamicTools::new(&["remote_tool"], capabilities(None, None));

    let refused = judged_by(&catalog, "remote_tool", &serde_json::json!({})).expect_err("nothing answers to the name");

    assert!(matches!(refused, CallTargetError::UnsupportedTool(_)));
}
