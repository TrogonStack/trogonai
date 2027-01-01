//! Building the tool world one turn's calls run inside.
//!
//! [`ToolWorld`]'s fields borrow from a dozen locals that in turn borrow from
//! each other, so no plain function can build one and return it by value:
//! the locals a caller would need to keep alive alongside it cannot be named
//! in the return type. [`assemble_tool_world`] is a `macro_rules!` for
//! exactly this reason. Expanded in statement position, it `let`-binds those
//! locals directly into the caller's own stack frame and binds the finished
//! [`ToolWorld`] alongside them, the same way a hand-written prelude would,
//! so a borrow through it never has to outlive anything.

use std::cell::RefCell;
use std::rc::Rc;

use trogonai_harness_agent::permission_ladder::TurnCallPermission;
use trogonai_harness_agent::runtime_preparation::RuntimeClassifier;
use trogonai_harness_agent::step_dispatch::ToolDispatchSeams;
use trogonai_harness_agent::tool_preparation::PreparationConfig;
use trogonai_harness_contracts::hook::Scope;
use trogonai_harness_host::Host;
use trogonai_harness_host::directory::{Directory, DirectoryTree};
use trogonai_harness_host::fs::FsError;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::call_target::{CallJudgement, DynamicToolCatalog};
use trogonai_harness_tooling::hooks::HookRuntimeView;
use trogonai_harness_tooling::permission_prompt::permission_outcome_asking;
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_types::{ToolCall, ToolName};
use trogonai_harness_workspace::resolve::PathResolver;

use crate::hooks::PermissionVerdict;
use crate::prompt::context::AcpContext;
use crate::prompt::mcp_bridge::mcp_has_tool;
use crate::prompt::prompter::AcpPrompter;
use crate::prompt::tool_execution::dynamic_mcp_tool_admission;

mod constants;
pub(crate) use constants::ADMISSION_CALL_ID;

/// The host's directory tree, reached through the platform host the
/// connection already lends every tool call.
///
/// [`Host::directories`] lends the tree; [`FileTargetPreparer::new`] wants to
/// own it. Holding the (cheaply cloned) host and answering `root` through it
/// is the one way to own a tree without a second accessor on `Host`.
pub(crate) struct HostTree(Host);

#[async_trait::async_trait]
impl DirectoryTree for HostTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        match self.0.directories() {
            Some(tree) => tree.root().await,
            None => Err(FsError::Unsupported),
        }
    }
}

/// Deciding one call, then asking the client when deciding was not enough.
///
/// [`TurnCallPermission`] settles everything a
/// rule, a grant, or a reviewer can settle; what is left is a refusal naming
/// what a person could grant. [`permission_outcome_asking`] turns that
/// refusal into a question over `session/request_permission` and the answer
/// into the outcome.
pub struct AcpCallPermission<'a, Transport> {
    inner: &'a TurnCallPermission<'a>,
    judgement: &'a CallJudgement<'a>,
    prompter: AcpPrompter<Transport>,
    next_request_id: std::cell::Cell<u64>,
}

impl<'a, Transport> AcpCallPermission<'a, Transport> {
    /// A ladder that settles with `inner` and asks through `prompter`.
    #[must_use]
    pub const fn new(
        inner: &'a TurnCallPermission<'a>,
        judgement: &'a CallJudgement<'a>,
        prompter: AcpPrompter<Transport>,
    ) -> Self {
        Self {
            inner,
            judgement,
            prompter,
            next_request_id: std::cell::Cell::new(1),
        }
    }

    fn next_request_id(&self) -> u64 {
        let id = self.next_request_id.get();
        self.next_request_id.set(id.wrapping_add(1));
        id
    }

    /// Puts a refusal a person could answer to the client, and returns what
    /// they said.
    async fn ask<'grant>(
        &self,
        settled: trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        judgement: &CallJudgement<'_>,
        call: &ToolCall,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailed,
    > {
        let arguments: serde_json::Value =
            serde_json::from_str(&call.arguments_json).unwrap_or(serde_json::Value::Null);
        permission_outcome_asking(
            settled,
            judgement,
            Some(&self.prompter as &dyn trogonai_harness_permissions::prompter::Prompter),
            call,
            &arguments,
            self.next_request_id(),
            None,
        )
        .await
        .map_err(|error| {
            trogonai_harness_agent::tool_admission::PermissionRequestFailed::Unavailable(error.to_string())
        })
    }
}

#[async_trait::async_trait(?Send)]
impl<Transport> trogonai_harness_agent::step_run::CallPermission for AcpCallPermission<'_, Transport> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant trogonai_harness_agent::step_run::CallChange,
        authority: Option<&trogonai_harness_agent::runtime_deps::ResolvedLiveToolAuthority>,
        revalidation: Option<&trogonai_harness_agent::tool_contracts::LivePermissionRevalidation<'grant>>,
        review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailed,
    > {
        let evaluation = self.prompter.permission_evaluation(call);
        let outcome = if let Some(reason) = self.prompter.hosted_tool_restriction(call) {
            Ok(trogonai_harness_tooling::command_admission::PermissionOutcome::tool_failure(reason))
        } else if change.prepared().is_some() {
            self.inner
                .decide_asking(
                    call,
                    change,
                    authority,
                    revalidation,
                    review,
                    Some((&self.prompter, self.next_request_id())),
                )
                .await
        } else {
            let settled = self.inner.decide(call, change, authority, revalidation, review).await?;
            self.ask(settled, self.judgement, call).await
        };
        if let Some(evaluation) = evaluation {
            evaluation.end(verdict(&outcome));
        }
        outcome
    }

    async fn decide_nested<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant trogonai_harness_agent::step_run::CallChange,
        existence: &dyn trogonai_harness_tooling::call_target::DynamicToolCatalog,
        authority: Option<&trogonai_harness_agent::runtime_deps::ResolvedLiveToolAuthority>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailed,
    > {
        let evaluation = self.prompter.permission_evaluation(call);
        let outcome = if change.prepared().is_some() {
            self.inner
                .decide_nested_asking(
                    call,
                    change,
                    existence,
                    authority,
                    Some((&self.prompter, self.next_request_id())),
                )
                .await
        } else {
            let settled = self.inner.decide_nested(call, change, existence, authority).await?;
            let judgement = self.judgement.judging_by(existence);
            self.ask(settled, &judgement, call).await
        };
        self.prompter.close_nested_question(
            call,
            matches!(
                outcome,
                Ok(trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted { .. })
            ),
        );
        if let Some(evaluation) = evaluation {
            evaluation.end(verdict(&outcome));
        }
        outcome
    }
}

/// What the hooks are told a permission evaluation came to.
fn verdict(
    outcome: &Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'_>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailed,
    >,
) -> PermissionVerdict {
    match outcome {
        Ok(trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted { human_approval, .. }) => {
            PermissionVerdict::Allowed(*human_approval)
        }
        Ok(trogonai_harness_tooling::command_admission::PermissionOutcome::Refused { denial, .. }) => {
            PermissionVerdict::Denied(*denial)
        }
        Err(_) => PermissionVerdict::Failed,
    }
}

/// Whether a call names a tool the session's own MCP runtime is advertising,
/// judged the way
/// [`crate::prompt::tool_execution::lifecycle_dynamic_mcp_tool_available`]
/// does.
///
/// [`CallJudgement::dynamic`] wants this as `&dyn DynamicToolCatalog`; a
/// build with no MCP runtime at all answers `false` the same way that
/// function already does on a host whose session never holds one, so no
/// platform split is needed here. Borrows the turn only long enough to
/// resolve [`crate::prompt::tool_execution::dynamic_mcp_tool_admission`]
/// synchronously, the same short-borrow shape [`AcpCallPermission`] and
/// [`crate::prompt::tool_outcome::AcpToolOutcomes`] already use, then awaits
/// against the owned MCP handle that call returns.
pub(crate) struct AcpDynamicTools<'w, Transport> {
    turn: &'w Rc<RefCell<AcpContext<Transport>>>,
    advertised: &'w [ToolName],
}

impl<'w, Transport> AcpDynamicTools<'w, Transport> {
    pub(crate) const fn new(turn: &'w Rc<RefCell<AcpContext<Transport>>>, advertised: &'w [ToolName]) -> Self {
        Self { turn, advertised }
    }
}

#[async_trait::async_trait(?Send)]
impl<Transport> DynamicToolCatalog for AcpDynamicTools<'_, Transport> {
    async fn is_available(&self, name: &ToolName) -> bool {
        let broker = self.turn.borrow().handles().mcp_broker.clone();
        if let Some(broker) = broker {
            return broker
                .has(name.as_str(), trogonai_harness_mcp::runtime::Access::Unrestricted)
                .await;
        }
        let admission = {
            let ctx = self.turn.borrow();
            if ctx.native_mcp_admission.is_some() {
                if !ctx.mcp_advertisement.contains(name) {
                    return false;
                }
                Some(ctx.handles().session.mcp.clone())
            } else {
                dynamic_mcp_tool_admission(&ctx, name, self.advertised)
            }
        };
        let Some(mcp) = admission else {
            return false;
        };
        mcp_has_tool(&mcp, name.as_str(), Access::Unrestricted).await
    }
}

/// Everything one ACP turn's tool calls are judged, decided, and dispatched
/// against, borrowed from [`assemble_tool_world`]'s locals for as long as
/// they stay in scope.
pub struct ToolWorld<'w, Transport> {
    /// How a path argument becomes a target.
    pub resolver: &'w PathResolver,
    /// How a path argument becomes a target, folded with the workspace's own
    /// resolution rules.
    pub targets: &'w WorkspaceTargets,
    /// What a bare command is run against.
    pub command: &'w CommandHost<'w>,
    /// What a call is judged against before any rule is read.
    pub judgement: &'w CallJudgement<'w>,
    /// The questions the dispatch loop answers about a call.
    pub classifiers: &'w RuntimeClassifier<'w>,
    /// How a change to a file is read and resolved before anyone decides it.
    pub mutations: &'w FileTargetPreparer,
    /// What a rule, a grant or a reviewer settles about one call.
    pub ladder: &'w TurnCallPermission<'w>,
    /// [`ladder`](Self::ladder), wrapped to ask the client when a rule alone
    /// does not settle a call.
    pub permission: &'w AcpCallPermission<'w, Transport>,
    /// What a call is classified against, and whether the turn is still
    /// running.
    pub preparation: &'w PreparationConfig<'w>,
    /// Every seam one step's calls are dispatched through.
    pub tool_seams: &'w ToolDispatchSeams<'w>,
    /// The hook runtime this turn's lifecycle events are announced to.
    pub hooks: &'w HookRuntimeView,
    /// Where this turn's lifecycle events are announced as having happened.
    pub scope: &'w Scope,
}

/// Assembles one turn's [`ToolWorld`], so a parent turn and a child turn
/// dispatched from inside an ACP session build the bundle identically
/// instead of keeping two copies that could drift.
///
/// Expands in statement position: `$world` and every local it borrows from
/// are `let`-bound directly into the invoking function, so they live exactly
/// as long as that function's own locals do. `$handles`, `$turn`, `$shared`,
/// `$outcomes`, `$workspace_root`, `$config` and `$access_scope` must each be
/// a side-effect-free place expression (a variable or a reference to one, as
/// in the example below), since evaluating them more than once is exactly as
/// cheap and correct as evaluating them the one time a plain function body
/// would.
///
/// ```ignore
/// tool_world::assemble_tool_world!(
///     world,
///     handles: &handles,
///     turn: &turn,
///     shared: &shared,
///     outcomes: &outcomes,
///     workspace_root: &workspace_root,
///     config: &config,
///     access_scope: &access_scope,
/// );
/// // `world: ToolWorld<'_, _>` is now in scope alongside it.
/// ```
macro_rules! assemble_tool_world {
    (
        $world:ident,
        handles: $handles:expr,
        turn: $turn:expr,
        shared: $shared:expr,
        outcomes: $outcomes:expr,
        workspace_root: $workspace_root:expr,
        config: $config:expr,
        access_scope: $access_scope:expr,
        active_registry: $active_registry:expr $(,)?
    ) => {
        let (permission_rules, session_grants, max_tool_result_bytes) = {
            let settings = $handles.session.settings();
            (
                settings.permission_rules.clone(),
                settings.session_grants.clone(),
                settings.max_tool_result_bytes,
            )
        };
        let (mode, permission_mode) = {
            let context = $turn.borrow();
            let captured = context.captured();
            (captured.mode.clone(), captured.permission_mode)
        };

        let admission_call = ::trogonai_harness_types::ToolCall::local(
            const { ::trogonai_harness_types::ToolCallId::from_static($crate::prompt::tool_world::ADMISSION_CALL_ID) },
            const { ::trogonai_harness_types::ToolName::from_static("bash") },
            "{}".to_owned(),
        );
        let machine_parts = $turn.borrow().tool_machine(&admission_call);
        let machine = machine_parts.machine($handles.host.clock.as_ref());
        let advertised_dynamic_names: Vec<String> = Vec::new();
        let advertised_dynamic: Vec<::trogonai_harness_types::ToolName> = Vec::new();
        let admission = $crate::prompt::tool_admission::AcpToolAdmission::new(
            &machine,
            &$handles.cfg.mode_registry,
            &mode,
            &advertised_dynamic_names,
        );
        let classifiers =
            ::trogonai_harness_agent::runtime_preparation::RuntimeClassifier::new(Some(&admission), Some(&admission));

        let resolver = $handles.host.tool_path_resolver();
        let targets = ::trogonai_harness_permissions::target::WorkspaceTargets::new($handles.host.tool_path_resolver());
        let command = ::trogonai_harness_tooling::run_command::CommandHost {
            workspace_root: $workspace_root,
            resolver: &resolver,
            target_os: trogonai_harness_permissions::command_effect::TargetOs::current(),
            login_shell: $handles.host.login_shell.as_deref(),
        };
        let dynamic_tools = $crate::prompt::tool_world::AcpDynamicTools::new($turn, &advertised_dynamic);
        let judgement = ::trogonai_harness_tooling::call_target::CallJudgement {
            registry: $active_registry,
            targets: &targets,
            context: machine.context,
            command: &command,
            dynamic: &dynamic_tools,
        };
        let tracer = std::sync::Arc::clone(&$handles.host.tracer);
        let permission_reviewer = $handles.connection.borrow().permission_reviewer.clone();
        let review = ::trogonai_harness_tooling::automatic_review::AutomaticReview {
            reviewer: permission_reviewer.as_deref(),
            tracer: tracer.as_ref(),
        };
        let mutations = ::trogonai_harness_permissions::mutation::FileTargetPreparer::new(std::sync::Arc::new(
            $crate::prompt::tool_world::HostTree::new($handles.host.tool_host()),
        ));
        let ladder = ::trogonai_harness_agent::permission_ladder::TurnCallPermission::new(
            &judgement,
            &permission_rules,
            $access_scope,
            None,
            &review,
            ::trogonai_harness_tooling::resolved_admission::HostSandboxDefault::default(),
            permission_mode,
            session_grants.clone(),
            $shared,
            tracer.as_ref(),
            ::trogonai_harness_host::trace::TraceContext::default(),
        );
        let ladder = match $handles.cfg.approval_policy.as_deref() {
            Some(policy) => ladder.with_approval_policy(policy),
            None => ladder,
        };
        let permission = $crate::prompt::tool_world::AcpCallPermission::new(
            &ladder,
            &judgement,
            $crate::prompt::prompter::AcpPrompter::new(std::rc::Rc::clone($turn)),
        );
        let preparation_config = ::trogonai_harness_agent::tool_preparation::PreparationConfig {
            judgement: &judgement,
            mutations: &mutations,
            advertised_dynamic: &advertised_dynamic,
            cancel: &$config.cancel,
            classifiers: &classifiers,
        };
        let context_turn_id = ::trogonai_harness_agent::context_contract::ContextTurnId::scoped(
            $handles.session.session_id.as_str(),
            $turn.borrow().turn_id().get(),
        );
        let committed = $crate::prompt::committed_files::ChangesTheClientDraws;
        let language_surface = $handles.session.language.as_ref().map(|language| {
            ::trogonai_harness_agent::language_diagnostics::LanguageSurface {
                services: language.services.as_ref(),
                session: $handles.session.session_id.clone(),
                deadline: language.deadline,
                workspace_root: Some(($workspace_root).clone()),
            }
        });
        let tool_seams = ::trogonai_harness_agent::step_dispatch::ToolDispatchSeams {
            preparation: &preparation_config,
            permission: &permission,
            context: &$handles.cfg.context_registry,
            scope: ::trogonai_harness_agent::context_contract::ContextScope {
                turn: context_turn_id,
                workspace_root: $config.workspace_root(),
                access_scope: Some($access_scope),
                context_limits: &$config.context_limits,
            },
            executor: $shared,
            validator: Some(&admission),
            availability: Some(&admission),
            run: ::trogonai_harness_agent::step_dispatch::GroupRunContext {
                root_user_intent: "",
                session_grants: &session_grants,
                advertised_dynamic_names: &advertised_dynamic_names,
                max_tool_result_bytes: max_tool_result_bytes.max_bytes,
            },
            surfaces: ::trogonai_harness_agent::step_dispatch::SerialCallSurfaces {
                text: $shared,
                diffs: Some($shared),
                commands: Some($shared),
                interactive: None,
                feedback: $shared,
                committed: &committed,
                deferred: Some($outcomes),
                language: language_surface.as_ref(),
            },
            // This top-level turn has no child-turn lease authority; subagent
            // adapters supply that authority only within the child's own turn.
            authority: None,
            skill_preparer: None,
        };

        let hooks = $handles.connection.borrow().lifecycle_view.clone();
        let scope = ::trogonai_harness_contracts::hook::Scope::acp($workspace_root.as_path().to_path_buf())
            .in_session($handles.session.session_id.clone());

        let $world = $crate::prompt::tool_world::ToolWorld {
            resolver: &resolver,
            targets: &targets,
            command: &command,
            judgement: &judgement,
            classifiers: &classifiers,
            mutations: &mutations,
            ladder: &ladder,
            permission: &permission,
            preparation: &preparation_config,
            tool_seams: &tool_seams,
            hooks: &hooks,
            scope: &scope,
        };
    };
}

pub(crate) use assemble_tool_world;

impl HostTree {
    pub(crate) const fn new(host: Host) -> Self {
        Self(host)
    }
}

#[cfg(test)]
mod tests;
