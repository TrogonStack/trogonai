use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::permission::AllowAll;
use trogonai_harness_contracts::{
    FileMutationTool, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_mcp::call_result::CallResult;
use trogonai_harness_mcp::runtime::{DynamicToolCaller, RuntimeError};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::SessionPermissions;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, ToolExecutionAuthority};
use trogonai_harness_tooling::dispatch::Dispatcher;
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CallTargetError, CommandHost, HostSandboxDefault, NoDynamicTools, Registry,
};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use crate::runtime_deps::{ToolCallValidation, ToolCallValidator};
use crate::tool_runtime::ToolMachine;

use super::{
    ChildAdmission, ChildTools, DynamicToolCatalog, FileMutationPreflight, LivePermissionRevalidation,
    LiveToolAuthority, PermissionOutcome, ResolvedAdmission, RevalidationError, SelectedDynamicTools,
};

/// An MCP runtime that is reachable and never asked anything.
///
/// Every test here stops at whether a name resolves, which is settled
/// before a call is made. A double that answered calls would only be
/// answering a question none of these ask.
struct Reachable;

struct DeclaredMutation {
    spec: ToolSpec,
}

#[async_trait::async_trait(?Send)]
impl Tool for DeclaredMutation {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for DeclaredMutation {
    fn mutation_input(&self, _arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Write {
            path: "note.txt".to_owned(),
            content: String::new(),
        })
    }
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for Reachable {
    async fn call(&self, _name: &str, _arguments: &str) -> Result<Option<CallResult>, RuntimeError> {
        Ok(None)
    }
}

struct FixedView(trogonai_harness_mcp::access_policy::View);
#[async_trait::async_trait(?Send)]
impl trogonai_harness_mcp::runtime::LiveViewProvider for FixedView {
    async fn resolve(&self) -> Result<trogonai_harness_mcp::runtime::ResolvedLiveView, RuntimeError> {
        Ok(trogonai_harness_mcp::runtime::ResolvedLiveView {
            authority_generation: trogonai_harness_mcp::access_policy::authority_generation(&self.0).get(),
            action_authority_generation: 7,
            view: self.0.clone(),
        })
    }
}

/// Everything one child's calls are judged against.
struct Child {
    dispatcher: Dispatcher,
    context: ToolContext,
    clock: FixedClock,
    caller: Option<Arc<dyn DynamicToolCaller>>,
    admission: trogonai_harness_subagent::AdmissionSnapshot,
    live: FixedView,
}

impl Child {
    fn new(reachable: bool) -> Self {
        let view = trogonai_harness_mcp::access_policy::View {
            runtime_generation: 1,
            owner_id: "child".to_owned(),
            parent_id: "root".to_owned(),
            features_visible: false,
            servers: vec![trogonai_harness_mcp::access_policy::ServerIdentity {
                authority_id: 0,
                name: "fs".to_owned(),
                source: trogonai_harness_mcp::contract::ConfigSource::Profile,
                scope: trogonai_harness_mcp::contract::ConfigScope::Profile,
                connection_generation: 1,
                catalog_generation: 1,
                auth_generation: 0,
            }],
            tools: ["fs_read", "fs_write", "mcp_a", "mcp_b", "mcp_own"]
                .into_iter()
                .map(|name| trogonai_harness_mcp::access_policy::ToolIdentity {
                    name: name.to_owned(),
                    server_name: "fs".to_owned(),
                })
                .collect(),
        };
        let mut input = trogonai_harness_subagent::AdmissionInput::new("root", "root", "model");
        input.integration_names = view.tools.iter().map(|tool| tool.name.clone()).collect();
        input.authority_generation = trogonai_harness_mcp::access_policy::authority_generation(&view).get();
        input.mcp_view = Some(view.clone());
        Self {
            admission: trogonai_harness_subagent::AdmissionSnapshot::captured(input).unwrap(),
            live: FixedView(view),
            dispatcher: Dispatcher::new(Registry::new(), Arc::new(AllowAll)),
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(MemoryFileSystem::new().with_directory("/w")),
                session_id: SessionId::new("child").expect("a static session id"),
                call_id: ToolCallId::new("c1").expect("a static call id"),
                mode: PermissionMode::Auto,
                workspace_roots: vec![PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            clock: FixedClock::new(),
            caller: reachable.then(|| Arc::new(Reachable) as Arc<_>),
        }
    }

    fn tools<'a>(&'a self, machine: &'a ToolMachine<'a>, names: &'a [String]) -> ChildTools<'a> {
        ChildTools::new(machine, names).with_captured_access(&self.admission, &self.live)
    }

    fn machine(&self) -> ToolMachine<'_> {
        ToolMachine {
            dispatcher: &self.dispatcher,
            context: &self.context,
            clock: &self.clock,
            dynamic_tools: self.caller.as_ref(),
            admission: None,
            directory: None,
            approver: None,
            mutations: None,
            journal: None,
            script_replay: None,
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        }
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

fn advertised(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Whether `tool` is a dynamic tool for a step that advertised `names`.
fn available(reachable: bool, names: &[&str], tool: &str) -> bool {
    let child = Child::new(reachable);
    let machine = child.machine();
    futures_executor::block_on(SelectedDynamicTools::new(&machine, &advertised(names)).is_available(&name(tool)))
}

/// The target `tool` is judged against, for a child that was BUILT with
/// `own` and is ASKED with `passed`.
///
/// The judgement arrives carrying [`NoDynamicTools`], which answers no to
/// every name, so any target that comes back came from `passed` and could
/// not have come from what the judgement was built with.
fn judged(
    own: &[&str],
    passed: &[&str],
    tool: &str,
) -> Result<trogonai_harness_permissions::target::CallTarget, CallTargetError> {
    let child = Child::new(true);
    let machine = child.machine();
    let own = advertised(own);
    let tools = child.tools(&machine, &own);

    let registry = Registry::new();
    let files = Arc::new(MemoryFileSystem::new().with_directory("/w"));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::clone(&files) as Arc<_>));
    let resolver = PathResolver::new(Arc::clone(&files) as Arc<_>);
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
        context: child.machine().context,
        command: &command,
        dynamic: &NoDynamicTools,
    };

    futures_executor::block_on(tools.permission_target_for_call(
        judgement,
        &advertised(passed),
        &name(tool),
        &serde_json::json!({}),
    ))
}

#[test]
fn a_child_without_a_captured_view_refuses_advertised_dynamic_authority() {
    let child = Child::new(true);
    let machine = child.machine();
    let names = advertised(&["fs_read"]);
    let tools = ChildTools::new(&machine, &names);
    assert_eq!(
        futures_executor::block_on(tools.validate(&a_call("fs_read"))).unwrap(),
        ToolCallValidation::NotRegistered
    );
    assert!(!futures_executor::block_on(
        SelectedDynamicTools::new(&machine, &names)
            .with_access(tools.access())
            .is_available(&name("fs_read"))
    ));
}

#[test]
fn a_name_this_step_advertised_with_a_runtime_behind_it_is_available() {
    assert!(available(true, &["fs_read"], "fs_read"));
}

#[test]
fn a_name_the_runtime_could_serve_but_this_step_never_advertised_is_not_available() {
    assert!(!available(true, &["fs_read"], "fs_write"));
}

#[test]
fn a_name_this_step_advertised_with_no_runtime_at_all_is_not_available() {
    assert!(!available(false, &["fs_read"], "fs_read"));
}

/// The property the whole file exists for: what a call may be judged as and
/// what will actually run are one function's answer, not two.
///
/// Asserted over every combination rather than on the interesting one,
/// because a divergence would show up in exactly the case a single example
/// left out.
#[test]
fn availability_answers_exactly_what_dispatch_would_validate() {
    for reachable in [true, false] {
        for names in [&[][..], &["fs_read"][..]] {
            for tool in ["fs_read", "fs_write"] {
                let child = Child::new(reachable);
                let machine = child.machine();
                let names = advertised(names);
                let tools = child.tools(&machine, &names);

                let judged = futures_executor::block_on(
                    SelectedDynamicTools::new(&machine, &names)
                        .with_access(tools.access())
                        .is_available(&name(tool)),
                );
                let dispatched =
                    futures_executor::block_on(tools.validate(&a_call(tool))).expect("a child always has an answer");

                assert_eq!(
                    judged,
                    dispatched == ToolCallValidation::Valid,
                    "reachable={reachable}, advertised={names:?}, tool={tool}"
                );
            }
        }
    }
}

#[test]
fn a_child_has_no_schema_to_read_for_a_tool_it_can_reach() {
    let child = Child::new(true);
    let machine = child.machine();
    let names = advertised(&["fs_read"]);
    let dynamic = SelectedDynamicTools::new(&machine, &names);

    assert!(futures_executor::block_on(dynamic.is_available(&name("fs_read"))));
    assert_eq!(futures_executor::block_on(dynamic.schema(&name("fs_read"))), None);
}

#[test]
fn a_dynamic_name_the_step_advertised_is_judged_under_its_own_name() {
    let target = judged(&[], &["fs_read"], "fs_read").expect("an advertised, reachable tool");

    assert_eq!(target.as_str(), "fs_read");
}

#[test]
fn a_name_nothing_advertised_and_nothing_registers_is_refused_as_unsupported() {
    let refused = judged(&[], &[], "fs_read").expect_err("a name with nothing behind it");

    assert!(matches!(refused, CallTargetError::UnsupportedTool(_)));
}

/// `permissionTargetForCall` is handed a set and overrides the stored one;
/// reading the child's own field instead would judge a call against what
/// some other step advertised. A test that only checked the first direction
/// would pass against an implementation that unioned the two.
#[test]
fn the_set_passed_in_decides_and_the_childs_own_set_never_does() {
    let target = judged(&[], &["fs_read"], "fs_read").expect("the passed set is what the call is judged against");
    assert_eq!(target.as_str(), "fs_read");

    let refused = judged(&["fs_read"], &[], "fs_read").expect_err("the child's own set does not admit a name");
    assert!(matches!(refused, CallTargetError::UnsupportedTool(_)));
}

/// Everything one step's admission is read against, minus the borrows a
/// test has to hold itself.
struct Bench {
    child: Child,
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
        let mut registry = Registry::new();
        for name in ["write_file", "edit_file"] {
            registry
                .register(Arc::new(DeclaredMutation {
                    spec: ToolSpec {
                        name: ToolName::new(name).expect("a static tool name"),
                        description: String::new(),
                        input_schema: serde_json::json!({}),
                        risk: ToolRisk::Irreversible,
                        permission_target: PermissionTarget::PathCreateParent,
                        permission_category: None,
                    },
                }))
                .expect("distinct tool names");
        }
        Self {
            child: Child::new(true),
            registry,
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

    /// The step, built and handed to `body` while everything it borrows is
    /// still alive.
    ///
    /// A test cannot be handed the [`ChildAdmission`] itself: it borrows a
    /// judgement and a review that only exist for the length of one call.
    fn with_step<T>(
        &self,
        own: &[&str],
        passed: &[&str],
        live: Option<&LiveToolAuthority>,
        body: impl FnOnce(&ChildAdmission<'_>) -> T,
    ) -> T {
        let machine = self.child.machine();
        let own = advertised(own);
        let tools = self.child.tools(&machine, &own);
        let command = CommandHost {
            workspace_root: &self.root,
            resolver: &self.resolver,
            target_os: TargetOs::MacOs,
            login_shell: Some(Path::new("/bin/zsh")),
        };
        let judgement = CallJudgement {
            registry: &self.registry,
            targets: &self.targets,
            context: machine.context,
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
            mode: PermissionMode::Ask,
        };
        let passed = advertised(passed);
        body(&tools.admission(base, &passed, live))
    }
}

/// A live authority that carries everything a live authority can override.
///
/// Permissive on both axes, so a test that cares about one of the five
/// overridden fields is not quietly also testing a refusal.
fn an_authority(integrations: &[&str]) -> LiveToolAuthority {
    authority_under(PermissionMode::Auto, integrations)
}

/// The authority a child that asks about nothing would be resolved to.
fn a_yolo_authority() -> LiveToolAuthority {
    authority_under(PermissionMode::Yolo, &[])
}

/// An authority under a stated mode.
fn authority_under(mode: PermissionMode, integrations: &[&str]) -> LiveToolAuthority {
    let mut authority = LiveToolAuthority::new(7, "root", mode);
    authority.integrations = advertised(integrations);
    authority
}

#[test]
fn a_live_authority_replaces_the_names_the_step_advertised() {
    let bench = Bench::new();
    let live = an_authority(&["mcp_b"]);
    bench.with_step(&["mcp_own"], &["mcp_a"], Some(&live), |step| {
        let judgement = step.judgement();
        assert!(futures_executor::block_on(
            judgement.dynamic.is_available(&name("mcp_b"))
        ));
        assert!(!futures_executor::block_on(
            judgement.dynamic.is_available(&name("mcp_a"))
        ));
    });
}

#[test]
fn refreshed_live_integration_names_cannot_widen_the_original_child_capture() {
    let bench = Bench::new();
    let live = an_authority(&["mcp_outside_capture"]);
    bench.with_step(&[], &["mcp_outside_capture"], Some(&live), |step| {
        assert!(!futures_executor::block_on(
            step.judgement().dynamic.is_available(&name("mcp_outside_capture"))
        ));
    });
}

#[test]
fn without_a_live_authority_the_names_the_step_advertised_stand() {
    let bench = Bench::new();
    bench.with_step(&["mcp_own"], &["mcp_a"], None, |step| {
        let judgement = step.judgement();
        assert!(futures_executor::block_on(
            judgement.dynamic.is_available(&name("mcp_a"))
        ));
        assert!(!futures_executor::block_on(
            judgement.dynamic.is_available(&name("mcp_own"))
        ));
    });
}

/// The override is an assignment, not a merge.
///
/// A live authority that shares no permission engine leaves the child
/// deciding without one, even though the session it descends from has one.
/// Keeping the session's engine here would let a child read answers its own
/// authority does not grant it.
#[test]
fn a_live_authority_with_no_permission_engine_clears_the_sessions() {
    let bench = Bench::new();
    assert!(bench.state.is_some());
    let live = an_authority(&[]);
    bench.with_step(&[], &[], Some(&live), |step| {
        let judgement = step.judgement();
        assert!(step.resolved(&judgement).state.is_none());
    });
    bench.with_step(&[], &[], None, |step| {
        let judgement = step.judgement();
        assert!(step.resolved(&judgement).state.is_some());
    });
}

/// The mode is not one of the five fields a live authority overrides.
///
/// `LiveToolAuthority::new` leaves the mode at `Yolo`, which admits
/// everything without asking. If the assembling step copied the mode across
/// with the other fields, every child call would be admitted on the strength
/// of a default nobody chose.
#[test]
fn the_mode_is_the_callers_and_never_the_authoritys() {
    let bench = Bench::new();
    let live = a_yolo_authority();
    assert_eq!(live.permission_mode, PermissionMode::Yolo);
    bench.with_step(&[], &[], Some(&live), |step| {
        let judgement = step.judgement();
        assert_eq!(step.resolved(&judgement).mode, PermissionMode::Ask);
    });
}

/// The fields no live authority speaks for are the caller's, unchanged.
#[test]
fn what_a_live_authority_does_not_carry_is_left_where_it_was() {
    let bench = Bench::new();
    let live = an_authority(&[]);
    bench.with_step(&[], &[], Some(&live), |step| {
        let judgement = step.judgement();
        let resolved = step.resolved(&judgement);
        assert!(std::ptr::eq(resolved.scope, &bench.scope));
        assert!(std::ptr::eq(resolved.rules, &live.rules));
        assert!(std::ptr::eq(resolved.grants, &live.grants));
    });
}

#[test]
fn a_call_with_nothing_held_goes_down_the_ordinary_ladder() {
    let bench = Bench::new();
    let outcome = bench.with_step(&[], &[], None, |step| {
        futures_executor::block_on(step.tool_permission(
            &a_call("nothing_registers_this"),
            &serde_json::json!({}),
            None,
            None,
        ))
    });
    assert!(matches!(
        outcome.expect("the ordinary ladder answers"),
        PermissionOutcome::Admitted { .. }
    ));
}

/// A change to a file is admitted as the prepared change and not as the call.
///
/// Reaching this error is how the ordinary arm proves it went through
/// [`ResolvedAdmission::outcome`] rather than around it.
#[test]
fn a_change_to_a_file_is_not_admitted_as_the_call_that_asked_for_it() {
    let bench = Bench::new();
    let refused = bench.with_step(&[], &[], None, |step| {
        futures_executor::block_on(step.tool_permission(&a_call("write_file"), &serde_json::json!({}), None, None))
    });
    assert!(matches!(
        refused,
        Err(RevalidationError::Admission(
            trogonai_harness_tooling::ResolvedAdmissionError::FileMutationNotPrepared
        ))
    ));
}

/// A held action is re-read under the arm it was held for.
///
/// The two arms are told apart by what only one of them does: re-reading an
/// action a person answered scopes their approval to the call's own targets
/// first, so a name nothing answers to fails there instead of being admitted
/// by the ordinary ladder, which asks nothing about a name it does not know.
#[test]
fn a_held_action_is_re_read_rather_than_asked_afresh() {
    let bench = Bench::new();
    let held = LivePermissionRevalidation::Action {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval: HumanApprovalProvenance::Once,
    };
    let outcome = bench.with_step(&[], &[], None, |step| {
        futures_executor::block_on(step.tool_permission(
            &a_call("nothing_registers_this"),
            &serde_json::json!({}),
            None,
            Some(&held),
        ))
    });
    assert!(matches!(outcome, Err(RevalidationError::Target(_))));
}

#[test]
fn a_denied_change_to_a_file_is_refused_without_asking_anybody() {
    let bench = Bench::new();
    let outcome = bench.with_step(&[], &[], None, |step| {
        futures_executor::block_on(step.prepared_file_mutation_permission(
            FileMutationPreflight::Denied(None),
            &a_call("write_file"),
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
