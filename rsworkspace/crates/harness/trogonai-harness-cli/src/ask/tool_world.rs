//! Building the tool world one headless `ask` turn's calls run inside.
//!
//! Mirrors `crates/harness/trogonai-harness-acp/src/prompt/tool_world.rs`'s own assembly for the
//! ACP surface: the path resolver, the workspace targets, the command host,
//! the call judgement, the runtime classifier, the file target preparer, the
//! permission ladder and its asking wrapper, the preparation config, and the
//! tool dispatch seams built over all of it. A headless turn has no client to
//! hand hook state to, so this bundle is smaller than the ACP one in that
//! respect; it does have a dynamic MCP catalog, the same
//! [`super::mcp_bridge::HeadlessMcpAdmission`] value the admission machine's own
//! [`trogonai_harness_mcp::runtime::DynamicToolAdmission::has`] already answers, read a
//! second time as a [`trogonai_harness_tooling::call_target::DynamicToolCatalog`] so
//! [`trogonai_harness_tooling::call_target::CallJudgement`] asks the same live question
//! rather than the always-`false` [`trogonai_harness_tooling::call_target::NoDynamicTools`]
//! this bundle used to carry. The hook view/scope a turn's lifecycle context
//! needs are threaded in separately by whoever calls
//! [`assemble_ask_tool_world`] rather than carried on [`AskToolWorld`]
//! itself.
//!
//! [`AskToolWorld`]'s fields borrow from a handful of locals that in turn
//! borrow from each other, so no plain function can build one and return it
//! by value: the locals a caller would need to keep alive alongside it
//! cannot be named in the return type. [`assemble_ask_tool_world`] is a
//! `macro_rules!` for exactly this reason, expanding in statement position
//! the same way `assemble_tool_world!` does for ACP.

mod constants;

use std::cell::Cell;

use trogonai_harness_agent::permission_ladder::TurnCallPermission;
use trogonai_harness_agent::runtime_preparation::RuntimeClassifier;
use trogonai_harness_agent::step_dispatch::ToolDispatchSeams;
use trogonai_harness_agent::tool_preparation::PreparationConfig;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::Host;
use trogonai_harness_host::directory::{Directory, DirectoryTree};
use trogonai_harness_host::fs::FsError;
use trogonai_harness_permissions::Prompter;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::call_target::CallJudgement;
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_types::ToolCall;

use trogonai_harness_workspace::resolve::PathResolver;

use super::tool_permission::{NonInteractivePermissionRequiredError, UnaskedPermission};
use constants::NON_INTERACTIVE_PERMISSION_REQUIRED;

/// The host's directory tree, reached through the platform host the run
/// already carries.
///
/// [`Host::directories`] lends the tree; [`FileTargetPreparer::new`] wants to
/// own it. Holding the (cheaply cloned) host and answering `root` through it
/// is the one way to own a tree without a second accessor on `Host`.
pub(crate) struct AskHostTree(Host);

impl AskHostTree {
    pub(crate) const fn new(host: Host) -> Self {
        Self(host)
    }
}

#[async_trait::async_trait]
impl DirectoryTree for AskHostTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        match self.0.directories() {
            Some(tree) => tree.root().await,
            None => Err(FsError::Unsupported),
        }
    }
}

/// Deciding one call, then asking the person at the terminal when deciding
/// was not enough.
///
/// [`TurnCallPermission`] settles everything a rule, a grant, or a reviewer
/// can settle; what is left is a refusal naming what a person could grant.
/// [`trogonai_harness_tooling::permission_prompt::permission_outcome_asking`] turns that
/// refusal into a question and the answer into the outcome. Unlike ACP's own
/// `AcpCallPermission`, this borrows its prompter rather than owning one:
/// `AskContext` already implements [`Prompter`] itself, so there is no
/// transport-typed wrapper to construct or own here.
///
/// In [`PermissionMode::Ask`], a call that still needs a person after asking
/// ends the turn: nobody could be asked, and every further call the model
/// tries in its place would be refused the same way. `--auto` and full access
/// keep handing the refusal back to the model.
pub(crate) struct AskCallPermission<'a> {
    inner: &'a TurnCallPermission<'a>,
    judgement: &'a CallJudgement<'a>,
    prompter: &'a dyn Prompter,
    unasked: &'a dyn UnaskedPermission,
    mode: PermissionMode,
    next_request_id: Cell<u64>,
}

impl<'a> AskCallPermission<'a> {
    /// A ladder that settles with `inner`, asks through `prompter`, and ends
    /// the turn through `unasked` when nobody could answer under `mode`.
    #[must_use]
    pub(crate) const fn new(
        inner: &'a TurnCallPermission<'a>,
        judgement: &'a CallJudgement<'a>,
        prompter: &'a dyn Prompter,
        unasked: &'a dyn UnaskedPermission,
        mode: PermissionMode,
    ) -> Self {
        Self {
            inner,
            judgement,
            prompter,
            unasked,
            mode,
            next_request_id: Cell::new(1),
        }
    }

    fn next_request_id(&self) -> u64 {
        let id = self.next_request_id.get();
        self.next_request_id.set(id.wrapping_add(1));
        id
    }
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_agent::step_run::CallPermission for AskCallPermission<'_> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant trogonai_harness_agent::step_run::CallChange,
        authority: Option<&trogonai_harness_agent::runtime_deps::ResolvedLiveToolAuthority>,
        revalidation: Option<&trogonai_harness_agent::tool_contracts::LivePermissionRevalidation<'grant>>,
        review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailedError,
    > {
        let outcome = if change.prepared().is_some() {
            self.inner
                .decide_asking(
                    call,
                    change,
                    authority,
                    revalidation,
                    review,
                    Some((self.prompter, self.next_request_id())),
                )
                .await?
        } else {
            let settled = self.inner.decide(call, change, authority, revalidation, review).await?;
            self.ask(settled, self.judgement, call).await?
        };
        self.stop_when_unanswered(call, outcome)
    }

    async fn decide_nested<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant trogonai_harness_agent::step_run::CallChange,
        existence: &dyn trogonai_harness_tooling::call_target::DynamicToolCatalog,
        authority: Option<&trogonai_harness_agent::runtime_deps::ResolvedLiveToolAuthority>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailedError,
    > {
        if change.prepared().is_some() {
            return self
                .inner
                .decide_nested_asking(
                    call,
                    change,
                    existence,
                    authority,
                    Some((self.prompter, self.next_request_id())),
                )
                .await;
        }
        let settled = self.inner.decide_nested(call, change, existence, authority).await?;
        self.ask(settled, &self.judgement.judging_by(existence), call).await
    }
}

impl AskCallPermission<'_> {
    /// Ends the turn on a call that still needs a person after asking, in
    /// [`PermissionMode::Ask`]; any other outcome passes through.
    fn stop_when_unanswered<'grant>(
        &self,
        call: &ToolCall,
        outcome: trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailedError,
    > {
        let unanswered = trogonai_harness_tooling::permission_prompt::asks_a_person(&outcome);
        match (self.mode, unanswered) {
            (PermissionMode::Ask, true) => self.unasked.finish(call, self.mode, outcome).map_err(to_request_failed),
            _ => Ok(outcome),
        }
    }

    /// Puts a refusal a person could answer to them, and returns what they said.
    async fn ask<'grant>(
        &self,
        settled: trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        judgement: &CallJudgement<'_>,
        call: &ToolCall,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        trogonai_harness_agent::tool_admission::PermissionRequestFailedError,
    > {
        let arguments: serde_json::Value =
            serde_json::from_str(&call.arguments_json).unwrap_or(serde_json::Value::Null);
        trogonai_harness_tooling::permission_prompt::permission_outcome_asking(
            settled,
            judgement,
            Some(self.prompter),
            call,
            &arguments,
            self.next_request_id(),
            None,
        )
        .await
        .map_err(|error| {
            trogonai_harness_agent::tool_admission::PermissionRequestFailedError::Unavailable(error.to_string())
        })
    }
}

/// Names the stop the way a run's result reports it.
fn to_request_failed(
    _stopped: NonInteractivePermissionRequiredError,
) -> trogonai_harness_agent::tool_admission::PermissionRequestFailedError {
    trogonai_harness_agent::tool_admission::PermissionRequestFailedError::Unavailable(
        NON_INTERACTIVE_PERMISSION_REQUIRED.to_owned(),
    )
}

/// Everything one headless `ask` turn's tool calls are judged, decided, and
/// dispatched against, borrowed from [`assemble_ask_tool_world`]'s locals
/// for as long as they stay in scope.
#[expect(
    dead_code,
    reason = "every field but tool_seams mirrors the identically named public field on \
              trogonai_harness_acp::prompt::tool_world::ToolWorld, which this world is deliberately \
              shaped after; process_queued_prompt_default reads tool_seams alone, and the \
              macro's own let-bindings are what keep each value alive, so a caller reaching \
              for any other piece already has it by name"
)]
pub(crate) struct AskToolWorld<'w> {
    /// How a path argument becomes a target.
    pub(crate) resolver: &'w PathResolver,
    /// How a path argument becomes a target, folded with the workspace's own
    /// resolution rules.
    pub(crate) targets: &'w WorkspaceTargets,
    /// What a bare command is run against.
    pub(crate) command: &'w CommandHost<'w>,
    /// What a call is judged against before any rule is read.
    pub(crate) judgement: &'w CallJudgement<'w>,
    /// The questions the dispatch loop answers about a call.
    pub(crate) classifiers: &'w RuntimeClassifier<'w>,
    /// How a change to a file is read and resolved before anyone decides it.
    pub(crate) mutations: &'w FileTargetPreparer,
    /// What a rule, a grant or a reviewer settles about one call.
    pub(crate) ladder: &'w TurnCallPermission<'w>,
    /// [`ladder`](Self::ladder), wrapped to ask the person at the terminal
    /// when a rule alone does not settle a call.
    pub(crate) permission: &'w AskCallPermission<'w>,
    /// What a call is classified against, and whether the turn is still
    /// running.
    pub(crate) preparation: &'w PreparationConfig<'w>,
    /// Every seam one step's calls are dispatched through.
    pub(crate) tool_seams: &'w ToolDispatchSeams<'w>,
}

/// Assembles one headless `ask` turn's [`AskToolWorld`].
///
/// Expands in statement position: `$world` and every local it borrows from
/// are `let`-bound directly into the invoking function, so they live exactly
/// as long as that function's own locals do. `$ctx`, `$config`, `$queued`,
/// `$workspace_root` and `$access_scope` must each be a side-effect-free
/// place expression (a variable or a reference to one), since evaluating
/// them more than once is exactly as cheap and correct as evaluating them
/// the one time a plain function body would.
///
/// ```ignore
/// tool_world::assemble_ask_tool_world!(
///     world,
///     ctx: ctx,
///     config: &config,
///     queued: &queued,
///     workspace_root: &workspace_root,
///     access_scope: &access_scope,
///     login_shell: login_shell.as_deref(),
/// );
/// // `world: AskToolWorld<'_>` is now in scope alongside it.
/// ```
macro_rules! assemble_ask_tool_world {
    (
        $world:ident,
        ctx: $ctx:expr,
        config: $config:expr,
        queued: $queued:expr,
        workspace_root: $workspace_root:expr,
        access_scope: $access_scope:expr,
        login_shell: $login_shell:expr $(,)?
    ) => {
        let mode = ::trogonai_harness_types::ModeId::new($ctx.mode_id.clone())
            .unwrap_or_else(|_| unreachable!("AskContext::mode_id always names a registered mode"));

        let admission_call = ::trogonai_harness_types::ToolCall::local(
            const { ::trogonai_harness_types::ToolCallId::from_static($crate::ask::tool_world::ADMISSION_CALL_ID) },
            const { ::trogonai_harness_types::ToolName::from_static("bash") },
            "{}".to_owned(),
        );
        let machine_parts = match $ctx.tool_machine(&admission_call, &$queued.grants) {
            Some(parts) => parts,
            None => {
                return Err($crate::ask::run::ProcessQueuedPromptError {
                    message: "tool_machine is only built once a turn's session is open".to_owned(),
                });
            }
        };
        let mut machine = machine_parts.machine($ctx.clock.as_ref());
        let admission_mcp_caller: std::sync::Arc<dyn ::trogonai_harness_mcp::runtime::DynamicToolCaller> =
            std::sync::Arc::new($crate::ask::mcp_bridge::HeadlessMcpCaller {
                seams: $crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx($ctx),
                max_result_bytes: $ctx.max_tool_result_bytes,
            });
        machine.dynamic_tools = Some(&admission_mcp_caller);
        let admission_mcp_admission = $crate::ask::mcp_bridge::HeadlessMcpAdmission {
            seams: $crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx($ctx),
        };
        machine.admission = Some(&admission_mcp_admission);
        let advertised_dynamic_names: Vec<String> = Vec::new();
        let advertised_dynamic: Vec<::trogonai_harness_types::ToolName> = Vec::new();
        let admission = ::trogonai_harness_acp::prompt::tool_admission::AcpToolAdmission::new(
            &machine,
            $ctx.cfg.mode_registry,
            &mode,
            &advertised_dynamic_names,
        );
        let classifiers =
            ::trogonai_harness_agent::runtime_preparation::RuntimeClassifier::new(Some(&admission), Some(&admission));

        let resolver = ::trogonai_harness_workspace::resolve::PathResolver::new(std::sync::Arc::clone(&$ctx.files));
        let targets = ::trogonai_harness_permissions::target::WorkspaceTargets::new(
            ::trogonai_harness_workspace::resolve::PathResolver::new(std::sync::Arc::clone(&$ctx.files)),
        );
        let command = ::trogonai_harness_tooling::run_command::CommandHost {
            workspace_root: $workspace_root,
            resolver: &resolver,
            target_os: trogonai_harness_permissions::command_effect::TargetOs::current(),
            login_shell: $login_shell,
        };
        let judgement = ::trogonai_harness_tooling::call_target::CallJudgement {
            registry: &$ctx.deps.tool_registry,
            targets: &targets,
            context: machine.context,
            command: &command,
            dynamic: &admission_mcp_admission,
        };
        let review = ::trogonai_harness_tooling::automatic_review::AutomaticReview {
            reviewer: $ctx.auto_classifier.as_deref(),
            tracer: $ctx.tracer.as_ref(),
        };
        let mutations = ::trogonai_harness_permissions::mutation::FileTargetPreparer::new(std::sync::Arc::new(
            $crate::ask::tool_world::AskHostTree::new($ctx.deps.host.clone()),
        ));
        let ladder = ::trogonai_harness_agent::permission_ladder::TurnCallPermission::new(
            &judgement,
            &$ctx.permission_rules,
            $access_scope,
            None,
            &review,
            ::trogonai_harness_tooling::resolved_admission::HostSandboxDefault::default(),
            $queued.permission.mode,
            $queued.grants.clone(),
            &$crate::ask::agent_deps::AskRunsAlone,
            $ctx.tracer.as_ref(),
            ::trogonai_harness_host::trace::TraceContext::default(),
        );
        let permission =
            $crate::ask::tool_world::AskCallPermission::new(&ladder, &judgement, $ctx, $ctx, $queued.permission.mode);
        let preparation_config = ::trogonai_harness_agent::tool_preparation::PreparationConfig {
            judgement: &judgement,
            mutations: &mutations,
            advertised_dynamic: &advertised_dynamic,
            cancel: &$ctx.cancel,
            classifiers: &classifiers,
        };
        let context_turn_id =
            ::trogonai_harness_agent::context_contract::ContextTurnId::scoped("native-ask", $queued.turn_id.get());
        let language_surface = $ctx.language_surface();
        let tool_seams = ::trogonai_harness_agent::step_dispatch::ToolDispatchSeams {
            preparation: &preparation_config,
            permission: &permission,
            context: &$ctx.deps.context_registry,
            scope: ::trogonai_harness_agent::context_contract::ContextScope {
                turn: context_turn_id,
                workspace_root: $config.workspace_root(),
                access_scope: Some($access_scope),
                context_limits: &$config.context_limits,
            },
            executor: $ctx,
            validator: Some(&admission),
            availability: Some(&admission),
            run: ::trogonai_harness_agent::step_dispatch::GroupRunContext {
                root_user_intent: "",
                session_grants: &$queued.grants,
                advertised_dynamic_names: &advertised_dynamic_names,
                max_tool_result_bytes: $ctx.max_tool_result_bytes,
            },
            surfaces: ::trogonai_harness_agent::step_dispatch::SerialCallSurfaces {
                text: $ctx,
                diffs: None,
                commands: Some(&$crate::ask::agent_deps::NoCommandCompletionSignal),
                interactive: None,
                feedback: $ctx,
                committed: &$crate::ask::agent_deps::NoSecondaryFileSurface,
                deferred: None,
                language: language_surface.as_ref(),
            },
            // `trogonai-agent ask` runs one top-level turn with no subagent beneath it,
            // matching ACP's own top-level turn: `live_tool_authority` is
            // only ever set on a subagent's own turn.
            authority: None,
            skill_preparer: Some($ctx),
        };

        let $world = $crate::ask::tool_world::AskToolWorld {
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
        };
    };
}

pub(crate) use assemble_ask_tool_world;
pub(crate) use constants::ADMISSION_CALL_ID;

#[cfg(test)]
mod tests;
