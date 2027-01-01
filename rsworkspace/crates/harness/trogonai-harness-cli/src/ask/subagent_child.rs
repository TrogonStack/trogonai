//! Running a subagent child's turn on the `ask` context that started it.
//!
//! Child tool dispatch composes its own invocation authority rather than reusing the top-level
//! tool-world bundle.
//!
//! [`AskChild`] is built for each call by `crate::ask::subagent_host::SubagentHostBundle`, over
//! the calling [`AskContext`], and passed to the runtime for that call.

mod constants;

use std::cell::RefCell;
#[cfg(test)]
use std::rc::{Rc, Weak};
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_agent::model_call_plugin::ModelCallPlugin;
use trogonai_harness_agent::runtime_preparation::RuntimeClassifier;
use trogonai_harness_agent::subagent_adapter::context::{Config, ToolWorld};
use trogonai_harness_agent::subagent_adapter::run as run_child_turn;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::ChildRunner;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::Runtime;
use trogonai_harness_agent::subagent_execution::turn_context::TurnContext;
use trogonai_harness_agent::tool_presentation::ToolActionDescriber;
use trogonai_harness_contracts::DenialReason;
use trogonai_harness_contracts::failure::denial_reason;
use trogonai_harness_host::directory::{Directory, DirectoryTree};
use trogonai_harness_host::fs::FsError;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::{CancelToken, Host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::{AdmissionSnapshot, QueuedMessage};
use trogonai_harness_tooling::resolved_admission::HostSandboxDefault;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::PathResolver;
use trogonai_harness_workspace::root::WorkspaceRoot;

use super::run::AskContext;
use constants::CHILD_TOOL_WORLD_CALL_ID;

/// The host's directory tree, reached through the same [`Host`] a child's
/// tool calls run against.
///
/// A copy of `trogonai_harness_acp::prompt::subagent_child::ChildDirectoryTree`, needed
/// for the same reason: [`FileTargetPreparer::new`] wants to own a tree, and
/// [`Host::directories`] only lends one.
struct AskChildDirectoryTree(Host);

#[async_trait]
impl DirectoryTree for AskChildDirectoryTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        match self.0.directories() {
            Some(tree) => tree.root().await,
            None => Err(FsError::Unsupported),
        }
    }
}

/// What a person is told when a child's action needed an approval nobody could
/// give, as `(headline, reason, hint)`.
///
/// The root's own wording in `tool_permission` tells a person to rerun with a
/// different mode, which is advice about the root. A child's mode is whatever
/// its parent admitted it under, so the advice that holds for a child is the
/// part that does not depend on it: approve interactively, or write a rule.
const fn blocked_child_action_guidance() -> (&'static str, &'static str, &'static str) {
    (
        "trogonai-agent ask: a subagent's action needs approval, which a noninteractive run cannot ask for",
        "noninteractive_permission_prompt_unavailable",
        "trogonai-agent ask: the subagent was told the action did not run; use the interactive shell to approve it, or add a narrow matching permission rule before retrying\n",
    )
}

/// Tells the person running `ask` about each call in `turns` that was refused
/// for want of an approval.
///
/// Without this a refused child action reached only the child's model: the
/// person saw a subagent finish and nothing about what it had been unable to
/// do. It reads what the child's turn recorded rather than standing in the
/// permission path as a prompter, because a prompter being present changes
/// what a call that cannot be asked about settles on, and the refusal itself
/// is not what is being changed here.
fn report_blocked_child_actions<T: HttpTransport + Clone + 'static>(ctx: &AskContext<'_, T>, turns: &[HistoryTurn]) {
    let steps = turns
        .iter()
        .filter_map(HistoryTurn::execution)
        .flat_map(|execution| &execution.tool_steps);
    for step in steps {
        for result in &step.tool_results {
            if denial_reason(&result.output) != Some(DenialReason::PermissionRequired) {
                continue;
            }
            let Some(call) = step.tool_calls.iter().find(|call| call.id == result.call) else {
                continue;
            };
            // A file tool's label names no file unless it is handed one, and
            // "which file" is the whole of what a person needs here.
            let path = serde_json::from_str::<serde_json::Value>(&call.arguments_json)
                .ok()
                .and_then(|arguments| Some(arguments.get("path")?.as_str()?.to_owned()));
            let label = ctx.describe(call, path.as_deref(), &[]);
            let (headline, reason, hint) = blocked_child_action_guidance();
            ctx.write_blocked_action_guidance(headline, &label, reason, hint);
        }
    }
}

/// Runs a subagent child's turn through its parent's runtime.
///
/// Production calls build one per call and lend it to the runtime for as long
/// as the call runs. Fixtures use a weak runtime binding so its destructor still runs
/// while the runner and borrowed session services are alive.
pub(crate) struct AskChild<'call, T: HttpTransport + Clone + 'static> {
    ctx: &'call AskContext<'call, T>,
    runtime: RefCell<RuntimeBinding<'call>>,
    /// The span of the parent's tool call that started this child.
    trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
}

impl<'call, T: HttpTransport + Clone + 'static> AskChild<'call, T> {
    /// A runner over `ctx`, with no runtime to forward a child's calls
    /// through yet.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn new(ctx: &'call AskContext<'call, T>) -> Self {
        Self {
            ctx,
            runtime: RefCell::new(RuntimeBinding::Unbound),
            trace_parent: None,
        }
    }

    /// A runner over `ctx`, wired to the [`Runtime`] it is about to be lent to.
    #[must_use]
    pub(crate) fn bound(ctx: &'call AskContext<'call, T>, runtime: &'call Runtime<'call>) -> Self {
        Self {
            ctx,
            runtime: RefCell::new(RuntimeBinding::Borrowed(runtime)),
            trace_parent: None,
        }
    }

    /// Reports the child's turns under `span`, the parent's tool call that
    /// started it, when this process exports telemetry.
    #[must_use]
    pub(crate) const fn with_trace_parent(mut self, span: Option<trogonai_harness_telemetry::SpanContext>) -> Self {
        self.trace_parent = span;
        self
    }

    #[cfg(test)]
    fn bind_shared(&self, runtime: &Rc<Runtime<'call>>) {
        *self.runtime.borrow_mut() = RuntimeBinding::Shared(Rc::downgrade(runtime));
    }
}

enum RuntimeBinding<'call> {
    #[cfg(test)]
    Unbound,
    Borrowed(&'call Runtime<'call>),
    #[cfg(test)]
    Shared(Weak<Runtime<'call>>),
}

#[async_trait(?Send)]
impl<'call, T> ChildRunner for AskChild<'call, T>
where
    T: HttpTransport + Clone + 'static,
{
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &CancelToken,
        _communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        #[cfg(test)]
        let shared;
        let host = match &*self.runtime.borrow() {
            #[cfg(test)]
            RuntimeBinding::Unbound => return Err(ServiceError::ProviderFailed),
            RuntimeBinding::Borrowed(runtime) => *runtime,
            #[cfg(test)]
            RuntimeBinding::Shared(runtime) => {
                shared = runtime.upgrade().ok_or(ServiceError::ProviderFailed)?;
                shared.as_ref()
            }
        };

        // The child's own root, not the run's: an isolated child's session
        // records its worktree, and every tool below must land there.
        let Ok(project_root) = WorkspaceRoot::new(turn.workspace_root().as_path()) else {
            return Err(ServiceError::ProviderFailed);
        };
        let Ok(run_root) = WorkspaceRoot::new(self.ctx.workspace_root.clone()) else {
            return Err(ServiceError::ProviderFailed);
        };
        // The file tools were admitted to the run's root when they were
        // registered, so a child rooted elsewhere is given copies admitted to
        // its own root, or no turn at all; never the parent's.
        let child_tools = trogonai_harness_agent::workspace_tools::registry_for_root(
            &self.ctx.deps.tool_registry,
            run_root.as_path(),
            project_root.as_path(),
            self.ctx.deps.workspace_tools.as_deref(),
        )
        .map_err(|_| ServiceError::ProviderFailed)?;
        let Ok(api_key) = self.ctx.provider_credential() else {
            return Err(ServiceError::ProviderFailed);
        };

        let synthetic_call = ToolCall::local(
            const { ToolCallId::from_static(CHILD_TOOL_WORLD_CALL_ID) },
            const { ToolName::from_static("bash") },
            "{}".to_owned(),
        );
        let mut child_grants = SessionGrants::new();
        for grant in &admission.grants {
            child_grants.allow(grant.clone());
        }
        let tool_machine_parts = match self.ctx.tool_machine(&synthetic_call, &child_grants) {
            Some(parts) => parts.for_child(project_root.as_path().to_path_buf(), child_tools.clone()),
            None => {
                return Err(ServiceError::ProviderFailed);
            }
        };
        let resolver = PathResolver::new(Arc::clone(&self.ctx.files));
        let targets = WorkspaceTargets::new(PathResolver::new(Arc::clone(&self.ctx.files)));
        let mutations = FileTargetPreparer::new(Arc::new(AskChildDirectoryTree(self.ctx.deps.host.clone())));
        let classifiers = RuntimeClassifier::new(None, None);
        let command_shell = self.ctx.cfg.command_shell.command_shell().await;
        let login_shell = command_shell.configured();
        let mcp_seams = crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx(self.ctx);
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "MCP callers stay on the child's executor thread"
        )]
        let mcp_caller: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCaller> =
            Arc::new(crate::ask::mcp_bridge::HeadlessMcpCaller {
                seams: mcp_seams.clone(),
                max_result_bytes: self.ctx.max_tool_result_bytes,
            });
        let mcp_admission = crate::ask::mcp_bridge::HeadlessMcpAdmission {
            seams: mcp_seams.clone(),
        };
        let mcp_catalog = crate::ask::mcp_bridge::HeadlessMcpCatalog { seams: mcp_seams };
        let managed_skills = trogonai_harness_host::selected_profile(self.ctx.environment.as_ref())
            .ok()
            .flatten()
            .map(|profile| profile.managed_skills_dir())
            .unwrap_or_default();
        let mut capability_search =
            trogonai_harness_tools::capability_search::CapabilitySearchTool::new(managed_skills)
                .with_symlink_authorities(self.ctx.cfg.skill_symlink_authorities.clone());
        if self.ctx.no_skills {
            capability_search = capability_search.without_skills();
        }
        let file_mutations = self.ctx.deps.host.directories().map(|directories| {
            trogonai_harness_agent::tool_runtime::FileMutationMachine {
                environment: trogonai_harness_tooling::mutation_commit::ApplyEnvironment {
                    directories,
                    entropy: self.ctx.entropy.as_ref(),
                    clock: self.ctx.clock.as_ref(),
                    cancel,
                },
                tracer: self.ctx.tracer.as_ref(),
            }
        });
        let tools = ToolWorld {
            dispatcher: tool_machine_parts.dispatcher(),
            tool_context: tool_machine_parts.context(),
            dynamic_tools: Some(&mcp_caller),
            admission: Some(&mcp_admission),
            catalog: Some(&mcp_catalog),
            capability_search: Some(&capability_search),
            file_mutations: file_mutations.as_ref(),
            journal: self.ctx.journal.as_deref(),
            workspace_root: &project_root,
            targets: &targets,
            resolver: &resolver,
            mutations: &mutations,
            classifiers: &classifiers,
            project: &self.ctx.deps.context_registry,
            reviewer: self.ctx.auto_classifier.as_deref(),
            sandbox_default: HostSandboxDefault::default(),
            target_os: TargetOs::current(),
            login_shell,
        };

        let child_projection = crate::ask::run::advertise_within_mode(
            self.ctx.cfg.mode_registry,
            &self.ctx.deps.tool_registry,
            &self.ctx.deps.host,
            &self.ctx.mode_id,
            &admission.rules,
            admission.permission_mode,
        );

        let local_usage = self.ctx.local_usage(admission.model.as_str());
        let prompt_policy = self
            .ctx
            .cfg
            .prompt_policy
            .for_route(&self.ctx.provider, &admission.model);
        let config = Config {
            host,
            tools,
            system_prompt: prompt_policy.system_prompt().to_owned(),
            skills_prompt_section: self.ctx.subagent_skills_prompt.clone(),
            skills_omitted: self.ctx.subagent_skills_omitted,
            explicit_skills_prompt_section: self.ctx.subagent_explicit_skills_prompt.clone(),
            turn_guidance: prompt_policy.turn_guidance().to_owned(),
            definition: Some(prompt_policy.digest()),
            custom_tool_guidance: child_projection.guidance,
            context_providers: &[],
            context_enabled: self.ctx.context_enabled,
            project_context: self.ctx.model_visible_project_context().to_owned(),
            lifecycle_view: self.ctx.lifecycle_view.clone(),
            authorization: api_key.into(),
            credential_source: self.ctx.credential_source,
            account_id: self.ctx.account_id.clone(),
            max_tool_result_bytes: Some(self.ctx.max_tool_result_bytes),
            first_call_tool_choice: self.ctx.first_call_tool_choice.clone(),
            fast_mode: self.ctx.fast_mode,
            service_tier: self
                .ctx
                .service_tier
                .process_override
                .unwrap_or_else(|| turn.service_tier_preference()),
            routing: self.ctx.provider_routing.clone(),
            workspace_root: Some(project_root.clone()),
            gateway_retry_count: self.ctx.cfg.gateway_retry_count,
            gateway_chat_url: trogonai_harness_gateway::endpoint::ChatUrl::resolve(
                trogonai_harness_gateway::endpoint::ChatUrl::default(),
                Some(self.ctx.cfg.gateway_chat_url),
            ),
            // A child is held to the run's cap and to its own, whichever is
            // tighter: delegating must not be a way around either.
            agent_step_limit: self.ctx.agent_step_limit.tighter(self.ctx.subagent_step_limit),
            turn_tokens: self.ctx.turn_tokens,
            // A child has no ceiling of its own here; it draws on the run's.
            session_tokens: trogonai_harness_config::MaxSessionTokens::Unbounded,
            parent_budget: Some(trogonai_harness_agent::session_spend::SessionBudget::new(
                self.ctx.tokens_spent(),
                self.ctx.session_tokens,
                None,
            )),
            access_scope: Some(self.ctx.workspace_access.scope(project_root.clone())),
            context_limits: self.ctx.context_limits,
            agent_stream_provider: trogonai_harness_agent::attempt_loop::TurnProviders::serving(self.ctx),
            provider: self.ctx.provider,
            capabilities: self.ctx.capability_resolver.as_ref(),
            tool_registry: &child_tools,
            local_usage: local_usage
                .as_ref()
                .map(|local| local as &dyn trogonai_harness_agent::runtime_deps::UsageTally),
            observation: None,
            parent_calls: self.ctx.network_journal.as_deref().map(|journal| {
                trogonai_harness_agent::subagent_adapter::context::ParentCalls {
                    journal,
                    turn: std::num::NonZeroU64::new(self.ctx.active_turn_id),
                }
            }),
            telemetry: self.trace_parent.and_then(|parent| {
                crate::otlp_export_selection::child_telemetry(
                    parent,
                    turn.child_id().cloned(),
                    &self.ctx.clock,
                    &self.ctx.entropy,
                )
            }),
            run_clock: self.ctx.run_clock,
            model_call: self
                .ctx
                .model_call_plugin
                .borrow()
                .as_ref()
                .map(ModelCallPlugin::child_hook),
        };

        // No prompter: a parent's answer cannot be delivered back to a managed
        // child, so a call of the child's that needs approval is refused. The
        // person is told afterwards, from what the turn recorded.
        let turns_before = turn.session_runtime().history_len();
        let result = run_child_turn(config, turn, message, admission, cancel).await;
        // A turn that compacted its history has nothing left at this offset,
        // and reports nothing rather than repeating an earlier turn's calls.
        let ran = turn.session_runtime().history().get(turns_before..).unwrap_or_default();
        report_blocked_child_actions(self.ctx, ran);
        result
    }
}

#[cfg(test)]
mod outcome_tests;

#[cfg(test)]
mod model_call_tests;

#[cfg(test)]
mod tests;
