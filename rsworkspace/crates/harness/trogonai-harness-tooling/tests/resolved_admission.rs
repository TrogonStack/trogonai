#![allow(clippy::expect_used, clippy::panic)]

//! Which rung of the whole ladder settles a call, and what it settles it as.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::permission::PermissionAction;
use trogonai_harness_contracts::{
    CapturedCommandHost, DenialReason, FileMutationTool, PermissionMode, PermissionTarget, Tool, ToolContext,
    ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::auto_review::AutomaticReviewer;
use trogonai_harness_permissions::classification::{
    Decision, Rationale, ReviewOrigin, ReviewRequest, ReviewTurnContext, Risk, Verdict,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::review_calls::ReviewCalls;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, SessionPermissions, SetRule,
};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::{
    CommandExecutionAuthority, PermissionOutcome, PermissionRequirement, ShellAuthorizationSource,
    ToolExecutionAuthority,
};
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CallSubject, CommandHost, HostSandboxDefault, NoDynamicTools, Registry,
    ResolvedAdmission, ResolvedAdmissionError, call_rule_key, run_command_context,
};
use trogonai_harness_types::{Message, ModelId, SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

/// The change to a file a tool declares its calls make.
#[derive(Clone, Copy)]
enum Change {
    Write,
    Edit,
}

/// A tool that answers only what the ladder asks it.
struct Declared {
    spec: ToolSpec,
    commands: bool,
    approval: bool,
    makes_a_directory: bool,
    change: Option<Change>,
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
            makes_a_directory: false,
            change: None,
        }
    }

    const fn declaring(mut self, change: Change) -> Self {
        self.change = Some(change);
        self
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
        self
    }

    const fn needing_approval(mut self) -> Self {
        self.approval = true;
        self
    }

    const fn making_a_directory(mut self) -> Self {
        self.makes_a_directory = true;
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

    fn created_directory(&self, arguments: &serde_json::Value) -> Option<String> {
        if !self.makes_a_directory {
            return None;
        }
        Some(arguments.get("path")?.as_str()?.to_owned())
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.change.map(|_| self as &dyn FileMutationTool)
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
        match self.change {
            Some(Change::Write) => Ok(MutationInput::Write {
                path: text("path")?,
                content: text("content")?,
            }),
            Some(Change::Edit) => Ok(MutationInput::Edit {
                path: text("path")?,
                old_string: text("old_string")?,
                new_string: text("new_string")?,
            }),
            None => Err(ToolError::InvalidArguments("this tool changes no file".to_owned())),
        }
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("create_folder", PermissionTarget::PathCreateParent).making_a_directory(),
        Declared::new("semantic_search", PermissionTarget::PathExisting),
        Declared::new("read_file", PermissionTarget::PathExisting),
        Declared::new("web_search", PermissionTarget::ToolName).needing_approval(),
        Declared::new("write_file", PermissionTarget::PathCreateParent).declaring(Change::Write),
        Declared::new("patch_file", PermissionTarget::PathExisting).declaring(Change::Edit),
        Declared::new("edit_file", PermissionTarget::PathExisting),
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
        .with_directory("/elsewhere")
        .with_file("/elsewhere/note.txt", "")
        .with_file("/w/src/lib.rs", "")
        .with_file("/w/.env", "")
        .with_file("/w/.env.example", "")
        .with_file("/home/u/.ssh/config", "")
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
        mode: PermissionMode::Auto,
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

/// Everything a run of the ladder is varied by.
struct Setup {
    rules: PermissionRuleSet,
    grants: SessionGrants,
    state: Option<SessionPermissions>,
    sandbox: HostSandboxDefault,
    mode: PermissionMode,
    reviewer: Option<Decision>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            state: None,
            sandbox: HostSandboxDefault::None,
            mode: PermissionMode::Ask,
            reviewer: None,
        }
    }
}

impl Setup {
    fn ruled(mut self, permission: &str, pattern: &str, action: PermissionAction) -> Self {
        self.rules = PermissionRuleSet::new(vec![PermissionRule::new(permission, pattern, action)]);
        self
    }

    const fn in_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

    const fn reviewed_as(mut self, decision: Decision) -> Self {
        self.reviewer = Some(decision);
        self
    }
}

fn settled(
    setup: &Setup,
    tool: &str,
    arguments: &serde_json::Value,
) -> Result<PermissionOutcome<'static>, ResolvedAdmissionError> {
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
    let reviewer = setup.reviewer.map(Answering);
    let review = AutomaticReview {
        reviewer: reviewer.as_ref().map(|reviewer| reviewer as &dyn AutomaticReviewer),
        tracer: &tracer,
    };
    let pending = Message::assistant(None, Vec::new());
    let model = ModelId::new("openai/gpt-5").expect("a static model");
    let call_id = ToolCallId::new("c1").expect("a static call id");
    let review_turn = ReviewTurnContext {
        model: &model,
        pending_assistant: &pending,
        target_call_id: &call_id,
        origin: ReviewOrigin::Root,
        review_attempt_available: true,
        trusted_root_context: "",
        current_turn_untrusted_messages: &[],
        current_root_request: "Fix the bug.",
        calls: ReviewCalls::unrecorded(),
    };
    let scope = AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root"));
    let ladder = ResolvedAdmission {
        judgement: &judgement,
        rules: &setup.rules,
        scope: &scope,
        grants: &setup.grants,
        state: setup.state.as_ref(),
        answered_now: None,
        review: &review,
        sandbox_default: setup.sandbox,
        mode: setup.mode,
    };
    block_on(ladder.outcome(&call(tool, arguments), arguments, Some(review_turn)))
}

/// A reviewer that always gives the same answer.
struct Answering(Decision);

#[async_trait]
impl AutomaticReviewer for Answering {
    async fn review<'a>(&self, _request: &ReviewRequest<'a>) -> Option<Verdict> {
        Some(Verdict {
            risk: Risk::Low,
            decision: self.0,
            rationale: Rationale::parse("the person asked for the fix").expect("a rationale"),
        })
    }
}

/// A session holding one answer about the command this test runs.
fn answered(arguments: &serde_json::Value, decision: ConfirmedDecision) -> SessionPermissions {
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
    let key = call_rule_key(&placed, CallSubject::Command(&context)).expect("a keyable call");
    let event = ConfirmedRuleEvent::Set(SetRule {
        key,
        display_identity: DisplayIdentity::new(b"npm test").expect("a display identity"),
        decision,
        expected_generation: None,
    });
    match SessionPermissions::new().apply(&event) {
        trogonai_harness_permissions::session_state::ApplyOutcome::Applied(state) => state,
        other => panic!("the answer was not recorded: {:?}", other.status()),
    }
}

fn shell_source(outcome: &PermissionOutcome<'_>) -> ShellAuthorizationSource {
    let Some(ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, .. })) =
        outcome.execution_authority()
    else {
        panic!("the command was not admitted as a shell command");
    };
    *source
}

fn npm() -> serde_json::Value {
    serde_json::json!({ "command": "npm test" })
}

#[test]
fn a_name_nothing_answers_to_is_admitted_as_itself() {
    let outcome = settled(&Setup::default(), "made_up", &serde_json::json!({})).expect("an outcome");

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
}

#[test]
fn a_change_to_a_file_is_admitted_as_its_change_and_not_here() {
    let failure = settled(
        &Setup::default(),
        "write_file",
        &serde_json::json!({ "path": "note.txt", "content": "one" }),
    )
    .expect_err("a write goes down the prepared-change ladder");

    assert!(matches!(failure, ResolvedAdmissionError::FileMutationNotPrepared));
}

#[test]
fn a_tool_declaring_an_edit_under_another_name_is_admitted_as_its_change_and_not_here() {
    let failure = settled(
        &Setup::default(),
        "patch_file",
        &serde_json::json!({ "path": "src/lib.rs", "old_string": "a", "new_string": "b" }),
    )
    .expect_err("a declared edit goes down the prepared-change ladder");

    assert!(matches!(failure, ResolvedAdmissionError::FileMutationNotPrepared));
}

#[test]
fn a_tool_named_like_a_change_without_declaring_one_is_admitted_as_an_ordinary_call() {
    let outcome = settled(
        &Setup::default(),
        "edit_file",
        &serde_json::json!({ "path": "src/lib.rs", "old_string": "a", "new_string": "b" }),
    )
    .expect("an undeclared tool is judged by its target");

    assert!(!matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::FileMutation(_))
    ));
}

#[test]
fn yolo_carries_a_command_on_its_own_authority() {
    let outcome = settled(&Setup::default().in_mode(PermissionMode::Yolo), "run_command", &npm()).expect("an outcome");

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::Yolo);
}

#[test]
fn a_rule_written_the_way_a_person_writes_one_settles_a_command() {
    let outcome = settled(
        &Setup::default().ruled("bash", "npm test", PermissionAction::Allow),
        "run_command",
        &npm(),
    )
    .expect("an outcome");

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::ConfiguredRule);
}

#[test]
fn a_rule_that_refuses_a_command_refuses_it_here() {
    let outcome = settled(
        &Setup::default().ruled("bash", "npm test", PermissionAction::Deny),
        "run_command",
        &npm(),
    )
    .expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
}

#[test]
fn a_rule_that_refuses_a_command_is_named_with_its_fix() {
    let setup = Setup {
        rules: PermissionRuleSet::new(vec![
            PermissionRule::new("bash", "npm test", PermissionAction::Deny).with_fix("Run mise run test instead."),
        ]),
        ..Setup::default()
    };

    let outcome = settled(&setup, "run_command", &npm()).expect("an outcome");

    let PermissionOutcome::Refused { rule: Some(rule), .. } = outcome else {
        panic!("the rule should refuse the command and be named");
    };
    assert_eq!(rule.rule(), "bash: npm test");
    assert_eq!(rule.fix(), Some("Run mise run test instead."));
}

#[test]
fn a_rule_that_says_to_ask_says_so_when_nobody_can_be_asked() {
    let outcome = settled(
        &Setup::default().ruled("bash", "npm test", PermissionAction::Ask),
        "run_command",
        &npm(),
    )
    .expect("an outcome");

    let PermissionOutcome::Refused {
        denial, requirement, ..
    } = outcome
    else {
        panic!("a rule that says to ask cannot admit on its own");
    };
    assert_eq!(denial, DenialReason::PermissionRequired);
    assert_eq!(requirement, Some(PermissionRequirement::ConfiguredRule));
}

fn granted_npm(setup: &mut Setup) {
    granted(setup, &npm());
}

/// A session that answered "always" about the command these arguments run.
fn granted(setup: &mut Setup, arguments: &serde_json::Value) {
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
    let target = format!(
        "{}::{}",
        context.resolved_cwd,
        context.environment.permission_identity(&context.command).as_str()
    );
    setup.grants.allow_call(&placed.name, &target);
}

#[test]
fn an_approval_already_given_settles_what_a_rule_would_ask_about() {
    let mut setup = Setup::default().ruled("bash", "npm test", PermissionAction::Ask);
    granted_npm(&mut setup);

    let outcome = settled(&setup, "run_command", &npm()).expect("an outcome");

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::SessionGrant);
}

#[test]
fn no_earlier_approval_covers_a_command_that_reloads_the_startup_files() {
    let mut setup = Setup::default().ruled("bash", "npm test", PermissionAction::Ask);
    granted_npm(&mut setup);
    let reload = serde_json::json!({ "command": "npm test", "reload": true });

    let outcome = settled(&setup, "run_command", &reload).expect("an outcome");

    let PermissionOutcome::Refused { requirement, .. } = outcome else {
        panic!("a remembered approval must not carry a reload");
    };
    assert_eq!(requirement, Some(PermissionRequirement::ConfiguredRule));
}

#[test]
fn an_answer_this_session_already_gave_settles_the_call_again() {
    let arguments = npm();
    let setup = Setup {
        state: Some(answered(&arguments, ConfirmedDecision::Allow)),
        ..Setup::default()
    };

    let outcome = settled(&setup, "run_command", &arguments).expect("an outcome");

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::SessionState);
}

/// A fetch in a repository whose git config starts an ssh command.
fn fetch_in(cwd: &str) -> serde_json::Value {
    serde_json::json!({ "command": "git fetch origin", "cwd": cwd })
}

#[test]
fn an_approval_already_given_still_covers_a_fetch_where_the_repository_runs_nothing() {
    let arguments = fetch_in("/w");
    let mut setup = Setup::default();
    granted(&mut setup, &arguments);

    let outcome = settled(&setup, "run_command", &arguments).expect("an outcome");

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::SessionGrant);
}

#[test]
fn no_earlier_approval_covers_a_fetch_whose_repository_starts_a_program() {
    let arguments = fetch_in("/w/hooked");
    let mut setup = Setup::default();
    granted(&mut setup, &arguments);

    let outcome = settled(&setup, "run_command", &arguments).expect("an outcome");

    assert!(
        asks_a_person(&outcome),
        "a remembered approval must not cover what the repository runs: {outcome:?}"
    );
}

#[test]
fn no_earlier_answer_covers_a_fetch_whose_repository_starts_a_program() {
    let arguments = fetch_in("/w/hooked");
    let setup = Setup {
        state: Some(answered(&arguments, ConfirmedDecision::Allow)),
        ..Setup::default()
    };

    let outcome = settled(&setup, "run_command", &arguments).expect("an outcome");

    assert!(
        asks_a_person(&outcome),
        "a remembered answer must not cover what the repository runs: {outcome:?}"
    );
}

#[test]
fn no_approval_given_where_the_repository_ran_nothing_covers_git_named_by_a_variable() {
    let command = "GIT=git; \"$GIT\" fetch origin";
    let mut setup = Setup::default();
    granted(&mut setup, &serde_json::json!({ "command": command, "cwd": "/w" }));
    let elsewhere = serde_json::json!({ "command": command, "cwd": "/w/hooked" });

    let outcome = settled(&setup, "run_command", &elsewhere).expect("an outcome");

    assert!(
        asks_a_person(&outcome),
        "a remembered approval must not cover a git it cannot see: {outcome:?}"
    );
}

#[test]
fn an_earlier_refusal_still_refuses_a_fetch_whose_repository_starts_a_program() {
    let arguments = fetch_in("/w/hooked");
    let setup = Setup {
        state: Some(answered(&arguments, ConfirmedDecision::Deny)),
        ..Setup::default()
    };

    let outcome = settled(&setup, "run_command", &arguments).expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
}

#[test]
fn an_answer_this_session_already_gave_can_also_refuse() {
    let arguments = npm();
    let setup = Setup {
        state: Some(answered(&arguments, ConfirmedDecision::Deny)),
        ..Setup::default()
    };

    let outcome = settled(&setup, "run_command", &arguments).expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
}

#[test]
fn a_host_that_sandboxes_every_command_carries_one_nothing_else_settled() {
    let setup = Setup {
        sandbox: HostSandboxDefault::AllowSandboxed,
        ..Setup::default()
    };

    let outcome = settled(&setup, "run_command", &npm()).expect("an outcome");

    assert_eq!(shell_source(&outcome), ShellAuthorizationSource::JsHost);
}

#[test]
fn a_directory_is_made_unattended_when_the_session_runs_itself() {
    let outcome = settled(
        &Setup::default().in_mode(PermissionMode::Auto),
        "create_folder",
        &serde_json::json!({ "path": "build" }),
    )
    .expect("an outcome");

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
}

#[test]
fn a_call_nothing_settled_says_what_would_unblock_it() {
    let outcome = settled(&Setup::default(), "web_search", &serde_json::json!({})).expect("an outcome");

    let PermissionOutcome::Refused {
        denial, requirement, ..
    } = outcome
    else {
        panic!("a tool that needs approval cannot admit itself");
    };
    assert_eq!(denial, DenialReason::PermissionRequired);
    assert_eq!(requirement, Some(PermissionRequirement::ApprovalRequired));
}

#[test]
fn a_search_that_reaches_outside_the_workspace_is_refused_outright() {
    let outcome = settled(
        &Setup::default(),
        "semantic_search",
        &serde_json::json!({ "path": "/elsewhere/note.txt" }),
    )
    .expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
}

#[test]
fn a_command_in_a_directory_that_is_not_there_tells_the_model_which_directory() {
    let outcome = settled(
        &Setup::default(),
        "run_command",
        &serde_json::json!({ "command": "pwd", "cwd": "/tmp/calqtest" }),
    )
    .expect("a directory the model named wrong is the model's to fix, not a failure to decide");

    let PermissionOutcome::Refused { tool_failure, .. } = outcome else {
        panic!("a command with nowhere to run cannot be admitted");
    };
    assert_eq!(tool_failure.as_deref(), Some("Path not found: /tmp/calqtest"));
}

fn read(path: &str) -> serde_json::Value {
    serde_json::json!({ "path": path })
}

fn admitted(outcome: &PermissionOutcome<'_>) -> bool {
    matches!(outcome, PermissionOutcome::Admitted { .. })
}

fn asks_a_person(outcome: &PermissionOutcome<'_>) -> bool {
    matches!(
        outcome,
        PermissionOutcome::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ApprovalRequired),
            ..
        }
    )
}

#[test]
fn a_read_inside_the_workspace_needs_nobody() {
    let outcome = settled(&Setup::default(), "read_file", &read("src/lib.rs")).expect("an outcome");

    assert!(admitted(&outcome));
}

#[test]
fn a_read_outside_the_workspace_asks_a_person() {
    let outcome = settled(&Setup::default(), "read_file", &read("/elsewhere/note.txt")).expect("an outcome");

    assert!(asks_a_person(&outcome));
}

#[test]
fn a_read_outside_the_workspace_goes_to_the_reviewer_when_the_session_runs_itself() {
    let allowed = settled(
        &Setup::default()
            .in_mode(PermissionMode::Auto)
            .reviewed_as(Decision::Clear),
        "read_file",
        &read("/elsewhere/note.txt"),
    )
    .expect("an outcome");
    let refused = settled(
        &Setup::default()
            .in_mode(PermissionMode::Auto)
            .reviewed_as(Decision::Caution),
        "read_file",
        &read("/elsewhere/note.txt"),
    )
    .expect("an outcome");

    assert!(admitted(&allowed));
    assert!(!admitted(&refused));
}

#[test]
fn a_read_of_a_credential_file_asks_a_person_even_past_a_willing_reviewer() {
    let outcome = settled(
        &Setup::default()
            .in_mode(PermissionMode::Auto)
            .reviewed_as(Decision::Clear),
        "read_file",
        &read("/home/u/.ssh/config"),
    )
    .expect("an outcome");

    assert!(asks_a_person(&outcome));
}

#[test]
fn a_secrets_file_in_the_workspace_asks_a_person_but_its_template_does_not() {
    let secret = settled(&Setup::default(), "read_file", &read(".env")).expect("an outcome");
    let template = settled(&Setup::default(), "read_file", &read(".env.example")).expect("an outcome");

    assert!(asks_a_person(&secret));
    assert!(admitted(&template));
}

#[test]
fn a_rule_a_person_wrote_still_admits_a_credential_read() {
    let outcome = settled(
        &Setup::default().ruled("read", "/home/u/.ssh/**", PermissionAction::Allow),
        "read_file",
        &read("/home/u/.ssh/config"),
    )
    .expect("an outcome");

    assert!(admitted(&outcome));
}
