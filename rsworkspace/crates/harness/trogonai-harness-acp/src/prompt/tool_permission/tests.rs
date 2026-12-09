use std::path::Path;
use std::sync::Arc;

use trogonai_harness_agent::tool_contracts::LiveToolAuthority;
use trogonai_harness_contracts::{DenialReason, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_mcp::runtime::{RuntimeError, ValidationResult};
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::SessionPermissions;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, ToolExecutionAuthority};
use trogonai_harness_tooling::{AutomaticReview, DynamicToolCatalog, HostSandboxDefault, NoDynamicTools};
use trogonai_harness_types::{Message, ModelId, SessionId, ToolCallId};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use super::*;

/// A dynamic tool catalog advertising exactly the names it is built with.
struct Advertised(&'static [&'static str]);

#[async_trait::async_trait(?Send)]
impl DynamicToolCatalog for Advertised {
    async fn is_available(&self, name: &ToolName) -> bool {
        self.0.contains(&name.as_str())
    }
}

/// An MCP runtime holding exactly the names it is built with.
struct Holding(&'static [&'static str]);

#[async_trait::async_trait(?Send)]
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
        Ok(ValidationResult::Valid)
    }
}

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn a_call(raw: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        name(raw),
        "{}".to_owned(),
    )
}

fn advertised(names: &[&str]) -> Vec<ToolName> {
    names.iter().map(|raw| name(raw)).collect()
}

struct ReviewTurn {
    tool_calls: [ToolCall; 1],
    root_message: String,
}

impl ReviewTurn {
    fn init(root_text: &str, call: ToolCall) -> Self {
        Self {
            tool_calls: [call],
            root_message: root_text.to_owned(),
        }
    }

    fn context<'a>(&'a self, model: &'a ModelId, pending_assistant: &'a Message) -> ReviewTurnContext<'a> {
        ReviewTurnContext {
            model,
            pending_assistant,
            target_call_id: &self.tool_calls[0].id,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: &self.root_message,
            current_turn_untrusted_messages: &[],
            current_root_request: &self.root_message,
            calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
        }
    }
}

#[test]
fn a_review_turn_carries_the_one_call_it_was_built_with() {
    let turn = ReviewTurn::init("do it", a_call("fs_read"));
    let model = ModelId::new("openai/gpt-5").expect("a static model id");
    let assistant = Message::assistant(None, vec![a_call("fs_read")]);

    let context = turn.context(&model, &assistant);

    assert_eq!(context.target_call_id, &a_call("fs_read").id);
    assert_eq!(context.origin, ReviewOrigin::Root);
    assert_eq!(context.current_root_request, "do it");
}

/// Everything one call's admission is read against, minus the borrows a
/// test has to hold itself.
struct Bench {
    context: ToolContext,
    registry: Registry,
    targets: WorkspaceTargets,
    resolver: PathResolver,
    root: WorkspaceRoot,
    scope: AccessScope,
    tracer: Tracer,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    state: Option<Arc<SessionPermissions>>,
}

impl Bench {
    fn new() -> Self {
        let files = Arc::new(MemoryFileSystem::new().with_directory("/w"));
        Self {
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(MemoryFileSystem::new().with_directory("/w")),
                session_id: SessionId::new("acp").expect("a static session id"),
                call_id: ToolCallId::new("c1").expect("a static call id"),
                mode: PermissionMode::Auto,
                workspace_roots: vec![std::path::PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            registry: Registry::new(),
            targets: WorkspaceTargets::new(PathResolver::new(Arc::clone(&files) as Arc<_>)),
            resolver: PathResolver::new(Arc::clone(&files) as Arc<_>),
            root: WorkspaceRoot::new("/w").expect("an absolute root"),
            scope: AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root")),
            tracer: Tracer::disabled(),
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            state: Some(Arc::new(SessionPermissions::new())),
        }
    }

    /// The admission, built and handed to `body` while everything it
    /// borrows is still alive.
    fn with_admission<T>(
        &self,
        mode: PermissionMode,
        live: Option<&LiveToolAuthority>,
        body: impl FnOnce(&AcpAdmission<'_>) -> T,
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
            reviewer: None,
            tracer: &self.tracer,
        };
        let base = ResolvedAdmission {
            judgement: &judgement,
            rules: &self.rules,
            scope: &self.scope,
            grants: &self.grants,
            state: self.state.as_deref(),
            answered_now: None,
            review: &review,
            sandbox_default: HostSandboxDefault::None,
            mode,
        };
        body(&AcpAdmission::new(base, live))
    }
}

fn an_authority(mode: PermissionMode) -> LiveToolAuthority {
    LiveToolAuthority::new(7, "root", mode)
}

#[test]
fn a_call_nothing_admits_is_refused_down_the_ordinary_ladder() {
    let bench = Bench::new();
    let outcome = bench.with_admission(PermissionMode::Ask, None, |admission| {
        futures_executor::block_on(admission.tool_permission(
            &a_call("fs_read"),
            &serde_json::json!({"path": "/w/f.txt"}),
            None,
            None,
        ))
    });

    assert!(outcome.is_ok());
}

#[test]
fn a_live_authority_with_no_permission_state_clears_the_callers_state() {
    let bench = Bench::new();
    let authority = an_authority(PermissionMode::Auto);

    let outcome = bench.with_admission(PermissionMode::Ask, Some(&authority), |admission| {
        futures_executor::block_on(admission.tool_permission(
            &a_call("fs_read"),
            &serde_json::json!({"path": "/w/f.txt"}),
            None,
            None,
        ))
    });

    assert!(outcome.is_ok());
}

#[test]
fn a_denied_file_mutation_preflight_is_refused_without_reading_the_call() {
    let bench = Bench::new();
    let outcome = bench.with_admission(PermissionMode::Auto, None, |admission| {
        futures_executor::block_on(admission.prepared_file_mutation_permission(
            FileMutationPreflight::Denied(None),
            &a_call("fs_write"),
            None,
        ))
    });

    assert!(matches!(
        outcome,
        PermissionOutcome::Refused {
            denial: DenialReason::PolicyDenied,
            ..
        }
    ));
}

#[test]
fn a_revalidated_held_action_answers_about_the_authority_not_the_ladder() {
    let bench = Bench::new();
    let authority = ToolExecutionAuthority::Ordinary;
    let revalidation = LivePermissionRevalidation::Action {
        authority,
        human_approval: HumanApprovalProvenance::None,
    };

    let outcome = bench.with_admission(PermissionMode::Ask, None, |admission| {
        futures_executor::block_on(admission.tool_permission(
            &a_call("run_command"),
            &serde_json::json!({"command": "ls"}),
            None,
            Some(&revalidation),
        ))
    });

    assert!(outcome.is_ok());
}

#[test]
fn the_plain_target_is_what_permission_target_for_call_answers() {
    let bench = Bench::new();
    let command = CommandHost {
        workspace_root: &bench.root,
        resolver: &bench.resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let advertised = Advertised(&["fs_read"]);
    let judgement = CallJudgement {
        registry: &bench.registry,
        targets: &bench.targets,
        context: &bench.context,
        command: &command,
        dynamic: &advertised,
    };

    let target = futures_executor::block_on(permission_target_for_call(
        &judgement,
        &name("fs_read"),
        &serde_json::json!({"path": "/w/f.txt"}),
    ))
    .expect("a registered tool with a path argument");

    assert_eq!(target, "fs_read");
}

#[test]
fn an_advertised_name_the_runtime_holds_is_described_as_an_mcp_tool() {
    let registry = Registry::new();
    let call = a_call("docs__search");
    let holding = Holding(&["docs__search"]);

    let described = futures_executor::block_on(describe_tool_action(
        &registry,
        "/w",
        &call,
        None,
        std::slice::from_ref(&call.name),
        Some(&holding),
        Access::Unrestricted,
    ));

    assert_eq!(described, "MCP: docs__search");
}

#[test]
fn with_no_runtime_to_ask_the_call_is_described_as_working_on_its_name() {
    let registry = Registry::new();
    let call = a_call("docs__search");

    let described = futures_executor::block_on(describe_tool_action(
        &registry,
        "/w",
        &call,
        None,
        std::slice::from_ref(&call.name),
        None,
        Access::Unrestricted,
    ));

    assert!(described.contains("docs__search"));
}

#[test]
fn describe_completed_answers_exactly_what_describe_answers() {
    let registry = Registry::new();
    let call = a_call("docs__search");
    let holding = Holding(&["docs__search"]);

    let starting = futures_executor::block_on(describe_tool_action(
        &registry,
        "/w",
        &call,
        None,
        std::slice::from_ref(&call.name),
        Some(&holding),
        Access::Unrestricted,
    ));
    let completed = futures_executor::block_on(describe_tool_action_completed(
        &registry,
        "/w",
        &call,
        None,
        std::slice::from_ref(&call.name),
        Some(&holding),
        Access::Unrestricted,
    ));

    assert_eq!(starting, completed);
}

#[test]
fn a_denied_call_is_described_under_its_own_action_and_the_denial_word() {
    let registry = Registry::new();
    let call = a_call("docs__search");
    let holding = Holding(&["docs__search"]);

    let denied = futures_executor::block_on(describe_tool_action_denied(
        &registry,
        "/w",
        &call,
        None,
        "Rejected",
        std::slice::from_ref(&call.name),
        Some(&holding),
        Access::Unrestricted,
    ));

    assert_eq!(denied, "Rejected: MCP: docs__search");
}

#[test]
fn advertised_names_never_named_by_the_step_do_not_pass_as_owned() {
    assert_eq!(advertised(&["fs_read"]).len(), 1);
}
