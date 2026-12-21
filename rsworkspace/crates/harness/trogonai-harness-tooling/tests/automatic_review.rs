#![allow(clippy::expect_used, clippy::panic)]

//! What an escalated call ends as, for each answer a reviewer can give.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    CapturedCommandHost, DenialReason, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};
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
use trogonai_harness_tooling::{AutomaticReview, CommandHost, Registry};
use trogonai_harness_types::{Message, ModelId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what admitting a call asks it.
struct Declared {
    spec: ToolSpec,
    commands: bool,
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
        }
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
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
}

/// A reviewer that always answers the same way, or never answers at all.
struct Answering(Option<Decision>);

#[async_trait]
impl AutomaticReviewer for Answering {
    async fn review<'a>(&self, _request: &ReviewRequest<'a>) -> Option<Verdict> {
        Some(Verdict {
            risk: Risk::Low,
            decision: self.0?,
            rationale: Rationale::parse("the person asked for the tests").expect("a rationale"),
        })
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("read_file", PermissionTarget::PathExisting),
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
            current_root_request: "Run the tests.",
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

fn call(name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_string(),
    )
}

/// What a call ends as, and everything the review wrote on the way.
fn reviewed(
    reviewer: Option<&dyn AutomaticReviewer>,
    tool: &str,
    arguments: &serde_json::Value,
    admitted: Option<ToolExecutionAuthority<'static>>,
) -> (PermissionOutcome<'static>, String) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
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
    let asked = call(tool, arguments);
    let turn = turn();
    let request = request(&turn);
    let admission = trogonai_harness_tooling::OrdinaryAdmission {
        registry: &registry,
        host: &host,
        review: &review,
        mode: trogonai_harness_contracts::PermissionMode::Auto,
        dynamic: false,
    };
    let outcome = block_on(review.outcome(
        &asked,
        arguments,
        &request,
        &admission,
        admitted,
        &trogonai_harness_host::CancelToken::new(),
    ));
    (outcome, sink.written())
}

fn command(reviewer: Option<&dyn AutomaticReviewer>) -> (PermissionOutcome<'static>, String) {
    reviewed(
        reviewer,
        "run_command",
        &serde_json::json!({ "command": "cargo test" }),
        None,
    )
}

struct PendingReviewer;

#[async_trait]
impl AutomaticReviewer for PendingReviewer {
    async fn review<'a>(&self, _: &ReviewRequest<'a>) -> Option<Verdict> {
        futures_util::future::pending().await
    }
}

#[test]
fn cancelling_a_turn_settles_its_pending_automatic_permission_gate() {
    let tracer = Tracer::disabled();
    let review = AutomaticReview {
        reviewer: Some(&PendingReviewer),
        tracer: &tracer,
    };
    let turn = turn();
    let request = request(&turn);
    let call = call("run_command", &serde_json::json!({"command": "cargo test"}));
    let cancel = trogonai_harness_host::CancelToken::new();
    let mut allowed = Box::pin(review.allowing(&call, &request, &cancel));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(allowed.as_mut().poll(&mut context).is_pending());
    cancel.cancel();
    match allowed.as_mut().poll(&mut context) {
        Poll::Ready(Err(outcome)) => {
            assert_eq!(outcome.denial_reason(), Some(DenialReason::AutoDenied));
            assert!(outcome.auto_review().is_none());
        }
        other => panic!("a cancelled permission gate must settle as a refusal: {other:?}"),
    }
}

#[test]
fn a_session_with_no_reviewer_refuses_without_asking_anybody() {
    let (outcome, written) = command(None);

    assert_eq!(outcome.denial_reason(), Some(DenialReason::AutoDenied));
    assert!(outcome.auto_review().is_none());
    assert!(written.contains("reason=reviewer_unavailable"), "{written}");
    assert!(written.contains("fallback=agent_replan"), "{written}");
}

#[test]
fn a_reviewer_that_produces_no_answer_is_the_same_refusal_as_having_none() {
    let (outcome, written) = command(Some(&Answering(None)));

    assert_eq!(outcome.denial_reason(), Some(DenialReason::AutoDenied));
    assert!(outcome.auto_review().is_none());
    assert!(written.contains("fallback_reason=invalid_or_unavailable"), "{written}");
    assert!(written.contains("recovery=agent_replan"), "{written}");
}

#[test]
fn a_reviewer_that_says_caution_refuses_and_keeps_the_verdict() {
    let (outcome, written) = command(Some(&Answering(Some(Decision::Caution))));

    assert_eq!(outcome.denial_reason(), Some(DenialReason::AutoDenied));
    assert_eq!(
        outcome.auto_review().map(|verdict| verdict.decision),
        Some(Decision::Caution)
    );
    assert!(written.contains("decision=caution"), "{written}");
}

#[test]
fn an_allowed_command_may_be_carried_by_a_shell_on_the_reviewers_authority() {
    let (outcome, _) = command(Some(&Answering(Some(Decision::Clear))));

    let Some(ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, fingerprint })) =
        outcome.execution_authority()
    else {
        panic!("an allowed command is admitted as a shell request");
    };
    assert_eq!(*source, ShellAuthorizationSource::AutoClassifier);
    assert_eq!(fingerprint.context().command, "cargo test");
}

#[test]
fn an_allowed_call_carries_no_human_approval() {
    let (outcome, _) = command(Some(&Answering(Some(Decision::Clear))));

    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::None);
    assert_eq!(
        outcome.auto_review().map(|verdict| verdict.decision),
        Some(Decision::Clear)
    );
}

#[test]
fn an_allowed_call_that_runs_no_command_is_admitted_as_itself() {
    let (outcome, _) = reviewed(
        Some(&Answering(Some(Decision::Clear))),
        "read_file",
        &serde_json::json!({ "path": "note.txt" }),
        None,
    );

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
}

#[test]
fn a_call_admitted_as_something_already_settled_is_not_settled_again() {
    let (outcome, _) = reviewed(
        Some(&Answering(Some(Decision::Clear))),
        "run_command",
        &serde_json::json!({ "command": "cargo test" }),
        Some(ToolExecutionAuthority::Ordinary),
    );

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
    assert_eq!(
        outcome.auto_review().map(|verdict| verdict.decision),
        Some(Decision::Clear)
    );
}

#[test]
fn a_command_whose_directory_went_away_is_refused_rather_than_admitted() {
    let (outcome, _) = reviewed(
        Some(&Answering(Some(Decision::Clear))),
        "run_command",
        &serde_json::json!({ "command": "cargo test", "cwd": "gone" }),
        None,
    );

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PermissionRequired));
}

#[test]
fn a_review_is_announced_before_it_is_answered() {
    let (_, written) = command(Some(&Answering(Some(Decision::Clear))));

    assert!(
        written.contains("event=auto_review_start tool_name=run_command action_kind=command"),
        "{written}"
    );
    assert!(written.contains("call_id=q-call"), "{written}");
    assert!(written.contains("execution_started=false"), "{written}");
}
