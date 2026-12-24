use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_contracts::{AdmittedToolInvocation, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{FixedClock, OfflineTransport};
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_host::{CancelToken, Capabilities, Host, NoSecretStore, NoUrlOpener};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_host_native::fs::NativeFileSystem;
use trogonai_harness_permissions::rule::PermissionRule;
use trogonai_harness_permissions::{PermissionRuleSet, RuleGate, WorkspaceTargets};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus, TurnId};
use trogonai_harness_workspace::resolve::PathResolver;

use super::*;
use crate::test_artifacts::required_component;

fn described(risk: wit::Risk, requires_approval: bool) -> wit::Definition {
    wit::Definition {
        name: "probe".to_owned(),
        description: "A tool under test".to_owned(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        risk,
        approval_policy: wit::ApprovalPolicy::Standard,
        permission_target: wit::PermissionTarget::ToolName,
        requires_approval,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: None,
        advertised: false,
        guidance: None,
        presentation: wit::Presentation {
            activity: wit::ActivityKind::Read,
            action_label: "Probing".to_owned(),
            completed_action_label: "Probed".to_owned(),
            label_arg_kind: wit::LabelArgKind::None,
            label_arg_default: String::new(),
        },
        file_mutation: None,
    }
}

#[test]
fn a_read_world_role_that_reads_only_runs_unattended() {
    for world in [ToolRoleWorld::WorkspaceRead, ToolRoleWorld::Search] {
        // The role itself says it requires approval; the world it was
        // admitted as is what lets it run unattended.
        let definition = host_definition(&described(wit::Risk::ReadOnly, true), world).expect("a representable tool");
        assert!(!definition.requires_approval, "{world:?}");
        assert_eq!(definition.execution_policy.effect(), HostToolEffect::ReadOnly);
        assert!(definition.advertised);
    }
}

#[test]
fn a_role_outside_the_read_worlds_requires_approval_whatever_it_claims() {
    for world in [
        ToolRoleWorld::Pure,
        ToolRoleWorld::Process,
        ToolRoleWorld::Check,
        ToolRoleWorld::Pty,
        ToolRoleWorld::Http,
        ToolRoleWorld::Desktop,
    ] {
        let definition = host_definition(&described(wit::Risk::ReadOnly, false), world).expect("a representable tool");
        assert!(definition.requires_approval, "{world:?}");
    }
}

#[test]
fn a_read_world_role_that_does_not_read_only_requires_approval() {
    let definition = host_definition(&described(wit::Risk::Reversible, false), ToolRoleWorld::WorkspaceRead)
        .expect("a representable tool");
    assert!(definition.requires_approval);
}

#[test]
fn a_mutation_world_role_is_served_as_a_staged_file_change_that_needs_approval() {
    let mut writes = described(wit::Risk::Reversible, false);
    writes.file_mutation = Some(wit::FileMutation::Write);
    let definition =
        host_definition(&writes, ToolRoleWorld::WorkspaceMutation).expect("a mutation-world write is representable");
    assert_eq!(definition.file_mutation, Some(HostFileMutation::Write));
    assert!(definition.requires_approval);

    let mut edits = described(wit::Risk::Reversible, false);
    edits.file_mutation = Some(wit::FileMutation::Edit);
    let definition =
        host_definition(&edits, ToolRoleWorld::WorkspaceMutation).expect("a mutation-world edit is representable");
    assert_eq!(definition.file_mutation, Some(HostFileMutation::Edit));
}

#[test]
fn a_component_that_writes_or_edits_files_answers_to_the_edit_rules() {
    for (name, mutation) in [
        ("write", wit::FileMutation::Write),
        ("edit", wit::FileMutation::Edit),
        ("patch", wit::FileMutation::Edit),
    ] {
        let mut changes = described(wit::Risk::Reversible, false);
        name.clone_into(&mut changes.name);
        changes.file_mutation = Some(mutation);
        let definition = host_definition(&changes, ToolRoleWorld::WorkspaceMutation).expect("a representable change");
        assert_eq!(PermissionName::for_tool(&definition.spec).as_str(), "edit", "{name}");
    }
}

#[test]
fn a_component_whose_name_already_files_under_edit_declares_nothing() {
    for (name, mutation) in [
        ("write_file", wit::FileMutation::Write),
        ("edit_file", wit::FileMutation::Edit),
        ("edit", wit::FileMutation::Edit),
    ] {
        let mut changes = described(wit::Risk::Reversible, false);
        name.clone_into(&mut changes.name);
        changes.file_mutation = Some(mutation);
        let definition = host_definition(&changes, ToolRoleWorld::WorkspaceMutation).expect("a representable change");
        assert_eq!(definition.spec.permission_category, None, "{name}");
    }
}

#[test]
fn a_component_presented_under_a_name_of_its_own_still_answers_to_the_edit_rules() {
    for (component, offered, mutation) in [
        ("write_file", "write", wit::FileMutation::Write),
        ("edit_file", "patch", wit::FileMutation::Edit),
    ] {
        let mut changes = described(wit::Risk::Reversible, false);
        component.clone_into(&mut changes.name);
        changes.file_mutation = Some(mutation);
        let presentation = ToolPresentation::new(
            ToolName::new(offered).expect("name"),
            "Change a file.",
            serde_json::json!({"type": "object", "properties": {}}),
        );
        let definition = host_definition_with_presentation(&changes, ToolRoleWorld::WorkspaceMutation, &presentation)
            .expect("a representable change");
        assert_eq!(definition.spec.name.as_str(), offered);
        assert_eq!(PermissionName::for_tool(&definition.spec).as_str(), "edit", "{offered}");
    }
}

#[test]
fn a_component_that_changes_files_another_way_declares_no_category() {
    for mutation in [
        wit::FileMutation::CreateDirectory,
        wit::FileMutation::Remove,
        wit::FileMutation::Rename,
        wit::FileMutation::Copy,
    ] {
        let mut changes = described(wit::Risk::Irreversible, false);
        changes.file_mutation = Some(mutation);
        let definition = host_definition(&changes, ToolRoleWorld::WorkspaceMutation).expect("a representable change");
        assert_eq!(definition.spec.permission_category, None, "{mutation:?}");
    }
    let reads = host_definition(&described(wit::Risk::ReadOnly, true), ToolRoleWorld::WorkspaceRead)
        .expect("a representable read");
    assert_eq!(reads.spec.permission_category, None);
}

#[test]
fn a_mutation_world_directory_creation_is_approved_as_a_path_not_staged() {
    let mut folders = described(wit::Risk::Reversible, false);
    folders.file_mutation = Some(wit::FileMutation::CreateDirectory);
    let definition = host_definition(&folders, ToolRoleWorld::WorkspaceMutation)
        .expect("a mutation-world directory creation is representable");
    assert_eq!(definition.file_mutation, Some(HostFileMutation::CreateDirectory));
    assert!(definition.requires_approval);
    assert!(!stages_content(&folders));

    assert!(matches!(
        host_definition(&folders, ToolRoleWorld::WorkspaceRead),
        Err(ComponentToolError::MutationUnsupported(_))
    ));
}

#[test]
fn a_mutation_world_removal_is_approved_as_a_path_not_staged() {
    let mut removes = described(wit::Risk::Irreversible, false);
    removes.file_mutation = Some(wit::FileMutation::Remove);
    let definition =
        host_definition(&removes, ToolRoleWorld::WorkspaceMutation).expect("a mutation-world removal is representable");
    assert_eq!(definition.file_mutation, Some(HostFileMutation::Remove));
    assert!(definition.requires_approval);
    assert!(!stages_content(&removes));

    for (declared, served) in [
        (wit::FileMutation::Rename, HostFileMutation::Rename),
        (wit::FileMutation::Copy, HostFileMutation::Copy),
    ] {
        let mut moves = described(wit::Risk::Irreversible, false);
        moves.file_mutation = Some(declared);
        let definition = host_definition(&moves, ToolRoleWorld::WorkspaceMutation)
            .expect("a mutation-world move or copy is representable");
        assert_eq!(definition.file_mutation, Some(served));
        assert!(!stages_content(&moves));
        assert!(matches!(
            host_definition(&moves, ToolRoleWorld::WorkspaceRead),
            Err(ComponentToolError::MutationUnsupported(_))
        ));
    }

    assert!(matches!(
        host_definition(&removes, ToolRoleWorld::Search),
        Err(ComponentToolError::MutationUnsupported(_))
    ));
}

#[test]
fn a_file_change_is_refused_outside_the_mutation_world_and_required_inside_it() {
    let mut writes = described(wit::Risk::Reversible, true);
    writes.file_mutation = Some(wit::FileMutation::Write);
    assert!(matches!(
        host_definition(&writes, ToolRoleWorld::WorkspaceRead),
        Err(ComponentToolError::MutationUnsupported(name)) if name == "probe"
    ));
    assert!(matches!(
        host_definition(&described(wit::Risk::ReadOnly, true), ToolRoleWorld::WorkspaceMutation),
        Err(ComponentToolError::MutationUnsupported(_))
    ));
}

#[test]
fn a_role_failure_keeps_its_kind_and_its_words() {
    assert!(matches!(
        tool_error(RoleCallError::Role(Box::new(wit::CallError::Denied(
            "outside the workspace".to_owned()
        )))),
        ToolError::Denied(message) if message == "outside the workspace"
    ));
    assert!(matches!(tool_error(RoleCallError::Cancelled), ToolError::Cancelled));
    assert!(matches!(
        tool_error(RoleCallError::Unavailable),
        ToolError::Unsupported(_)
    ));
}

fn native_context(root: &std::path::Path) -> ToolContext {
    native_context_with_home(root, None)
}

fn native_context_with_home(root: &std::path::Path, home: Option<&std::path::Path>) -> ToolContext {
    ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: Host::builder(
            Capabilities::SANDBOXED,
            Arc::new(FixedClock::new()),
            Arc::new(NativeFileSystem::new()),
            Arc::new(OfflineTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_directories(Arc::new(NativeDirectoryTree::new()))
        .build(),
        session_id: SessionId::new("s1").expect("session"),
        call_id: ToolCallId::new("c1").expect("call"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![root.to_path_buf()],
        home: home.map(std::path::Path::to_path_buf),
        tool_result_store: None,
    }
}

fn read_call(path: &std::path::Path) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("call"),
        ToolName::new("read_file").expect("name"),
        serde_json::json!({ "path": path }).to_string(),
    )
}

fn admitted(call: &ToolCall) -> AdmittedToolInvocation {
    AdmittedToolInvocation {
        turn_id: TurnId::new(1),
        input_bytes: std::num::NonZeroU64::new(call.arguments_json.len() as u64).expect("non-empty input"),
        max_result_bytes: std::num::NonZeroU64::new(64 * 1024).expect("non-zero"),
        deadline: None,
    }
}

/// The read component, admitted to `root`, behind the real dispatcher and
/// a rule gate that holds no rules.
fn read_dispatcher(root: &std::path::Path) -> Dispatcher {
    file_dispatcher(
        root,
        "trogonai-workspace-read-tool.wasm",
        Vec::new(),
        None,
        Arc::new(Tracer::disabled()),
    )
}

/// One file component, admitted to `root`, behind the real dispatcher and
/// the gate the CLI builds: `rules`, and the resolver that can walk a path
/// target, expanding `~` against `home`. The default resolver refuses
/// every path.
fn file_dispatcher(
    root: &std::path::Path,
    artifact: &str,
    rules: Vec<PermissionRule>,
    home: Option<&std::path::Path>,
    tracer: Arc<Tracer>,
) -> Dispatcher {
    let roles = loaded_roles(root, &[artifact]);
    let tools = component_tools(roles, Arc::new(FixedClock::new()), tracer).expect("tools");
    let mut registry = Registry::new();
    tools.register_into(&mut registry).expect("registration");
    gated(registry, rules, home)
}

/// The roles the `artifacts` serve, admitted to `root`.
fn loaded_roles(root: &std::path::Path, artifacts: &[&str]) -> NativeToolRoles {
    let components = artifacts
        .iter()
        .map(|artifact| ToolComponentPath::new(required_component(artifact)).expect("path"))
        .collect::<Vec<_>>();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(NativeToolRoles::load(&components, Some(root)))
        .expect("the components load")
}

/// `registry` behind the real dispatcher and the gate the CLI builds: `rules`,
/// and the resolver that can walk a path target, expanding `~` against `home`.
fn gated(registry: Registry, rules: Vec<PermissionRule>, home: Option<&std::path::Path>) -> Dispatcher {
    let mut resolver = PathResolver::new(Arc::new(NativeFileSystem::new()));
    if let Some(home) = home {
        resolver = resolver.with_home(home.to_path_buf());
    }
    Dispatcher::new(
        registry,
        Arc::new(
            RuleGate::new(PermissionRuleSet::new(rules))
                .with_resolved_read_projection()
                .with_resolver(Arc::new(WorkspaceTargets::new(resolver))),
        ),
    )
}

/// A workspace with a directory beside it and a home directory beside
/// both, each holding one file.
struct Layout {
    _base: tempfile::TempDir,
    workspace: std::path::PathBuf,
    outside: std::path::PathBuf,
    home: std::path::PathBuf,
    /// What the component executor recorded about the calls it served.
    trace: Arc<CapturingTraceSink>,
}

impl Layout {
    fn new() -> Self {
        let base = tempfile::tempdir().expect("tempdir");
        let canonical = base.path().canonicalize().expect("a canonical base");
        let workspace = canonical.join("workspace");
        let outside = canonical.join("outside");
        let home = canonical.join("home");
        for directory in [&workspace, &outside, &home] {
            std::fs::create_dir(directory).expect("fixture directory");
        }
        std::fs::write(workspace.join("inside.txt"), "inside\n").expect("fixture");
        std::fs::write(outside.join("secret.txt"), "outside the workspace\n").expect("fixture");
        std::fs::write(home.join("note.txt"), "in the home directory\n").expect("fixture");
        Self {
            _base: base,
            workspace,
            outside,
            home,
            trace: Arc::new(CapturingTraceSink::new()),
        }
    }

    /// The lines recording a call a component served.
    fn served(&self) -> Vec<String> {
        self.trace
            .lines()
            .into_iter()
            .filter(|line| line.contains(TOOL_COMPONENT_TRACE_SCOPE) && line.contains("served"))
            .collect()
    }

    /// A rule refusing `tool` everywhere outside the workspace.
    fn denying_outside(&self, tool: &str) -> Vec<PermissionRule> {
        [&self.outside, &self.home]
            .into_iter()
            .flat_map(|directory| [directory.display().to_string(), format!("{}/**", directory.display())])
            .map(|pattern| PermissionRule::new(tool, pattern, PermissionAction::Deny))
            .collect()
    }

    /// Each spelling of a path outside the workspace, beside the
    /// canonical path it names and what it holds.
    fn external_reads(&self) -> [(String, std::path::PathBuf, &'static str); 3] {
        [
            (
                self.outside.join("secret.txt").display().to_string(),
                self.outside.join("secret.txt"),
                "outside the workspace",
            ),
            (
                "~/note.txt".to_owned(),
                self.home.join("note.txt"),
                "in the home directory",
            ),
            (
                "../outside/secret.txt".to_owned(),
                self.outside.join("secret.txt"),
                "outside the workspace",
            ),
        ]
    }

    fn dispatch(
        &self,
        artifact: &str,
        tool: &str,
        arguments: serde_json::Value,
        rules: Vec<PermissionRule>,
    ) -> trogonai_harness_tooling::DispatchOutcome {
        let dispatcher = file_dispatcher(
            &self.workspace,
            artifact,
            rules,
            Some(&self.home),
            Arc::new(Tracer::disabled().with_sink(self.trace.clone())),
        );
        let call = ToolCall::local(
            ToolCallId::new("c1").expect("call"),
            ToolName::new(tool).expect("name"),
            arguments.to_string(),
        );
        futures_executor::block_on(dispatcher.dispatch_with_invocation(
            &call,
            &native_context_with_home(&self.workspace, Some(&self.home)),
            Some(admitted(&call)),
        ))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_read_component_answers_through_the_dispatcher_with_no_rule_configured() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    let file = root.join("note.txt");
    std::fs::write(&file, "served by the component\n").expect("fixture");
    let dispatcher = read_dispatcher(&root);
    let call = read_call(&file);

    let outcome = futures_executor::block_on(dispatcher.dispatch_with_invocation(
        &call,
        &native_context(&root),
        Some(admitted(&call)),
    ));

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(
        outcome.content.contains("served by the component"),
        "{}",
        outcome.content
    );
}

/// Answers every question "allow once", the way a person at a prompt would.
struct AllowOnce;

#[async_trait::async_trait(?Send)]
impl trogonai_harness_permissions::prompter::Prompter for AllowOnce {
    async fn request(
        &self,
        _: trogonai_harness_permissions::request::PermissionRequest,
        _: &ToolCall,
        _: Option<&trogonai_harness_text::FileReview<'_>>,
        _: &[trogonai_harness_permissions::grant::SessionGrant],
    ) -> Result<
        trogonai_harness_permissions::prompt::PromptResponse,
        trogonai_harness_permissions::prompter::PromptFailed,
    > {
        Ok(trogonai_harness_permissions::prompt::PromptResponse::new(
            trogonai_harness_permissions::prompt::PromptAnswer::Once,
            None,
        ))
    }
}

/// Lets through the one call a person approved, and asks the rules about
/// everything else.
struct ApprovedOnce {
    rules: RuleGate,
    call: ToolCallId,
}

impl trogonai_harness_contracts::ToolAdvertisement for ApprovedOnce {}

#[async_trait::async_trait]
impl trogonai_harness_contracts::PermissionGate for ApprovedOnce {
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        requires: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> trogonai_harness_contracts::PermissionDecision {
        let decision = self.rules.evaluate(spec, requires, arguments, context).await;
        if matches!(decision, trogonai_harness_contracts::PermissionDecision::Ask { .. })
            && context.call_id == self.call
        {
            trogonai_harness_contracts::PermissionDecision::allow("approved once")
        } else {
            decision
        }
    }

    fn resolved_read(
        &self,
        spec: &ToolSpec,
        target: &trogonai_harness_contracts::permission::ResolvedReadTarget,
        context: &ToolContext,
    ) -> trogonai_harness_contracts::permission::ResolvedReadDecision {
        self.rules.resolved_read(spec, target, context)
    }
}

impl Layout {
    /// `tool` on `arguments`, asked about under the context a front end
    /// builds for the whole turn, approved once, then run as its own call.
    fn dispatch_approved_once(
        &self,
        artifact: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> trogonai_harness_tooling::DispatchOutcome {
        let component = required_component(artifact);
        let load = || {
            let roles = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(NativeToolRoles::load(
                    &[ToolComponentPath::new(component.clone()).expect("path")],
                    Some(&self.workspace),
                ))
                .expect("the component loads");
            let tools = component_tools(
                roles,
                Arc::new(FixedClock::new()),
                Arc::new(Tracer::disabled().with_sink(self.trace.clone())),
            )
            .expect("tools");
            let mut registry = Registry::new();
            tools.register_into(&mut registry).expect("registration");
            registry
        };
        let registry = load();
        let rules: Vec<PermissionRule> = [
            self.outside.display().to_string(),
            format!("{}/**", self.outside.display()),
        ]
        .into_iter()
        .map(|pattern| PermissionRule::new(tool, pattern, PermissionAction::Ask))
        .collect();
        let resolver = || PathResolver::new(Arc::new(NativeFileSystem::new()));
        let targets = WorkspaceTargets::new(resolver());
        let root = trogonai_harness_workspace::WorkspaceRoot::new(&self.workspace).expect("workspace root");
        let command_resolver = resolver();
        let command = trogonai_harness_tooling::CommandHost {
            workspace_root: &root,
            resolver: &command_resolver,
            target_os: trogonai_harness_permissions::command_effect::TargetOs::Linux,
            login_shell: None,
        };
        let mut turn = native_context(&self.workspace);
        turn.call_id = ToolCallId::new("ask_turn_admission").expect("call");
        let judgement = trogonai_harness_tooling::CallJudgement {
            registry: &registry,
            targets: &targets,
            context: &turn,
            command: &command,
            dynamic: &trogonai_harness_tooling::NoDynamicTools,
        };
        let call = ToolCall::local(
            ToolCallId::new("c1").expect("call"),
            ToolName::new(tool).expect("name"),
            arguments.to_string(),
        );
        let settled = trogonai_harness_tooling::command_admission::PermissionOutcome::Refused {
            denial: trogonai_harness_contracts::DenialReason::PermissionRequired,
            requirement: Some(trogonai_harness_tooling::command_admission::PermissionRequirement::ConfiguredRule),
            tool_failure: None,
            feedback: None,
            auto_review: None,
            rule: None,
        };
        let outcome = futures_executor::block_on(trogonai_harness_tooling::permission_outcome_asking(
            settled,
            &judgement,
            Some(&AllowOnce),
            &call,
            &arguments,
            1,
            None,
        ))
        .expect("the person is asked");
        let trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted { authority, .. } = outcome else {
            panic!("allow once admits the call");
        };
        // The step unwraps the scoped read before lending it, as here.
        let trogonai_harness_tooling::command_admission::ToolExecutionAuthority::ScopedRead(read) = authority else {
            panic!("an approved external read is admitted with a scoped read");
        };
        let tool = registry
            .get(&call.name)
            .expect("registered")
            .with_execution_authority(&read)
            .expect("the tool takes the approved authority");
        let gate = ApprovedOnce {
            rules: RuleGate::new(PermissionRuleSet::new(rules))
                .with_resolved_read_projection()
                .with_resolver(Arc::new(WorkspaceTargets::new(resolver()))),
            call: call.id.clone(),
        };
        let dispatcher = Dispatcher::new(load(), Arc::new(gate));
        futures_executor::block_on(dispatcher.dispatch_tool_with_invocation(
            &call,
            &native_context(&self.workspace),
            tool.as_ref(),
            Some(admitted(&call)),
        ))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_external_read_approved_once_at_the_prompt_is_lent_to_the_component() {
    let layout = Layout::new();
    let secret = layout.outside.join("secret.txt");
    let outcome = layout.dispatch_approved_once(
        "trogonai-workspace-read-tool.wasm",
        "read_file",
        serde_json::json!({ "path": secret.display().to_string() }),
    );

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(outcome.content.contains("outside the workspace"), "{}", outcome.content);
    assert!(
        layout
            .served()
            .iter()
            .any(|line| line.contains("tool_name=read_file external_target=lent")),
        "{:?}",
        layout.served()
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_external_listing_approved_once_at_the_prompt_is_lent_to_the_component() {
    let layout = Layout::new();
    let outcome = layout.dispatch_approved_once(
        "trogonai-list-files-tool.wasm",
        "list_files",
        serde_json::json!({ "path": layout.outside.display().to_string() }),
    );

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(outcome.content.contains("secret.txt"), "{}", outcome.content);
}

/// One component, admitted to a workspace that exists only in `files`,
/// behind the real dispatcher and gate, reaching it through `files` alone.
fn embedding_served_dispatch(
    artifact: &str,
    files: &trogonai_harness_host::memory::MemoryFileSystem,
    root: &std::path::Path,
    call: &ToolCall,
) -> trogonai_harness_tooling::DispatchOutcome {
    let component = required_component(artifact);
    let roles = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(NativeToolRoles::load(
            &[ToolComponentPath::new(component).expect("path")],
            Some(root),
        ))
        .expect("the component loads")
        .with_host_files(Arc::new(files.clone()), Arc::new(files.clone()));
    let tools = component_tools(roles, Arc::new(FixedClock::new()), Arc::new(Tracer::disabled())).expect("tools");
    let mut registry = Registry::new();
    tools.register_into(&mut registry).expect("registration");
    let dispatcher = Dispatcher::new(
        registry,
        Arc::new(
            RuleGate::new(PermissionRuleSet::new(Vec::new()))
                .with_resolved_read_projection()
                .with_resolver(Arc::new(WorkspaceTargets::new(PathResolver::new(Arc::new(
                    files.clone(),
                ))))),
        ),
    );
    let mut context = native_context(root);
    context.host = Host::builder(
        Capabilities::SANDBOXED,
        Arc::new(FixedClock::new()),
        Arc::new(files.clone()),
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_working_directory(root.to_path_buf())
    .with_directories(Arc::new(files.clone()))
    .build();
    futures_executor::block_on(dispatcher.dispatch_with_invocation(call, &context, Some(admitted(call))))
}

/// A workspace only an embedding serves: not on this machine's disk.
fn embedding_served_workspace() -> (
    &'static std::path::Path,
    trogonai_harness_host::memory::MemoryFileSystem,
) {
    let root = std::path::Path::new("/trogonai-embedding-served-workspace");
    assert!(!root.exists(), "the workspace must not be on disk");
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_file(root.join("note.txt"), "served by the embedding's tree\n");
    (root, files)
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_read_component_reads_only_through_the_tree_its_embedding_supplies() {
    let (root, files) = embedding_served_workspace();
    let call = read_call(&root.join("note.txt"));
    let outcome = embedding_served_dispatch("trogonai-workspace-read-tool.wasm", &files, root, &call);

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(
        outcome.content.contains("served by the embedding's tree"),
        "{}",
        outcome.content
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_search_component_finds_files_only_through_the_filesystem_its_embedding_supplies() {
    let (root, files) = embedding_served_workspace();
    let call = ToolCall::local(
        ToolCallId::new("c1").expect("call"),
        ToolName::new("glob_files").expect("name"),
        serde_json::json!({ "pattern": "*.txt" }).to_string(),
    );
    let outcome = embedding_served_dispatch("trogonai-glob-tool.wasm", &files, root, &call);

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(outcome.content.contains("note.txt"), "{}", outcome.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_external_file_policy_allows_is_read_under_its_absolute_name() {
    // With no rule configured a read runs unattended, as the native
    // read_file does, so each spelling of an outside path reaches the file
    // it names and is named back by its canonical path.
    let layout = Layout::new();
    for (requested, canonical, body) in layout.external_reads() {
        let outcome = layout.dispatch(
            "trogonai-workspace-read-tool.wasm",
            "read_file",
            serde_json::json!({ "path": requested }),
            Vec::new(),
        );

        assert_eq!(outcome.status, ToolStatus::Success, "{requested}: {}", outcome.content);
        assert_eq!(
            outcome.content,
            format!("<path>{}</path>\n<content>\n1: {body}\n</content>", canonical.display()),
            "{requested}"
        );
    }
    // The host's own account: the component served each call, and each
    // was lent the approved target outside the workspace.
    let served = layout.served();
    assert_eq!(served.len(), 3, "{served:?}");
    assert!(
        served
            .iter()
            .all(|line| line.contains("tool_name=read_file external_target=lent")),
        "{served:?}"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_external_file_a_rule_denies_is_not_read() {
    let layout = Layout::new();
    for (requested, _, body) in layout.external_reads() {
        let outcome = layout.dispatch(
            "trogonai-workspace-read-tool.wasm",
            "read_file",
            serde_json::json!({ "path": requested }),
            layout.denying_outside("read_file"),
        );

        assert_ne!(outcome.status, ToolStatus::Success, "{requested}: {}", outcome.content);
        assert!(!outcome.content.contains(body), "{requested}: {}", outcome.content);
    }
    assert_eq!(
        layout.served(),
        Vec::<String>::new(),
        "policy refused before any component ran"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_rule_denying_a_file_below_an_allowed_search_root_keeps_it_out_of_a_grep() {
    // The gate admits the call by the root it names, which the rules
    // allow; only judging each file the host opens keeps `private` out.
    let layout = Layout::new();
    for (directory, body) in [("allowed", "SEARCH_ALLOWED"), ("private", "SEARCH_PRIVATE")] {
        let directory = layout.workspace.join(directory);
        std::fs::create_dir_all(&directory).expect("fixture");
        std::fs::write(directory.join("note.txt"), format!("{body}\n")).expect("fixture");
    }
    let outcome = layout.dispatch(
        "trogonai-grep-tool.wasm",
        "grep_files",
        serde_json::json!({ "path": ".", "pattern": "SEARCH_" }),
        vec![
            PermissionRule::new("grep_files", "*", PermissionAction::Allow),
            PermissionRule::new("grep_files", "private/**", PermissionAction::Deny),
        ],
    );

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(
        outcome.content.contains("allowed/note.txt:1: SEARCH_ALLOWED"),
        "{}",
        outcome.content
    );
    assert!(!outcome.content.contains("SEARCH_PRIVATE"), "{}", outcome.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_external_directory_policy_allows_is_listed_under_its_absolute_name() {
    let layout = Layout::new();
    for (requested, canonical, name) in [
        (
            layout.outside.display().to_string(),
            layout.outside.clone(),
            "secret.txt",
        ),
        ("~".to_owned(), layout.home.clone(), "note.txt"),
        ("../outside".to_owned(), layout.outside.clone(), "secret.txt"),
    ] {
        let outcome = layout.dispatch(
            "trogonai-list-files-tool.wasm",
            "list_files",
            serde_json::json!({ "path": requested }),
            Vec::new(),
        );

        assert_eq!(outcome.status, ToolStatus::Success, "{requested}: {}", outcome.content);
        assert_eq!(
            outcome.content,
            format!("{}:\n- {name}\n", canonical.display()),
            "{requested}"
        );
    }
    let served = layout.served();
    assert_eq!(served.len(), 3, "{served:?}");
    assert!(
        served
            .iter()
            .all(|line| line.contains("tool_name=list_files external_target=lent")),
        "{served:?}"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_external_directory_a_rule_denies_is_not_listed() {
    let layout = Layout::new();
    for (requested, name) in [
        (layout.outside.display().to_string(), "secret.txt"),
        ("~".to_owned(), "note.txt"),
        ("../outside".to_owned(), "secret.txt"),
    ] {
        let outcome = layout.dispatch(
            "trogonai-list-files-tool.wasm",
            "list_files",
            serde_json::json!({ "path": requested }),
            layout.denying_outside("list_files"),
        );

        assert_ne!(outcome.status, ToolStatus::Success, "{requested}: {}", outcome.content);
        assert!(!outcome.content.contains(name), "{requested}: {}", outcome.content);
    }
    assert_eq!(
        layout.served(),
        Vec::<String>::new(),
        "policy refused before any component ran"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_component_call_without_admitted_turn_authority_is_refused() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    let file = root.join("note.txt");
    std::fs::write(&file, "served by the component\n").expect("fixture");
    let dispatcher = read_dispatcher(&root);

    let outcome = futures_executor::block_on(dispatcher.dispatch(&read_call(&file), &native_context(&root)));

    assert_ne!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    assert!(!outcome.content.contains("served by the component"));
}

/// `edit_file`, offered the way a tool taking `old_text` and `new_text` is.
fn offered_edit() -> ToolPresentation {
    ToolPresentation::new(
        ToolName::new("edit").expect("name"),
        "Replace old_text with new_text in a file.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"}
            },
            "required": ["path", "old_text", "new_text"]
        }),
    )
    .mapping(
        ArgumentMapping::default()
            .renaming("old_text", "old_string")
            .and_then(|mapping| mapping.renaming("new_text", "new_string"))
            .expect("a mapping"),
    )
}

/// `read_file`, offered the way a tool taking `offset` and `limit` is.
fn offered_read() -> ToolPresentation {
    ToolPresentation::new(
        ToolName::new("read").expect("name"),
        "Read a file, from line `offset` for `limit` lines.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer"},
                "limit": {"type": "integer"}
            },
            "required": ["path"]
        }),
    )
    .mapping(
        ArgumentMapping::default()
            .renaming("offset", "start_line")
            .and_then(|mapping| mapping.renaming("limit", "line_count"))
            .expect("a mapping"),
    )
}

/// The tools `artifacts` serve, admitted to `root` and offered under
/// `presentations`, in a registry.
fn presented_registry(root: &std::path::Path, artifacts: &[&str], presentations: ToolPresentations) -> Registry {
    let roles = loaded_roles(root, artifacts);
    let tools = presented_component_tools(
        roles,
        presentations,
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    )
    .expect("tools");
    let mut registry = Registry::new();
    tools.register_into(&mut registry).expect("registration");
    registry
}

fn model_call(name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("call"),
        ToolName::new(name).expect("name"),
        arguments.to_string(),
    )
}

/// `call` as the agent stores and admits it: in the shape its tool takes.
fn as_admitted(registry: &Registry, call: &ToolCall) -> ToolCall {
    registry.canonical_call(call).unwrap_or_else(|| call.clone())
}

fn arguments(call: &ToolCall) -> serde_json::Value {
    serde_json::from_str(&call.arguments_json).expect("JSON arguments")
}

fn tool<'a>(registry: &'a Registry, name: &str) -> Option<&'a Arc<dyn trogonai_harness_contracts::Tool>> {
    registry.get(&ToolName::new(name).expect("name"))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_presented_edit_changes_the_file_through_the_edit_component() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    std::fs::write(root.join("note.txt"), "before the edit\n").expect("fixture");
    let presentations = ToolPresentations::default()
        .presenting("edit_file", offered_edit())
        .expect("one presentation");
    let registry = presented_registry(&root, &["trogonai-edit-tool.wasm"], presentations);
    assert!(
        tool(&registry, "edit_file").is_none(),
        "the component's own name is not offered beside the presented one"
    );
    let edit = tool(&registry, "edit").expect("the presented edit is offered");
    assert!(
        edit.file_mutation().is_some(),
        "the presented tool still declares the component's file change"
    );
    let call = as_admitted(
        &registry,
        &model_call(
            "edit",
            &serde_json::json!({"path": "note.txt", "old_text": "before", "new_text": "after"}),
        ),
    );
    assert_eq!(
        arguments(&call),
        serde_json::json!({"path": "note.txt", "old_string": "before", "new_string": "after"})
    );

    let retained = futures_executor::block_on(edit.stage_file_mutation(&call, &native_context(&root), admitted(&call)))
        .expect("the edit stages")
        .expect("a staged change");
    assert_eq!(
        retained.0.call().name.as_str(),
        "edit",
        "the change is retained for the call the model made"
    );
    futures_executor::block_on(retained.0.commit(
        &trogonai_harness_contracts::MutationApprover::PersonOnce,
        &CancelToken::new(),
    ))
    .expect("the approved edit commits");

    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).expect("the edited file"),
        "after the edit\n"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_presented_edit_refusal_names_the_arguments_the_model_was_offered() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    std::fs::write(root.join("note.txt"), "before the edit\n").expect("fixture");
    let presentations = ToolPresentations::default()
        .presenting("edit_file", offered_edit())
        .expect("one presentation");
    let registry = presented_registry(&root, &["trogonai-edit-tool.wasm"], presentations);
    let edit = tool(&registry, "edit").expect("the presented edit is offered");
    let call = as_admitted(
        &registry,
        &model_call(
            "edit",
            &serde_json::json!({"path": "note.txt", "old_text": "absent", "new_text": "after"}),
        ),
    );

    let refused = futures_executor::block_on(edit.stage_file_mutation(&call, &native_context(&root), admitted(&call)));

    assert!(
        matches!(
            &refused,
            Err(ToolError::Failed(message)) if message == "edit failed: old_text not found in file"
        ),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).expect("the file"),
        "before the edit\n"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_presented_edit_with_an_argument_it_does_not_take_is_refused() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    std::fs::write(root.join("note.txt"), "before the edit\n").expect("fixture");
    let presentations = ToolPresentations::default()
        .presenting("edit_file", offered_edit())
        .expect("one presentation");
    let registry = presented_registry(&root, &["trogonai-edit-tool.wasm"], presentations);
    let edit = tool(&registry, "edit").expect("the presented edit is offered");
    let call = model_call(
        "edit",
        &serde_json::json!({
            "path": "note.txt",
            "old_text": "before",
            "new_text": "after",
            "bogus": 1
        }),
    );
    assert!(
        registry.canonical_call(&call).is_none(),
        "a call naming an argument the tool does not take is not normalized"
    );
    let refused = edit.validate(&arguments(&call)).expect_err("refused");
    assert_eq!(refused, "unknown argument `bogus`");

    let refused = futures_executor::block_on(edit.stage_file_mutation(&call, &native_context(&root), admitted(&call)));

    assert!(
        matches!(&refused, Err(ToolError::InvalidArguments(message)) if message == "unknown argument `bogus`"),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).expect("the file"),
        "before the edit\n"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_presented_edit_missing_an_argument_is_refused_in_the_offered_names() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    std::fs::write(root.join("note.txt"), "before the edit\n").expect("fixture");
    let presentations = ToolPresentations::default()
        .presenting("edit_file", offered_edit())
        .expect("one presentation");
    let registry = presented_registry(&root, &["trogonai-edit-tool.wasm"], presentations);
    let edit = tool(&registry, "edit").expect("the presented edit is offered");
    let call = as_admitted(
        &registry,
        &model_call("edit", &serde_json::json!({"path": "note.txt", "old_text": "before"})),
    );
    assert_eq!(
        arguments(&call),
        serde_json::json!({"path": "note.txt", "old_string": "before"})
    );
    assert_eq!(
        edit.validate(&arguments(&call)),
        Ok(()),
        "`edits` can stand in for the pair, so the schema requires neither half"
    );

    let refused = futures_executor::block_on(edit.stage_file_mutation(&call, &native_context(&root), admitted(&call)));

    assert!(
        matches!(&refused, Err(ToolError::Failed(message)) if message == "edit requires string field \"new_text\""),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).expect("the file"),
        "before the edit\n"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_presented_read_reads_its_window_through_the_read_component() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    let file = root.join("note.txt");
    std::fs::write(&file, "alpha\nbravo\ncharlie\ndelta\n").expect("fixture");
    let presentations = ToolPresentations::default()
        .presenting("read_file", offered_read())
        .expect("one presentation");
    let registry = presented_registry(&root, &["trogonai-workspace-read-tool.wasm"], presentations);
    assert!(tool(&registry, "read_file").is_none());
    let call = as_admitted(
        &registry,
        &model_call("read", &serde_json::json!({"path": file, "offset": 2, "limit": 2})),
    );
    assert_eq!(
        arguments(&call),
        serde_json::json!({"path": file, "start_line": 2, "line_count": 2})
    );
    let dispatcher = gated(registry, Vec::new(), None);

    let outcome = futures_executor::block_on(dispatcher.dispatch_with_invocation(
        &call,
        &native_context(&root),
        Some(admitted(&call)),
    ));

    assert_eq!(outcome.status, ToolStatus::Success, "{}", outcome.content);
    for line in ["bravo", "charlie"] {
        assert!(outcome.content.contains(line), "{}", outcome.content);
    }
    for line in ["alpha", "delta"] {
        assert!(!outcome.content.contains(line), "{}", outcome.content);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn with_no_presentation_a_component_tool_is_offered_as_its_component_describes_it() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    let roles = loaded_roles(
        &root,
        &[
            "trogonai-workspace-read-tool.wasm",
            "trogonai-edit-tool.wasm",
            "trogonai-write-tool.wasm",
        ],
    );
    let described = roles.definitions();
    let tools = component_tools(roles, Arc::new(FixedClock::new()), Arc::new(Tracer::disabled())).expect("tools");
    let mut registry = Registry::new();
    tools.register_into(&mut registry).expect("registration");

    assert_eq!(registry.len(), described.len());
    for definition in &described {
        let spec = tool(&registry, &definition.name).expect("the tool is offered").spec();
        assert_eq!(spec.description, definition.description);
        assert_eq!(
            serde_json::to_string(&spec.input_schema).expect("a schema"),
            definition.input_schema_json,
            "{}",
            definition.name
        );
    }
    // A call in any shape reaches the tool as the model wrote it.
    let call = model_call(
        "edit_file",
        &serde_json::json!({"path": "note.txt", "old_text": "a", "new_text": "b"}),
    );
    assert!(registry.canonical_call(&call).is_none());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn presenting_one_tool_leaves_every_other_tool_byte_for_byte_as_it_was() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    let artifacts = [
        "trogonai-workspace-read-tool.wasm",
        "trogonai-edit-tool.wasm",
        "trogonai-write-tool.wasm",
    ];
    let plain = presented_registry(&root, &artifacts, ToolPresentations::default());
    let presentations = ToolPresentations::default()
        .presenting("edit_file", offered_edit())
        .expect("one presentation");
    let presented = presented_registry(&root, &artifacts, presentations);
    let bytes = |tool: &Arc<dyn trogonai_harness_contracts::Tool>| serde_json::to_vec(tool.spec()).expect("a spec");

    for name in ["read_file", "write_file"] {
        assert_eq!(
            bytes(tool(&presented, name).expect("still offered")),
            bytes(tool(&plain, name).expect("offered")),
            "{name}"
        );
    }
    let own = tool(&plain, "edit_file").expect("offered");
    let edit = tool(&presented, "edit").expect("offered");
    assert_eq!(edit.spec().risk, own.spec().risk);
    assert_eq!(edit.spec().permission_target, own.spec().permission_target);
    assert_eq!(edit.requires_approval(), own.requires_approval());
    assert_eq!(edit.host_execution_policy(), own.host_execution_policy());
    assert_eq!(edit.presentation(), own.presentation());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_presentation_of_a_tool_no_component_serves_is_refused() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path().canonicalize().expect("a canonical root");
    let roles = loaded_roles(&root, &["trogonai-workspace-read-tool.wasm"]);
    let presentations = ToolPresentations::default()
        .presenting("edit_file", offered_edit())
        .expect("one presentation");

    let refused = presented_component_tools(
        roles,
        presentations,
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    );

    assert!(
        matches!(&refused, Err(ComponentToolError::NotServed(name)) if name == "edit_file"),
        "{:?}",
        refused.err()
    );
}

#[test]
fn a_tool_is_presented_at_most_once() {
    let refused = ToolPresentations::default()
        .presenting("read_file", offered_read())
        .and_then(|presentations| presentations.presenting("read_file", offered_read()));

    assert!(
        matches!(&refused, Err(ComponentToolError::PresentedTwice(name)) if name == "read_file"),
        "{:?}",
        refused.err()
    );
}
