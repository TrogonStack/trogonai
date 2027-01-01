use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    FileMutationTool, PermissionAction, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolRisk,
    ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::approval_policy::{
    ApprovalContext, ApprovalDecisionPolicy, ApprovalOrigin, ApprovalPolicyDecision,
};
use trogonai_harness_permissions::auto_review::AutomaticReviewer;
use trogonai_harness_permissions::classification::{Decision, Rationale, ReviewRequest, Risk, Verdict};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_permissions::prompter::{PromptFailedError, Prompter};
use trogonai_harness_permissions::request::PermissionRequest;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, SessionPermissions, SetRule,
};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome,
    ShellAuthorizationSource, ToolExecutionAuthority,
};
use trogonai_harness_tooling::mutation_call::prepare_file_mutation_call;
use trogonai_harness_tooling::mutation_permission::prepared_file_mutation_permission;
use trogonai_harness_tooling::permission_identity::{CallSubject, call_rule_key};
use trogonai_harness_tooling::tool_admission::CallAdmission;
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CommandHost, HostSandboxDefault, NoDynamicTools, Registry, ResolvedAdmission,
    ordinary_outcome, shell_outcome,
};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use crate::runtime_deps::GrantPropagation;
use crate::step_run::{CallChange, CallPermission};
use crate::tool_admission::PermissionRequestFailedError;
use crate::tool_contracts::LivePermissionRevalidation;

use super::{TurnCallPermission, approval_origin, restore_feedback};

/// A tool that only ever reads a path, the way `read_file` does.
struct ReadFile {
    spec: ToolSpec,
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for ReadFile {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, ToolError> {
        Ok(trogonai_harness_contracts::ToolOutcome::text(""))
    }
}

/// A tool that replaces a file's contents, the way `write_file` does.
struct WriteFile {
    spec: ToolSpec,
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for WriteFile {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, ToolError> {
        Ok(trogonai_harness_contracts::ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for WriteFile {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let read = |key: &str| -> Result<String, ToolError> {
            arguments
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{key} is required")))
        };
        Ok(MutationInput::Write {
            path: read("path")?,
            content: read("content")?,
        })
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WriteFile {
            spec: ToolSpec {
                name: name("write_file"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::PathCreateParent,
                risk: ToolRisk::Irreversible,
                permission_category: None,
            },
        }))
        .expect("a distinct name");
    registry
        .register(Arc::new(ReadFile {
            spec: ToolSpec {
                name: name("read_file"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::PathExisting,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
        }))
        .expect("a distinct name");
    registry
        .register(Arc::new(trogonai_harness_tools::MemoryTool::new()))
        .expect("a distinct name");
    registry
}

/// A propagation sink that only counts what it was told.
#[derive(Default)]
struct CountingPropagation {
    retained: std::sync::Mutex<usize>,
}

#[async_trait::async_trait(?Send)]
impl GrantPropagation for CountingPropagation {
    async fn retain(&self, _grant: &trogonai_harness_permissions::grant::SessionGrant) {
        *self.retained.lock().expect("uncontended in a test") += 1;
    }

    async fn announce(&self, _grant: &trogonai_harness_permissions::grant::SessionGrant) {}
}

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn a_call(raw: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        name(raw),
        arguments.to_owned(),
    )
}

/// Everything one turn's admission is read against, minus the borrows a
/// test has to hold itself.
struct Bench {
    context: ToolContext,
    registry: Registry,
    targets: WorkspaceTargets,
    resolver: PathResolver,
    root: WorkspaceRoot,
    scope: AccessScope,
    tracer: Tracer,
    files: Arc<MemoryFileSystem>,
    rules: PermissionRuleSet,
    state: Option<SessionPermissions>,
    propagation: CountingPropagation,
}

impl Bench {
    fn new() -> Self {
        let files = Arc::new(MemoryFileSystem::new().with_directory("/w").with_file("/w/a", "hi"));
        Self {
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(MemoryFileSystem::new().with_directory("/w").with_file("/w/a", "hi")),
                session_id: SessionId::new("s1").expect("a static session id"),
                call_id: ToolCallId::new("c1").expect("a static call id"),
                mode: PermissionMode::Auto,
                workspace_roots: vec![PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            registry: registry(),
            targets: WorkspaceTargets::new(PathResolver::new(Arc::clone(&files) as Arc<_>)),
            resolver: PathResolver::new(Arc::clone(&files) as Arc<_>),
            files,
            root: WorkspaceRoot::new("/w").expect("an absolute root"),
            scope: AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root")),
            tracer: Tracer::disabled(),
            rules: PermissionRuleSet::new(Vec::new()),
            state: Some(SessionPermissions::new()),
            propagation: CountingPropagation::default(),
        }
    }

    /// The permission seam, built and handed to `body` while everything it
    /// borrows is still alive.
    fn with_seam<T>(&self, mode: PermissionMode, body: impl FnOnce(&TurnCallPermission<'_>) -> T) -> T {
        self.with_reviewed_seam(mode, None, body)
    }

    /// The same seam, with `reviewer` as its automatic reviewer.
    fn with_reviewed_seam<T>(
        &self,
        mode: PermissionMode,
        reviewer: Option<&dyn AutomaticReviewer>,
        body: impl FnOnce(&TurnCallPermission<'_>) -> T,
    ) -> T {
        self.with_policy(mode, reviewer, None, body)
    }

    /// The same seam, with optional automatic review and approval policy.
    fn with_policy<T>(
        &self,
        mode: PermissionMode,
        reviewer: Option<&dyn AutomaticReviewer>,
        policy: Option<&dyn ApprovalDecisionPolicy>,
        body: impl FnOnce(&TurnCallPermission<'_>) -> T,
    ) -> T {
        let command = CommandHost {
            workspace_root: &self.root,
            resolver: &self.resolver,
            target_os: TargetOs::MacOs,
            login_shell: Some(Path::new("/bin/zsh")),
        };
        let judgement = CallJudgement {
            registry: &self.registry,
            targets: &self.targets,
            context: &self.context,
            command: &command,
            dynamic: &NoDynamicTools,
        };
        let review = AutomaticReview {
            reviewer,
            tracer: &self.tracer,
        };
        let seam = TurnCallPermission::new(
            &judgement,
            &self.rules,
            &self.scope,
            self.state.as_ref(),
            &review,
            HostSandboxDefault::None,
            mode,
            SessionGrants::new(),
            &self.propagation,
            &self.tracer,
            trogonai_harness_host::trace::TraceContext::default(),
        );
        let seam = match policy {
            Some(policy) => seam.with_approval_policy(policy),
            None => seam,
        };
        body(&seam)
    }
}

/// A reviewer that answers every call the same way, or not at all, and
/// counts how often it was asked.
struct Reviewing {
    decision: Option<Decision>,
    asked: std::sync::atomic::AtomicUsize,
}

impl Reviewing {
    fn answering(decision: Option<Decision>) -> Self {
        Self {
            decision,
            asked: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl AutomaticReviewer for Reviewing {
    async fn review<'a>(&self, _request: &ReviewRequest<'a>) -> Option<Verdict> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(Verdict {
            risk: Risk::Low,
            decision: self.decision?,
            rationale: Rationale::parse("the person asked for it").expect("a rationale"),
        })
    }
}

/// A reviewer that answers from a scripted sequence, counting every question.
struct SequenceReviewing {
    decisions: std::sync::Mutex<std::collections::VecDeque<Option<Decision>>>,
    asked: std::sync::atomic::AtomicUsize,
}

impl SequenceReviewing {
    fn new(decisions: impl IntoIterator<Item = Option<Decision>>) -> Self {
        Self {
            decisions: std::sync::Mutex::new(decisions.into_iter().collect()),
            asked: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl AutomaticReviewer for SequenceReviewing {
    async fn review<'a>(&self, _request: &ReviewRequest<'a>) -> Option<Verdict> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let decision = self
            .decisions
            .lock()
            .expect("uncontended in a test")
            .pop_front()
            .flatten()?;
        Some(Verdict {
            risk: Risk::Low,
            decision,
            rationale: Rationale::parse("scripted review").expect("a rationale"),
        })
    }
}

struct DefaultApprovalPolicy;

impl ApprovalDecisionPolicy for DefaultApprovalPolicy {}

struct RevalidateRememberedWrite;

impl ApprovalDecisionPolicy for RevalidateRememberedWrite {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.tool_risk == Some(ToolRisk::Irreversible)
            && context.mode == PermissionMode::Auto
            && context.origin == ApprovalOrigin::RememberedDecision
            && !context.revalidated
        {
            ApprovalPolicyDecision::Revalidate
        } else {
            ApprovalPolicyDecision::Accept
        }
    }
}

/// Escalates admitted effects that can change state, leaving read-only calls alone.
struct EscalateRiskyEffects;

impl ApprovalDecisionPolicy for EscalateRiskyEffects {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.tool_risk.is_some_and(|risk| !risk.is_auto_approvable()) {
            ApprovalPolicyDecision::Escalate
        } else {
            ApprovalPolicyDecision::Accept
        }
    }
}

/// Revalidates an admission that came from an automatic review.
struct RevalidateAutomaticReview;

impl ApprovalDecisionPolicy for RevalidateAutomaticReview {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.origin == ApprovalOrigin::AutomaticReview && !context.revalidated {
            ApprovalPolicyDecision::Revalidate
        } else {
            ApprovalPolicyDecision::Accept
        }
    }
}

/// Revalidates every admitted decision once.
struct RevalidateAll;

impl ApprovalDecisionPolicy for RevalidateAll {
    fn decide(&self, _context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        ApprovalPolicyDecision::Revalidate
    }
}

/// Escalates a risky effect admitted by a configured rule.
struct EscalateConfiguredRule;

impl ApprovalDecisionPolicy for EscalateConfiguredRule {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.origin == ApprovalOrigin::ConfiguredRule
            && context.tool_risk.is_some_and(|risk| !risk.is_auto_approvable())
        {
            ApprovalPolicyDecision::Escalate
        } else {
            ApprovalPolicyDecision::Accept
        }
    }
}

/// A `memory` save: a real tool that needs approval and does not only read,
/// so in automatic mode nothing but a reviewer or a person settles it.
fn a_memory_save() -> ToolCall {
    a_call("memory", r#"{"action":"save","fact":"the build uses mise"}"#)
}

/// What a decision came to, as far as these tests read it.
#[derive(Debug, PartialEq, Eq)]
struct Decided {
    denial: Option<DenialReason>,
    human_approval: HumanApprovalProvenance,
    verdict: Option<Decision>,
}

/// What `call` is decided as in automatic mode, with `reviewer` asked
/// against the turn that requested it when `reviewed` is set.
fn decided_in_auto(reviewer: &Reviewing, call: &ToolCall, reviewed: bool) -> Decided {
    decided_in_auto_with_policy(reviewer, None, call, reviewed)
}

/// What `call` is decided as with an automatic reviewer and an optional approval policy.
fn decided_in_auto_with_policy(
    reviewer: &dyn AutomaticReviewer,
    policy: Option<&dyn ApprovalDecisionPolicy>,
    call: &ToolCall,
    reviewed: bool,
) -> Decided {
    let model = trogonai_harness_types::ModelId::new("openai/gpt-5").expect("a model id");
    let pending = trogonai_harness_types::Message::Assistant {
        content: None,
        tool_calls: vec![call.clone()],
        provider_replay: None,
        standalone_response: false,
    };
    // Built the way step dispatch builds it for a call.
    let turn = crate::review_turn::StepReviewTurn {
        root: crate::review_turn::tests::ROOT,
        model: &model,
        messages: std::slice::from_ref(&pending),
    }
    .for_call(call)
    .expect("the pending message asked for the call");
    let bench = Bench::new();
    bench.with_policy(PermissionMode::Auto, Some(reviewer), policy, |seam| {
        let unchanged = CallChange::none();
        futures_executor::block_on(seam.decide(call, &unchanged, None, None, reviewed.then_some(turn)))
            .map(|outcome| Decided {
                denial: outcome.denial_reason(),
                human_approval: outcome.human_approval(),
                verdict: outcome.auto_review().map(|verdict| verdict.decision),
            })
            .expect("the ladder always answers, refusal included")
    })
}

#[test]
fn a_clear_review_admits_an_escalated_call_without_asking_anyone() {
    let reviewer = Reviewing::answering(Some(Decision::Clear));
    let decided = decided_in_auto(&reviewer, &a_memory_save(), true);

    assert_eq!(
        decided,
        Decided {
            denial: None,
            human_approval: HumanApprovalProvenance::None,
            verdict: Some(Decision::Clear),
        }
    );
    assert_eq!(reviewer.asked(), 1);
}

#[test]
fn a_caution_review_leaves_the_call_for_a_person_and_keeps_the_verdict() {
    let reviewer = Reviewing::answering(Some(Decision::Caution));
    let decided = decided_in_auto(&reviewer, &a_memory_save(), true);

    assert_eq!(decided.denial, Some(DenialReason::PermissionRequired));
    assert_eq!(decided.verdict, Some(Decision::Caution));
    assert_eq!(reviewer.asked(), 1);
}

#[test]
fn an_unanswered_review_leaves_the_call_for_a_person() {
    let reviewer = Reviewing::answering(None);
    let decided = decided_in_auto(&reviewer, &a_memory_save(), true);

    assert_eq!(decided.denial, Some(DenialReason::PermissionRequired));
    assert_eq!(decided.verdict, None);
    assert_eq!(reviewer.asked(), 1);
}

#[test]
fn a_call_with_no_review_turn_is_never_put_to_the_reviewer() {
    let reviewer = Reviewing::answering(Some(Decision::Clear));
    let decided = decided_in_auto(&reviewer, &a_memory_save(), false);

    assert_eq!(decided.denial, Some(DenialReason::PermissionRequired));
    assert_eq!(reviewer.asked(), 0);
}

#[test]
fn a_call_settled_before_review_never_reaches_the_reviewer() {
    let reviewer = Reviewing::answering(Some(Decision::Caution));
    let decided = decided_in_auto(&reviewer, &a_call("memory", r#"{"action":"list"}"#), true);

    assert_eq!(decided.denial, None);
    assert_eq!(reviewer.asked(), 0);
}

/// The property this file exists for: a call the ladder admits in Yolo
/// mode reaches [`trogonai_harness_tooling::ResolvedAdmission::outcome`] through the
/// exact composition the step loop drives -- not a double standing in for
/// it, the real ladder, asked through [`CallPermission::decide`].
#[test]
fn a_call_reaches_the_real_admission_ladder_through_decide() {
    let bench = Bench::new();
    bench.with_seam(PermissionMode::Yolo, |seam| {
        let unchanged = CallChange::none();
        let outcome = futures_executor::block_on(seam.decide(
            &a_call("read_file", r#"{"path":"/w/a"}"#),
            &unchanged,
            None,
            None,
            None,
        ));

        let admitted = outcome.expect("Yolo admits a registered call unasked");
        assert!(
            admitted.execution_authority().is_some(),
            "an admitted call carries its authority"
        );
    });
}

/// The claim under test: on the shared ladder both `ask` and ACP route every `write_file`
/// call through (`TurnCallPermission::decide`, `change.prepared()` set), a call with no
/// rule, no grant, no prior confirmation, and the shipped default `PermissionMode::Auto`
/// is admitted unasked. This test pins that decision, using the real `write_file`
/// component the CLI serves, the real ladder, and a filesystem shared with preparation.
/// That such an admitted write then lands is the component's own claim, proven end to end
/// by `mutation_tool_component.rs`'s
/// `a_safe_auto_model_write_is_served_by_the_role_without_a_question`. If this assertion
/// ever fails, `may_bypass_auto_review` has been narrowed; update this test to describe the
/// new boundary rather than reverting it to expect a denial.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_default_mode_write_file_with_no_rule_or_grant_is_admitted_without_a_person() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let mut registry = Registry::new();
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &["write_file"],
            Path::new("/w"),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "write_file is a component; run mise run harness:components"
    );

    let resolver = PathResolver::new(Arc::new(files.clone()) as Arc<_>);
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone()) as Arc<_>));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let scope = AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root"));
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files.clone()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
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
    let propagation = CountingPropagation::default();
    let rules = PermissionRuleSet::new(Vec::new());

    let preparer = FileTargetPreparer::new(Arc::new(files.clone()) as Arc<_>);
    let call = ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        name("write_file"),
        r#"{"path":"/w/new_file.txt","content":"hello"}"#.to_owned(),
    );
    let prepared = futures_executor::block_on(prepare_file_mutation_call(&registry, &preparer, &root, &call))
        .expect("write_file prepares against a workspace path");
    let change = CallChange::of(Some(Box::new(prepared)));

    let seam = TurnCallPermission::new(
        &judgement,
        &rules,
        &scope,
        None,
        &review,
        HostSandboxDefault::None,
        PermissionMode::Auto,
        SessionGrants::new(),
        &propagation,
        &tracer,
        trogonai_harness_host::trace::TraceContext::default(),
    );

    let outcome = futures_executor::block_on(seam.decide(&call, &change, None, None, None))
        .expect("the ladder always answers, refusal included");

    assert!(
        !outcome.is_denied(),
        "may_bypass_auto_review should admit a first write to a workspace-scoped path \
             under Auto with no rule and no grant (authority: {:?}); if this now denies, \
             the auto-review bypass has been narrowed -- update this test to describe the \
             new boundary rather than reverting it to expect a denial",
        outcome.execution_authority()
    );
}

/// `memory` has no reference counterpart to diverge from, but it is a real, shipped tool
/// whose own `requires_approval()` answers `true` (`trogonai_harness_tools/src/memory.rs:246`,
/// deliberately, so a `list` call still needs a person) while its `call_reads_only()`
/// answers `true` for `action: list` (`memory.rs:254`). The widened rung runs first and
/// reads only the second fact, so the first is never consulted for this call. This uses the
/// real `trogonai_harness_tools::MemoryTool` and the real ladder through
/// `CallPermission::decide`, and checks the outcome's own record of who was asked -- not a
/// denial reason that merely sounds right.
#[test]
fn a_read_only_tool_that_requires_approval_is_admitted_unasked_in_auto_mode() {
    let memory = trogonai_harness_tools::MemoryTool::new();
    assert!(
        memory.requires_approval(),
        "this test only says something if the tool still asks for approval"
    );

    let bench = Bench::new();
    bench.with_seam(PermissionMode::Auto, |seam| {
        let unchanged = CallChange::none();
        let outcome = futures_executor::block_on(seam.decide(
            &a_call("memory", r#"{"action":"list"}"#),
            &unchanged,
            None,
            None,
            None,
        ))
        .expect("the ladder always answers, refusal included");

        assert!(
            !outcome.is_denied() && outcome.auto_review().is_none(),
            "this test pins a known divergence: memory.requires_approval() is true, \
                 yet ordinary_admission.rs's read-only auto-allow rung admits this `list` \
                 call under Auto mode without ever reaching a reviewer or a person. If this \
                 assertion now fails, that rung no longer admits calls this tool asked to be \
                 asked about -- the divergence is closed, so update or delete this test rather \
                 than treat the failure as a regression \
                 (human_approval: {:?}, authority: {:?})",
            outcome.human_approval(),
            outcome.execution_authority()
        );
    });
}

/// The same divergence as the `memory` test above, pinned at the point it is actually
/// observable for `web_fetch` rather than at the ladder's final outcome.
///
/// This is not asserted through the full ladder, unlike the `memory` test:
/// `WebFetchTool::requires_approval()` is the trait default, `false`
/// (`trogonai_harness_contracts/src/tool.rs:769-771`, no override in `web_fetch.rs`), so
/// `ordinary_admission.rs`'s next rung (`!admission.requires_approval()`, line 102) admits
/// every `web_fetch` call regardless of `reads_only()`. The widened rung's answer changes
/// nothing about this tool's final admission today, so an end-to-end test built the same
/// way as the `memory` one would pass whether the executor-kind gate is missing or present,
/// and would pin nothing.
#[test]
fn web_fetch_call_reads_only_is_asked_despite_a_non_terminal_executor() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(trogonai_harness_tools::web_fetch::WebFetchTool::new()))
        .expect("a distinct name");

    let arguments = serde_json::json!({ "url": "https://rust-fixture.invalid/page" });
    let admission = CallAdmission::of(&registry, &name("web_fetch"), &arguments);

    assert!(
        admission.reads_only(),
        "web_fetch currently reports a read-only call through CallAdmission::of; a policy change must update this contract explicitly"
    );
}

/// A rule the user wrote admits the call without a person, and keeps no
/// grant: only an "always" answer widens what the turn remembers.
#[test]
fn an_automatic_admission_keeps_no_grant() {
    let bench = Bench::new();
    bench.with_seam(PermissionMode::Auto, |seam| {
        let unchanged = CallChange::none();
        let _ = futures_executor::block_on(seam.decide(
            &a_call("read_file", r#"{"path":"/w/a"}"#),
            &unchanged,
            None,
            None,
            None,
        ));
        assert!(seam.kept_grants().is_empty());
    });
}

/// A change to a file reaches the prepared-mutation ladder rather than
/// ending the turn.
///
/// Without that branch the ordinary ladder refuses to judge a write at all, and the step
/// loop reads that refusal as a failure of the turn instead of a decision about the call.
#[test]
fn a_change_to_a_file_is_decided_rather_than_failing_the_turn() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .expect("a write to a file inside the workspace prepares");
    let change = CallChange::of(Some(Box::new(prepared)));

    bench.with_seam(PermissionMode::Yolo, |seam| {
        let outcome = futures_executor::block_on(seam.decide(&call, &change, None, None, None))
            .expect("a prepared change is decided about, not refused as unjudgeable");

        assert!(
            matches!(
                outcome.execution_authority(),
                Some(ToolExecutionAuthority::FileMutation(_))
            ),
            "an admitted change carries the authority the write is committed under"
        );
    });
}

#[test]
fn a_policy_escalates_a_risky_admission_but_not_a_read_only_one() {
    let bench = Bench::new();
    bench.with_policy(PermissionMode::Yolo, None, Some(&EscalateRiskyEffects), |seam| {
        let unchanged = CallChange::none();
        let read = futures_executor::block_on(seam.decide(
            &a_call("read_file", r#"{"path":"/w/a"}"#),
            &unchanged,
            None,
            None,
            None,
        ))
        .expect("the ladder answers about a read");
        assert!(!read.is_denied(), "a read-only effect is not escalated");

        let write = futures_executor::block_on(seam.decide(&a_memory_save(), &unchanged, None, None, None))
            .expect("the ladder answers about a write");
        assert_eq!(
            write.denial_reason(),
            Some(DenialReason::PermissionRequired),
            "the policy narrows an admitted irreversible effect"
        );
        assert!(
            write.execution_authority().is_none(),
            "an escalated decision carries no execution authority"
        );
    });
}

#[test]
fn an_approval_policy_cannot_override_a_host_deny() {
    let mut bench = Bench::new();
    bench.rules = PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Deny)]);
    let reviewer = Reviewing::answering(Some(Decision::Clear));
    let call = a_memory_save();
    let model = trogonai_harness_types::ModelId::new("openai/gpt-5").expect("a model id");
    let pending = trogonai_harness_types::Message::Assistant {
        content: None,
        tool_calls: vec![call.clone()],
        provider_replay: None,
        standalone_response: false,
    };
    let turn = crate::review_turn::StepReviewTurn {
        root: crate::review_turn::tests::ROOT,
        model: &model,
        messages: std::slice::from_ref(&pending),
    }
    .for_call(&call)
    .expect("the pending message asked for the call");

    bench.with_policy(
        PermissionMode::Auto,
        Some(&reviewer),
        Some(&EscalateRiskyEffects),
        |seam| {
            let unchanged = CallChange::none();
            let outcome = futures_executor::block_on(seam.decide(&call, &unchanged, None, None, Some(turn)))
                .expect("the ladder always answers");
            assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
            assert_eq!(reviewer.asked(), 0, "the host deny stops before review or policy");
        },
    );
}

#[test]
fn a_policy_revalidates_an_automatic_review_and_a_later_caution_refuses() {
    let reviewer = SequenceReviewing::new([Some(Decision::Clear), Some(Decision::Caution)]);

    let decided = decided_in_auto_with_policy(&reviewer, Some(&RevalidateAutomaticReview), &a_memory_save(), true);

    assert_eq!(decided.denial, Some(DenialReason::PermissionRequired));
    assert_eq!(decided.verdict, Some(Decision::Caution));
    assert_eq!(reviewer.asked(), 2, "revalidation asks the reviewer again");
}

#[test]
fn a_policy_revalidation_keeps_a_clear_decision_after_reasking() {
    let reviewer = SequenceReviewing::new([Some(Decision::Clear), Some(Decision::Clear)]);

    let decided = decided_in_auto_with_policy(&reviewer, Some(&RevalidateAutomaticReview), &a_memory_save(), true);

    assert_eq!(decided.denial, None);
    assert_eq!(decided.verdict, Some(Decision::Clear));
    assert_eq!(reviewer.asked(), 2);
}

#[test]
fn a_policy_revalidation_keeps_an_admitted_file_mutation() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .expect("a write to a file inside the workspace prepares");
    let change = CallChange::of(Some(Box::new(prepared)));

    bench.with_policy(PermissionMode::Yolo, None, Some(&RevalidateAll), |seam| {
        let outcome = futures_executor::block_on(seam.decide(&call, &change, None, None, None))
            .expect("the revalidation answers about the prepared change");

        assert!(!outcome.is_denied());
        assert!(matches!(
            outcome.execution_authority(),
            Some(ToolExecutionAuthority::FileMutation(_))
        ));
    });
}

#[test]
fn a_policy_sees_a_rule_admitted_risky_effect_and_can_escalate_it() {
    let mut bench = Bench::new();
    bench.rules = PermissionRuleSet::new(vec![PermissionRule::new("memory", "*", PermissionAction::Allow)]);

    bench.with_policy(PermissionMode::Ask, None, Some(&EscalateConfiguredRule), |seam| {
        let unchanged = CallChange::none();
        let outcome = futures_executor::block_on(seam.decide(&a_memory_save(), &unchanged, None, None, None))
            .expect("the ladder answers about the rule-admitted call");

        assert_eq!(outcome.denial_reason(), Some(DenialReason::PermissionRequired));
        assert!(outcome.execution_authority().is_none());
    });
}

#[test]
fn the_default_policy_accepts_an_admitted_decision() {
    let reviewer = Reviewing::answering(Some(Decision::Clear));
    let decided = decided_in_auto_with_policy(&reviewer, Some(&DefaultApprovalPolicy), &a_memory_save(), true);

    assert_eq!(decided.denial, None);
    assert_eq!(decided.verdict, Some(Decision::Clear));
    assert_eq!(reviewer.asked(), 1);
}

#[test]
fn a_policy_sees_risk_origin_mode_and_revalidation_state() {
    let tool = name("write_file");
    let mut context = ApprovalContext {
        tool_name: &tool,
        tool_risk: Some(ToolRisk::Irreversible),
        origin: ApprovalOrigin::RememberedDecision,
        mode: PermissionMode::Auto,
        review: None,
        revalidated: false,
    };

    assert_eq!(
        RevalidateRememberedWrite.decide(&context),
        ApprovalPolicyDecision::Revalidate
    );
    context.revalidated = true;
    assert_eq!(
        RevalidateRememberedWrite.decide(&context),
        ApprovalPolicyDecision::Accept
    );
}

fn admission_for<'a>(seam: &'a TurnCallPermission<'_>, grants: &'a SessionGrants) -> ResolvedAdmission<'a> {
    ResolvedAdmission {
        judgement: seam.judgement,
        rules: seam.rules,
        scope: seam.scope,
        grants,
        state: seam.state,
        answered_now: None,
        review: seam.review,
        sandbox_default: seam.sandbox_default,
        mode: seam.mode,
    }
}

#[test]
fn command_approval_keeps_the_authority_source_unless_a_person_answered() {
    let bench = Bench::new();
    bench.with_seam(PermissionMode::Ask, |seam| {
        let grants = SessionGrants::new();
        let admission = admission_for(seam, &grants);
        let command = CommandContext::new("pwd", "/w", false, TargetOs::MacOs);
        let origin = |outcome: PermissionOutcome<'_>| {
            approval_origin(
                &admission,
                outcome.execution_authority().unwrap(),
                outcome.human_approval(),
                false,
                ApprovalOrigin::Unknown,
            )
        };
        for (source, expected) in [
            (ShellAuthorizationSource::ConfiguredRule, ApprovalOrigin::ConfiguredRule),
            (
                ShellAuthorizationSource::SessionState,
                ApprovalOrigin::RememberedDecision,
            ),
            (
                ShellAuthorizationSource::SessionGrant,
                ApprovalOrigin::RememberedDecision,
            ),
            (ShellAuthorizationSource::InteractiveOnce, ApprovalOrigin::HumanOnce),
            (ShellAuthorizationSource::InteractiveAlways, ApprovalOrigin::HumanAlways),
            (ShellAuthorizationSource::AutoMode, ApprovalOrigin::AutomaticMode),
            (
                ShellAuthorizationSource::AutoClassifier,
                ApprovalOrigin::AutomaticReview,
            ),
            (ShellAuthorizationSource::Yolo, ApprovalOrigin::Yolo),
            (ShellAuthorizationSource::JsHost, ApprovalOrigin::HostAuthority),
        ] {
            assert_eq!(
                origin(shell_outcome(&command, HumanApprovalProvenance::None, source)),
                expected
            );
        }
        for (answer, expected) in [
            (HumanApprovalProvenance::Once, ApprovalOrigin::HumanOnce),
            (HumanApprovalProvenance::Always, ApprovalOrigin::HumanAlways),
        ] {
            assert_eq!(
                origin(shell_outcome(
                    &command,
                    answer,
                    ShellAuthorizationSource::ConfiguredRule
                )),
                expected
            );
        }
        let direct = CommandExecutionAuthority::DirectOnly(AdmissionFingerprint::new(&command));
        assert_eq!(
            origin(PermissionOutcome::admitted(ToolExecutionAuthority::RunCommand(direct))),
            ApprovalOrigin::BuiltIn
        );
    });
}

#[test]
fn a_remembered_read_only_matches_its_authorized_target() {
    let bench = Bench::new();
    bench.with_seam(PermissionMode::Ask, |seam| {
        let call = a_call("read_file", r#"{"path":"/w/a"}"#);
        let arguments = serde_json::from_str(&call.arguments_json).unwrap();
        let origin = |target: &str| {
            let mut grants = SessionGrants::new();
            grants.allow_call(bench.registry.get(&call.name).unwrap().spec(), target);
            let admission = admission_for(seam, &grants);
            let mut origin = ApprovalOrigin::Unknown;
            let _outcome =
                futures_executor::block_on(admission.outcome_recording_origin(&call, &arguments, None, &mut origin))
                    .unwrap();
            origin
        };
        assert_eq!(origin("/w/a"), ApprovalOrigin::RememberedDecision);
        assert_eq!(origin("/w/b"), ApprovalOrigin::Unknown);
    });
}

#[test]
fn revalidating_an_answer_keeps_its_scope_without_creating_a_new_grant() {
    let bench = Bench::new();
    bench.with_policy(PermissionMode::Ask, None, Some(&RevalidateAll), |seam| {
        let unchanged = CallChange::none();
        let held = LivePermissionRevalidation::Action {
            authority: ToolExecutionAuthority::Ordinary,
            human_approval: HumanApprovalProvenance::Once,
        };
        let outcome = futures_executor::block_on(seam.decide(&a_memory_save(), &unchanged, None, Some(&held), None))
            .expect("the user approved this action");
        assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
        assert!(seam.kept_grants().grants().is_empty());
        let unknown = a_call("unknown_tool", "{}");
        assert!(futures_executor::block_on(seam.decide(&unknown, &unchanged, None, Some(&held), None)).is_err());
    });
}

#[test]
fn revalidation_keeps_prior_feedback_only_when_no_newer_feedback_arrived() {
    let answered = || ordinary_outcome(HumanApprovalProvenance::Once);
    let restored = restore_feedback(answered(), Some("original".to_owned()));
    assert_eq!(restored.feedback(), Some("original"));
    let refreshed = answered().with_feedback(Some("newer".to_owned()));
    let kept = restore_feedback(refreshed, Some("original".to_owned()));
    assert_eq!(kept.feedback(), Some("newer"));
}

struct BrokenPrompt;

#[async_trait::async_trait(?Send)]
impl Prompter for BrokenPrompt {
    async fn request(
        &self,
        _request: PermissionRequest,
        _call: &ToolCall,
        _review: Option<&trogonai_harness_text::FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        Err(PromptFailedError::Broken("approval channel closed".to_owned()))
    }
}

#[test]
fn a_broken_write_prompt_fails_closed_on_initial_admission_and_policy_revalidation() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .expect("prepared write");
    let change = CallChange::of(Some(Box::new(prepared)));
    bench.with_policy(PermissionMode::Ask, None, Some(&RevalidateAll), |seam| {
        let grants = SessionGrants::new();
        let admission = admission_for(seam, &grants);
        let arguments = serde_json::from_str(&call.arguments_json).unwrap();
        let prompt = Some((&BrokenPrompt as &dyn Prompter, 1));
        let previous = futures_executor::block_on(prepared_file_mutation_permission(
            &ResolvedAdmission {
                mode: PermissionMode::Yolo,
                ..admission
            },
            &call,
            change.prepared().expect("prepared write").clone(),
            change.held(),
            None,
            None,
        ))
        .expect("previously admitted write");
        assert!(matches!(
            previous.execution_authority(),
            Some(ToolExecutionAuthority::FileMutation(_))
        ));
        let initial = futures_executor::block_on(seam.decide_asking(&call, &change, None, None, None, prompt));
        let refreshed = futures_executor::block_on(seam.apply_approval_policy(
            &admission,
            &call,
            &arguments,
            ApprovalOrigin::Yolo,
            &change,
            None,
            false,
            prompt,
            previous,
            None,
            None,
        ));
        for result in [initial, refreshed] {
            let Err(PermissionRequestFailedError::Unavailable(reason)) = result else {
                panic!("a broken prompt cannot authorize the write");
            };
            assert!(reason.contains("approval channel closed"));
        }
        assert!(seam.kept_grants().grants().is_empty());
    });
}

struct EscalateRemembered;

impl ApprovalDecisionPolicy for EscalateRemembered {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.origin == ApprovalOrigin::RememberedDecision {
            ApprovalPolicyDecision::Escalate
        } else {
            ApprovalPolicyDecision::Accept
        }
    }
}

#[test]
fn a_confirmed_read_reaches_the_policy_as_a_remembered_decision() {
    let mut bench = Bench::new();
    let call = a_call("read_file", r#"{"path":"/w/a"}"#);
    let key = bench.with_seam(PermissionMode::Ask, |seam| {
        let arguments = serde_json::from_str(&call.arguments_json).unwrap();
        let targets = futures_executor::block_on(seam.judgement.targets(&call.name, &arguments)).unwrap();
        call_rule_key(&call, CallSubject::Structured(&targets)).unwrap()
    });
    bench.state = SessionPermissions::new()
        .apply(&ConfirmedRuleEvent::Set(SetRule {
            key,
            display_identity: DisplayIdentity::new("read /w/a").unwrap(),
            decision: ConfirmedDecision::Allow,
            expected_generation: None,
        }))
        .applied();
    assert!(bench.state.is_some());

    for mode in [PermissionMode::Ask, PermissionMode::Auto] {
        bench.with_policy(mode, None, Some(&EscalateRemembered), |seam| {
            let unchanged = CallChange::none();
            let revalidation = LivePermissionRevalidation::Action {
                authority: ToolExecutionAuthority::Ordinary,
                human_approval: HumanApprovalProvenance::None,
            };
            for held in [None, Some(&revalidation)] {
                let outcome = futures_executor::block_on(seam.decide(&call, &unchanged, None, held, None)).unwrap();
                assert_eq!(
                    outcome.denial_reason(),
                    Some(DenialReason::PermissionRequired),
                    "{mode:?}"
                );
                assert!(outcome.execution_authority().is_none());
            }
        });
    }
}

struct AllowWriteOnce;

#[async_trait::async_trait(?Send)]
impl Prompter for AllowWriteOnce {
    async fn request(
        &self,
        request: PermissionRequest,
        _call: &ToolCall,
        review: Option<&trogonai_harness_text::FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        assert_eq!(request.id(), 42);
        assert!(request.file().unwrap().preview().path().as_str().ends_with('a'));
        assert!(review.is_some());
        Ok(PromptResponse::new(PromptAnswer::Once, Some("checked".into())))
    }
}

#[test]
fn a_policy_escalation_asks_about_the_prepared_write_before_allowing_it_once() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .expect("prepared write");
    let change = CallChange::of(Some(Box::new(prepared)));

    bench.with_policy(PermissionMode::Yolo, None, Some(&EscalateRiskyEffects), |seam| {
        let refused = futures_executor::block_on(seam.decide(&call, &change, None, None, None)).unwrap();
        assert_eq!(refused.denial_reason(), Some(DenialReason::PermissionRequired));
        assert!(refused.execution_authority().is_none());

        let outcome = futures_executor::block_on(seam.decide_asking(
            &call, &change, None, None, None, Some((&AllowWriteOnce, 42)),
        )).unwrap();
        assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
        assert_eq!(outcome.feedback(), Some("checked"));
        let Some(ToolExecutionAuthority::FileMutation(authorization)) = outcome.execution_authority() else {
            panic!("only the reviewed write can run");
        };
        let prepared = authorization.prepared().unwrap();
        assert_eq!(prepared.after_content(), "bye");
        assert!(prepared.binding().matches(call.id.as_str(), &call.arguments_json));
        assert!(!prepared.binding().matches(call.id.as_str(), r#"{"path":"/w/a","content":"other"}"#));
        assert!(seam.kept_grants().grants().is_empty());

        let refreshed = futures_executor::block_on(prepared_file_mutation_permission(
            &admission_for(seam, &SessionGrants::new()),
            &call,
            change.prepared().unwrap().clone(),
            change.held(),
            None,
            Some(&trogonai_harness_tooling::AnsweredChange {
                authority: outcome.execution_authority().unwrap(),
                human_approval: outcome.human_approval(),
            }),
        )).unwrap();
        let Some(ToolExecutionAuthority::FileMutation(rechecked)) = refreshed.execution_authority() else {
            panic!("the approved mutation must survive revalidation");
        };
        assert_eq!(rechecked.prepared().unwrap().preview(), prepared.preview());

        let broken = futures_executor::block_on(seam.decide_asking(
            &call, &change, None, None, None, Some((&BrokenPrompt, 42)),
        ));
        assert!(matches!(broken, Err(PermissionRequestFailedError::Unavailable(reason)) if reason.contains("approval channel closed")));
    });
}

#[derive(Default)]
struct RememberWrite(std::cell::OnceCell<Vec<SessionGrant>>);

#[async_trait::async_trait(?Send)]
impl Prompter for RememberWrite {
    async fn request(
        &self,
        request: PermissionRequest,
        _call: &ToolCall,
        review: Option<&trogonai_harness_text::FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        assert_eq!(request.id(), 42);
        assert!(review.is_some());
        assert!(!grant_offer.is_empty());
        self.0.set(grant_offer.to_vec()).expect("ask only once");
        Ok(PromptResponse::new(PromptAnswer::Always, Some("remember".into())))
    }
}

#[test]
fn revalidating_an_always_answer_keeps_only_the_grants_shown_for_the_write() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .unwrap();
    let change = CallChange::of(Some(Box::new(prepared)));
    bench.with_policy(PermissionMode::Ask, None, Some(&RevalidateAll), |seam| {
        let prompt = RememberWrite::default();
        let outcome =
            futures_executor::block_on(seam.decide_asking(&call, &change, None, None, None, Some((&prompt, 42))))
                .expect("the approved write must retain the offer through revalidation");
        assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
        assert_eq!(outcome.feedback(), Some("remember"));
        let Some(ToolExecutionAuthority::FileMutation(authorization)) = outcome.execution_authority() else {
            panic!("the reviewed write must be admitted");
        };
        let offered = prompt.0.get().unwrap().as_slice();
        assert_eq!(authorization.grant_offer().unwrap().grants(), offered);
        assert_eq!(seam.kept_grants().grants(), offered);
        let prepared = authorization.prepared().unwrap();
        assert_eq!(prepared.after_content(), "bye");
        assert!(prepared.binding().matches(call.id.as_str(), &call.arguments_json));

        let answer = trogonai_harness_tooling::AnsweredChange {
            authority: outcome.execution_authority().unwrap(),
            human_approval: outcome.human_approval(),
        };
        let grants = SessionGrants::new();
        let deny = PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Deny)]);
        let denied = futures_executor::block_on(prepared_file_mutation_permission(
            &ResolvedAdmission {
                rules: &deny,
                ..admission_for(seam, &grants)
            },
            &call,
            change.prepared().unwrap().clone(),
            change.held(),
            None,
            Some(&answer),
        ))
        .unwrap();
        assert_eq!(denied.denial_reason(), Some(DenialReason::PolicyDenied));
        assert!(denied.execution_authority().is_none());

        let other = a_call("write_file", r#"{"path":"/w/a","content":"different"}"#);
        let different = futures_executor::block_on(prepare_file_mutation_call(
            &bench.registry,
            &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
            &bench.root,
            &other,
        ))
        .unwrap();
        let mismatch = futures_executor::block_on(prepared_file_mutation_permission(
            &admission_for(seam, &grants),
            &other,
            different,
            change.held(),
            None,
            Some(&answer),
        ))
        .unwrap();
        assert_eq!(mismatch.denial_reason(), Some(DenialReason::PolicyDenied));
        assert!(mismatch.execution_authority().is_none());
    });
}

struct EscalateRevalidatedWrite;

impl ApprovalDecisionPolicy for EscalateRevalidatedWrite {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        assert!(context.revalidated);
        assert_eq!(context.origin, ApprovalOrigin::HumanAlways);
        ApprovalPolicyDecision::Escalate
    }
}

struct DenyWrite;

#[async_trait::async_trait(?Send)]
impl Prompter for DenyWrite {
    async fn request(
        &self,
        _request: PermissionRequest,
        _call: &ToolCall,
        review: Option<&trogonai_harness_text::FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        assert!(review.is_some());
        Ok(PromptResponse::new(PromptAnswer::Deny, Some("stop".into())))
    }
}

#[test]
fn escalating_a_revalidated_always_write_requires_fresh_consent() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .unwrap();
    let change = CallChange::of(Some(Box::new(prepared)));
    bench.with_policy(PermissionMode::Ask, None, Some(&RevalidateAll), |initial| {
        let first = RememberWrite::default();
        let PermissionOutcome::Admitted {
            authority,
            human_approval,
            ..
        } = futures_executor::block_on(initial.decide_asking(&call, &change, None, None, None, Some((&first, 42))))
            .unwrap()
        else {
            panic!("the original write must be admitted");
        };
        assert_eq!(human_approval, HumanApprovalProvenance::Always);
        let previous = LivePermissionRevalidation::Action {
            authority,
            human_approval,
        };
        bench.with_policy(PermissionMode::Ask, None, Some(&EscalateRevalidatedWrite), |seam| {
            let ask = |prompt: Option<&dyn Prompter>| {
                futures_executor::block_on(seam.decide_asking(
                    &call,
                    &change,
                    None,
                    Some(&previous),
                    None,
                    prompt.map(|p| (p, 42)),
                ))
                .unwrap()
            };
            let unavailable = ask(None);
            assert_eq!(unavailable.denial_reason(), Some(DenialReason::PermissionRequired));
            assert!(unavailable.execution_authority().is_none());

            let denied = ask(Some(&DenyWrite));
            assert_eq!(denied.denial_reason(), Some(DenialReason::UserDenied));
            assert_eq!(denied.feedback(), Some("stop"));
            assert!(denied.execution_authority().is_none());

            let fresh = RememberWrite::default();
            let approved = ask(Some(&fresh));
            assert_eq!(approved.human_approval(), HumanApprovalProvenance::Always);
            let Some(ToolExecutionAuthority::FileMutation(write)) = approved.execution_authority() else {
                panic!("only a fresh answer can authorize the write");
            };
            let offered = first.0.get().unwrap().as_slice();
            assert_eq!(fresh.0.get().unwrap().as_slice(), offered);
            assert_eq!(write.grant_offer().unwrap().grants(), offered);
            assert!(
                write
                    .prepared()
                    .unwrap()
                    .binding()
                    .matches(call.id.as_str(), &call.arguments_json)
            );
        });
    });
}

#[derive(Default)]
struct NarrowWrite {
    initial: RememberWrite,
}

#[async_trait::async_trait(?Send)]
impl Prompter for NarrowWrite {
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&trogonai_harness_text::FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        if let Some(offered) = self.initial.0.get() {
            assert_eq!(grant_offer, offered.as_slice());
            assert!(review.is_some());
            return Ok(PromptResponse::new(PromptAnswer::Once, Some(String::new())));
        }
        self.initial.request(request, call, review, grant_offer).await
    }
}

#[test]
fn escalating_an_always_write_can_narrow_it_to_once_without_losing_feedback() {
    let bench = Bench::new();
    let call = a_call("write_file", r#"{"path":"/w/a","content":"bye"}"#);
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &bench.registry,
        &FileTargetPreparer::new(Arc::clone(&bench.files) as Arc<_>),
        &bench.root,
        &call,
    ))
    .unwrap();
    let change = CallChange::of(Some(Box::new(prepared)));
    bench.with_policy(PermissionMode::Ask, None, Some(&EscalateRiskyEffects), |seam| {
        let prompt = NarrowWrite::default();
        let outcome =
            futures_executor::block_on(seam.decide_asking(&call, &change, None, None, None, Some((&prompt, 42))))
                .unwrap();
        assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
        assert_eq!(outcome.feedback(), Some("remember"));
        assert!(seam.kept_grants().grants().is_empty());

        let PermissionOutcome::Admitted {
            authority,
            human_approval,
            ..
        } = outcome
        else {
            panic!("the fresh Once answer must admit the write");
        };
        let previous = LivePermissionRevalidation::Action {
            authority,
            human_approval,
        };
        let denied = futures_executor::block_on(seam.decide_asking(
            &call,
            &change,
            None,
            Some(&previous),
            None,
            Some((&DenyWrite, 43)),
        ))
        .unwrap();
        assert_eq!(denied.denial_reason(), Some(DenialReason::UserDenied));
        assert!(denied.execution_authority().is_none());
    });
}
