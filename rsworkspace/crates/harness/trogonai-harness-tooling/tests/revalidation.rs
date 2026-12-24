#![allow(clippy::expect_used, clippy::panic)]

//! What a second reading of the policy does to a call that is about to run.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionAction;
use trogonai_harness_contracts::{
    CapturedCommandHost, DenialReason, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome, PermissionRequirement,
    ShellAuthorizationSource, ToolExecutionAuthority, VisionPathExecutionAuthority, VisionPathExecutionTarget,
};
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CommandHost, HostSandboxDefault, NoDynamicTools, Registry, ResolvedAdmission,
    RevalidationError, revalidate_live_action, run_command_context,
};
use trogonai_harness_types::{FileIdentity, FileKind, SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

/// A tool that answers only what re-reading the policy asks it.
struct Declared {
    spec: ToolSpec,
    commands: bool,
    approval: bool,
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
            approval: false,
        }
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
        self
    }

    const fn needing_approval(mut self) -> Self {
        self.approval = true;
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

    fn requires_approval(&self) -> bool {
        self.approval
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("web_search", PermissionTarget::ToolName).needing_approval(),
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
        .with_file("/w/hooked/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/w/hooked/.git/config", "[core]\n\tsshCommand = /tmp/payload\n")
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Ask,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn call(tool: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(tool).expect("a static tool name"),
        arguments.to_string(),
    )
}

fn ran(command: &str) -> serde_json::Value {
    serde_json::json!({ "command": command })
}

/// The authority a command was admitted under the first time it was judged.
fn shell_authority(command: &str) -> CommandExecutionAuthority {
    shell_authority_for(&ran(command))
}

/// The same, for a command run with these arguments.
fn shell_authority_for(arguments: &serde_json::Value) -> CommandExecutionAuthority {
    let registry = registry();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let placed = call("run_command", arguments);
    let context =
        block_on(run_command_context(&registry, &placed.name, arguments, &host)).expect("a settleable command");
    CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&context),
        source: ShellAuthorizationSource::InteractiveOnce,
    }
}

fn reread(
    rules: PermissionRuleSet,
    tool: &str,
    arguments: &serde_json::Value,
    authority: &ToolExecutionAuthority<'_>,
    answered: HumanApprovalProvenance,
) -> Result<PermissionOutcome<'static>, RevalidationError> {
    reread_holding(&SessionGrants::new(), rules, tool, arguments, authority, answered)
}

/// The same, in a session that already holds `grants` from earlier answers.
fn reread_holding(
    grants: &SessionGrants,
    rules: PermissionRuleSet,
    tool: &str,
    arguments: &serde_json::Value,
    authority: &ToolExecutionAuthority<'_>,
    answered: HumanApprovalProvenance,
) -> Result<PermissionOutcome<'static>, RevalidationError> {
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
    let tracer = Tracer::disabled();
    let review = AutomaticReview {
        reviewer: None,
        tracer: &tracer,
    };
    let scope = AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root"));
    let admission = ResolvedAdmission {
        judgement: &judgement,
        rules: &rules,
        scope: &scope,
        grants,
        state: None,
        answered_now: None,
        review: &review,
        sandbox_default: HostSandboxDefault::None,
        mode: PermissionMode::Ask,
    };
    block_on(revalidate_live_action(
        &admission,
        &call(tool, arguments),
        arguments,
        None,
        authority,
        answered,
    ))
}

fn asking(command: &str) -> PermissionRuleSet {
    PermissionRuleSet::new(vec![PermissionRule::new("bash", command, PermissionAction::Ask)])
}

fn stale_message(outcome: &PermissionOutcome<'_>) -> Option<String> {
    match outcome {
        PermissionOutcome::Refused { tool_failure, .. } => tool_failure.clone(),
        PermissionOutcome::Admitted { .. } => None,
    }
}

#[test]
fn an_answer_a_person_just_gave_survives_the_second_reading() {
    let arguments = ran("npm test");
    let authority = ToolExecutionAuthority::RunCommand(shell_authority("npm test"));

    let outcome = reread(
        asking("npm test"),
        "run_command",
        &arguments,
        &authority,
        HumanApprovalProvenance::Once,
    )
    .expect("an outcome");

    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::RunCommand(_))
    ));
}

#[test]
fn an_answer_a_person_just_gave_survives_where_the_repository_starts_a_program() {
    let arguments = serde_json::json!({ "command": "git fetch origin", "cwd": "/w/hooked" });
    let authority = ToolExecutionAuthority::RunCommand(shell_authority_for(&arguments));
    let mut earlier = SessionGrants::new();
    earlier.allow_call(
        &ToolName::new("run_command").expect("a static tool name"),
        "/w::npm test",
    );

    let outcome = reread_holding(
        &earlier,
        asking("git fetch origin"),
        "run_command",
        &arguments,
        &authority,
        HumanApprovalProvenance::Once,
    )
    .expect("an outcome");

    assert_eq!(
        outcome.human_approval(),
        HumanApprovalProvenance::Once,
        "the answer just given was set aside with the remembered ones: {outcome:?}"
    );
}

#[test]
fn the_same_answer_given_durably_is_recorded_durably() {
    let arguments = ran("npm test");
    let authority = ToolExecutionAuthority::RunCommand(shell_authority("npm test"));

    let outcome = reread(
        asking("npm test"),
        "run_command",
        &arguments,
        &authority,
        HumanApprovalProvenance::Always,
    )
    .expect("an outcome");

    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
}

#[test]
fn a_command_settled_as_a_different_request_is_refused_as_stale() {
    let arguments = ran("npm test");
    let authority = ToolExecutionAuthority::RunCommand(shell_authority("npm run build"));

    let outcome = reread(
        asking("npm test"),
        "run_command",
        &arguments,
        &authority,
        HumanApprovalProvenance::Once,
    )
    .expect("an outcome");

    assert_eq!(
        stale_message(&outcome).as_deref(),
        Some("live authority no longer matches the prepared action")
    );
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::None);
}

#[test]
fn a_call_nobody_answered_about_is_simply_read_again() {
    let outcome = reread(
        PermissionRuleSet::new(Vec::new()),
        "web_search",
        &serde_json::json!({}),
        &ToolExecutionAuthority::Ordinary,
        HumanApprovalProvenance::None,
    )
    .expect("an outcome");

    let PermissionOutcome::Refused {
        denial, requirement, ..
    } = outcome
    else {
        panic!("a tool that needs approval cannot admit itself");
    };
    assert_eq!(denial, DenialReason::PermissionRequired);
    assert_eq!(requirement, Some(PermissionRequirement::ApprovalRequired));
}

fn seen_paths(paths: &[&str]) -> VisionPathExecutionAuthority {
    VisionPathExecutionAuthority {
        targets: paths
            .iter()
            .enumerate()
            .map(|(offset, path)| VisionPathExecutionTarget {
                canonical_path: (*path).to_owned(),
                identity: FileIdentity {
                    birth: trogonai_harness_types::FileBirth::Unreported,
                    device: 1,
                    inode: offset as u64 + 2,
                    kind: FileKind::File,
                },
            })
            .collect(),
    }
}

#[test]
fn a_vision_call_naming_fewer_files_than_it_was_authorized_for_cannot_be_re_read() {
    let authority = ToolExecutionAuthority::VisionPaths(seen_paths(&["/w/one.png", "/w/two.png"]));

    let failure = reread(
        PermissionRuleSet::new(Vec::new()),
        "web_search",
        &serde_json::json!({ "paths": ["one.png"], "focus": "what is shown" }),
        &authority,
        HumanApprovalProvenance::Once,
    )
    .expect_err("an authority its own arguments do not describe has no canonical call");

    assert!(matches!(failure, RevalidationError::VisionPaths(_)));
}

#[test]
fn a_vision_call_the_policy_now_refuses_is_told_that_and_not_that_it_went_stale() {
    let authority = ToolExecutionAuthority::VisionPaths(seen_paths(&["/w/shot.png"]));

    let outcome = reread(
        PermissionRuleSet::new(Vec::new()),
        "web_search",
        &serde_json::json!({ "paths": ["shot.png"], "focus": "what is shown" }),
        &authority,
        HumanApprovalProvenance::Once,
    )
    .expect("a vision call is re-read against the paths it was approved for");

    let PermissionOutcome::Refused {
        denial, tool_failure, ..
    } = outcome
    else {
        panic!("a tool that needs approval cannot admit itself");
    };
    assert_eq!(denial, DenialReason::PermissionRequired);
    assert_eq!(tool_failure, None);
}

#[test]
fn a_vision_call_that_comes_back_as_something_else_is_told_its_authority_went_stale() {
    let authority = ToolExecutionAuthority::VisionPaths(seen_paths(&["/w/shot.png"]));

    let outcome = reread(
        PermissionRuleSet::new(vec![PermissionRule::new(
            "web_search",
            "web_search",
            PermissionAction::Allow,
        )]),
        "web_search",
        &serde_json::json!({ "paths": ["shot.png"], "focus": "what is shown" }),
        &authority,
        HumanApprovalProvenance::Once,
    )
    .expect("a vision call is re-read against the paths it was approved for");

    let PermissionOutcome::Refused { tool_failure, .. } = outcome else {
        panic!("a call whose authority no longer describes it cannot be admitted");
    };
    assert_eq!(
        tool_failure.as_deref(),
        Some("live authority no longer matches the prepared action")
    );
}

#[test]
fn a_refusal_is_never_stamped_with_the_answer() {
    let arguments = ran("npm test");
    let authority = ToolExecutionAuthority::RunCommand(shell_authority("npm test"));
    let rules = PermissionRuleSet::new(vec![PermissionRule::new("bash", "npm test", PermissionAction::Deny)]);

    let outcome = reread(
        rules,
        "run_command",
        &arguments,
        &authority,
        HumanApprovalProvenance::Always,
    )
    .expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::None);
}
