#![allow(clippy::expect_used, clippy::panic)]

//! Which rung of the ladder settles a call that is not a file mutation.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    ApprovalPolicy, CapturedCommandHost, DenialReason, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::auto_review::AutomaticReviewer;
use trogonai_harness_permissions::classification::{
    Action, CommandAction, Decision, ProvenBindings, Rationale, ReviewOrigin, ReviewRequest, ReviewTurnContext, Risk,
    Verdict,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_tooling::command_admission::{
    CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome, ShellAuthorizationSource,
    ToolExecutionAuthority,
};
use trogonai_harness_tooling::{AutomaticReview, CommandHost, OrdinaryAdmission, Registry};
use trogonai_harness_types::{Message, ModelId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what the ladder asks it.
struct Declared {
    spec: ToolSpec,
    host: Option<CapturedCommandHost>,
    approval: bool,
    reads_only: bool,
    policy: ApprovalPolicy,
}

impl Declared {
    fn new(name: &str) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            host: None,
            approval: false,
            reads_only: false,
            policy: ApprovalPolicy::Standard,
        }
    }

    const fn running_commands(mut self, host: CapturedCommandHost) -> Self {
        self.spec.permission_target = PermissionTarget::CommandCwd;
        self.host = Some(host);
        self
    }

    const fn needing_approval(mut self) -> Self {
        self.approval = true;
        self
    }

    const fn reading_only(mut self) -> Self {
        self.reads_only = true;
        self
    }

    const fn only_a_person_may_settle(mut self) -> Self {
        self.policy = ApprovalPolicy::AskOnly;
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
        self.host.is_some()
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        self.host.unwrap_or(CapturedCommandHost::Native)
    }

    fn requires_approval(&self) -> bool {
        self.approval
    }

    fn approval_policy(&self) -> ApprovalPolicy {
        self.policy
    }

    fn call_reads_only(&self, _arguments: &serde_json::Value) -> bool {
        self.reads_only
    }
}

/// A reviewer that always allows, so the last rung is visible when reached.
struct Allowing;

#[async_trait]
impl AutomaticReviewer for Allowing {
    async fn review<'a>(&self, _request: &ReviewRequest<'a>) -> Option<Verdict> {
        Some(Verdict {
            risk: Risk::Low,
            decision: Decision::Clear,
            rationale: Rationale::parse("the person asked for it").expect("a rationale"),
        })
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command").running_commands(CapturedCommandHost::Native),
        Declared::new("browser_command").running_commands(CapturedCommandHost::WorkspaceClean),
        Declared::new("read_file").reading_only(),
        Declared::new("web_search").needing_approval(),
        Declared::new("plain"),
        Declared::new("ask_only").only_a_person_may_settle().needing_approval(),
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
        .with_file("/w/note.txt", "one\n")
}

struct Turn {
    pending: Message,
    model: ModelId,
    id: ToolCallId,
    targets: CallTargets,
}

fn turn() -> Turn {
    Turn {
        pending: Message::assistant(None, Vec::new()),
        model: ModelId::new("openai/gpt-5").expect("a static model"),
        id: ToolCallId::new("q-call").expect("a static call id"),
        targets: CallTargets::one(TargetRole::Target, CallTarget::new("/w")),
    }
}

fn request(turn: &Turn) -> ReviewRequest<'_> {
    ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &turn.model,
            pending_assistant: &turn.pending,
            target_call_id: &turn.id,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: "Do the thing.",
            calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        targets: &turn.targets,
        action: Action::Command(CommandAction {
            command: "cargo test",
            resolved_cwd: "/w",
            background: false,
            target_os: TargetOs::MacOs,
        }),
        prior_tool_results: PriorToolResults::default(),
    }
}

/// What the ladder settles a call as, with everything a rung might need.
fn settled(
    tool: &str,
    arguments: &serde_json::Value,
    mode: PermissionMode,
    dynamic: bool,
    reviewer: Option<&dyn AutomaticReviewer>,
    with_request: bool,
) -> PermissionOutcome<'static> {
    let tracer = Tracer::disabled();
    let review = AutomaticReview {
        reviewer,
        tracer: &tracer,
    };
    let registry = registry();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let ladder = OrdinaryAdmission {
        registry: &registry,
        host: &host,
        review: &review,
        mode,
        dynamic,
    };
    let call = ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new(tool).expect("a static tool name"),
        arguments.to_string(),
    );
    let turn = turn();
    let request = request(&turn);
    block_on(ladder.outcome(
        &call,
        arguments,
        with_request.then_some(&request),
        &trogonai_harness_host::CancelToken::new(),
    ))
}

fn automatic(tool: &str, arguments: &serde_json::Value) -> PermissionOutcome<'static> {
    settled(tool, arguments, PermissionMode::Auto, false, Some(&Allowing), true)
}

#[test]
fn a_command_that_only_reads_may_run_as_the_pipeline_it_planned() {
    let outcome = automatic("browser_command", &serde_json::json!({ "command": "pwd" }));

    let Some(ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::DirectOnly(fingerprint))) =
        outcome.execution_authority()
    else {
        panic!("a read-only command needs no shell and no reviewer");
    };
    assert_eq!(fingerprint.context().command, "pwd");
    assert!(outcome.auto_review().is_none());
}

#[test]
fn a_command_that_writes_falls_through_to_the_reviewer() {
    let outcome = automatic(
        "browser_command",
        &serde_json::json!({ "command": "touch created.txt" }),
    );

    let Some(ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, .. })) =
        outcome.execution_authority()
    else {
        panic!("a writing command is settled by the reviewer or not at all");
    };
    assert_eq!(*source, ShellAuthorizationSource::AutoClassifier);
}

#[test]
fn a_tool_only_a_person_may_settle_is_admitted_unattended_and_asked_about_otherwise() {
    let unattended = automatic("ask_only", &serde_json::json!({}));
    assert!(matches!(
        unattended.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
    assert_eq!(unattended.human_approval(), HumanApprovalProvenance::None);

    let attended = settled(
        "ask_only",
        &serde_json::json!({}),
        PermissionMode::Ask,
        false,
        Some(&Allowing),
        true,
    );
    assert_eq!(attended.denial_reason(), Some(DenialReason::PermissionRequired));
}

#[test]
fn a_call_that_only_reads_is_settled_without_a_reviewer() {
    let outcome = settled(
        "read_file",
        &serde_json::json!({ "path": "note.txt" }),
        PermissionMode::Auto,
        false,
        None,
        true,
    );

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
}

#[test]
fn a_tool_whose_contract_asks_for_no_approval_is_settled_in_any_mode() {
    for mode in [PermissionMode::Auto, PermissionMode::Ask] {
        let outcome = settled("plain", &serde_json::json!({}), mode, false, None, true);

        assert!(
            matches!(outcome.execution_authority(), Some(ToolExecutionAuthority::Ordinary)),
            "{mode:?}"
        );
    }
}

#[test]
fn a_tool_that_asks_for_approval_reaches_the_reviewer_only_unattended() {
    let unattended = automatic("web_search", &serde_json::json!({ "query": "trogonai" }));
    assert_eq!(
        unattended.auto_review().map(|verdict| verdict.decision),
        Some(Decision::Clear)
    );

    let attended = settled(
        "web_search",
        &serde_json::json!({ "query": "trogonai" }),
        PermissionMode::Ask,
        false,
        Some(&Allowing),
        true,
    );
    assert_eq!(attended.denial_reason(), Some(DenialReason::PermissionRequired));
}

#[test]
fn a_tool_that_arrived_over_a_protocol_never_settles_itself() {
    let outcome = settled(
        "search_docs",
        &serde_json::json!({ "query": "trogonai" }),
        PermissionMode::Auto,
        true,
        Some(&Allowing),
        true,
    );

    assert_eq!(
        outcome.auto_review().map(|verdict| verdict.decision),
        Some(Decision::Clear)
    );
}

#[test]
fn a_call_with_no_turn_to_review_it_on_is_refused_as_though_review_were_off() {
    let outcome = settled(
        "web_search",
        &serde_json::json!({ "query": "trogonai" }),
        PermissionMode::Auto,
        false,
        Some(&Allowing),
        false,
    );

    assert_eq!(outcome.denial_reason(), Some(DenialReason::AutoDenied));
    assert!(outcome.auto_review().is_none());
}
