//! Installing the subagent tool host for one persisted `trogonai-agent ask` session.
//!
//! A [`Runtime`] borrows the session store and its session host. The bundle owns everything the runtime borrows in a [`self_cell`], and the runtime itself is only ever reached through `&`, so several calls of one parallel group can be inside it at once. A child's turn runs against the calling context, which each call lends the runtime for as long as it runs.

#![allow(clippy::unnecessary_cast, dead_code)]

mod constants;

use std::sync::Arc;

use trogonai_harness_agent::subagent_execution::owner::ResumeAccess;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{
    ChildSessionStart, Runtime as SubagentHostRuntime,
};
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::{Clock, Entropy, Timer};
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_permissions::PermissionRuleSet;
use trogonai_harness_session::ResumeOptions;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::resume::NoImageRepair;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::Outcome;
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::command::Command;
use trogonai_harness_subagent::model_contract::managed_request_from_command;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::tool_host::managed::ManagedExecutionResult;
use trogonai_harness_subagent::tool_host::options::{CatalogSnapshotResolver, Defaults, ExecuteOptions};
use trogonai_harness_subagent::tool_host::status_publisher::ProgressSink;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, SessionId, ToolCallId};

use trogonai_harness_tooling::Registry as ToolRegistry;
use trogonai_harness_tooling::modes::Modes;

use super::bridge::RuleRevocation;
use super::run::AskContext;
use super::subagent_child::AskChild;
use constants::HELD_COMMIT_WAIT;
use std::rc::Rc;
use trogonai_harness_mcp::server_runtime::access_view::Viewer;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_subagent::tool_host::authority::capture_host_authority;
use trogonai_harness_subagent::tool_host::authority::{CapabilityPolicy, HostCapabilities, ModePolicy};
use trogonai_harness_types::ModeId;
use trogonai_harness_types::ToolName;

/// Clock, timer, entropy, cancel, and trace handles a [`SessionHost`] is built from.
struct HostParts {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Arc<dyn Entropy>,
    cancel: trogonai_harness_host::cancel::CancelToken,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
}

impl HostParts {
    fn from_context<T: HttpTransport + Clone + 'static>(ctx: &AskContext<'_, T>) -> Self {
        Self {
            clock: Arc::clone(&ctx.clock),
            timer: Arc::clone(&ctx.timer),
            entropy: Arc::clone(&ctx.entropy),
            cancel: ctx.cancel.clone(),
            tracer: Arc::clone(&ctx.tracer),
        }
    }

    fn session_host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// Host resolver state that outlives one stack frame, mirroring [`AskSubagentAuthority`].
struct StoredHostResolver {
    writable: Arc<std::sync::Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
    mcp: Arc<std::sync::Mutex<Option<McpRuntime>>>,
    mcp_seams: Option<Rc<crate::ask::mcp_seams::AskMcpSeams>>,
    session: Arc<std::sync::Mutex<SessionRuntime>>,
    permission_rules: PermissionRuleSet,
    mode_id: String,
    /// A copy of the modes the owning context's configuration borrows. That
    /// borrow is immutable for the configuration's whole life, so the copy
    /// always agrees with it, and owning it keeps the bundle free of the
    /// configuration's lifetime.
    mode_registry: Modes,
    tool_registry: std::rc::Rc<ToolRegistry>,
}

impl StoredHostResolver {
    pub fn new<T: HttpTransport + Clone + 'static>(ctx: &AskContext<'_, T>) -> Self {
        Self {
            writable: Arc::clone(&ctx.writable),
            mcp: Arc::clone(&ctx.mcp),
            mcp_seams: ctx.deps.mcp_seams.clone(),
            session: Arc::clone(&ctx.session),
            permission_rules: ctx.permission_rules.clone(),
            mode_id: ctx.mode_id.clone(),
            mode_registry: ctx.cfg.mode_registry.clone(),
            tool_registry: std::rc::Rc::new(ctx.deps.tool_registry.clone()),
        }
    }
}

impl HostResolver for StoredHostResolver {
    fn resolve(&self, root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        let writable_guard = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(writable) = writable_guard.as_ref() else {
            return Err(HostResolveError::Unavailable);
        };
        if writable.active_id() != root_id {
            return Err(HostResolveError::Unavailable);
        }

        let rules = &self.permission_rules;
        let revoked = RuleRevocation(rules);
        let mode_id = ModeId::new(&self.mode_id).map_err(|_| HostResolveError::Unavailable)?;
        let mode_registry = &self.mode_registry;

        let catalog = self
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(trogonai_harness_mcp::server_runtime::catalog_snapshot::CatalogSnapshot::of);
        let catalog = catalog.or_else(|| {
            self.mcp_seams
                .as_ref()
                .and_then(|seams| seams.leased_catalog(&self.mcp))
        });
        let (integrations, mcp_view) = match catalog {
            Some(catalog) => {
                let integrations = catalog
                    .tool_names(&revoked)
                    .into_iter()
                    .filter_map(|name| ToolName::new(name).ok())
                    .collect();
                let mcp_features = ToolName::new(trogonai_harness_tooling::mcp_features::MCP_FEATURES)
                    .expect("the shipped mcp_features name is a valid tool name");
                let features_visible = mode_registry.admits(&self.tool_registry, &mode_id, &mcp_features)
                    && !rules.denies_all_targets_for_tool(&mcp_features);
                let viewer = Viewer {
                    owner_id: root_id.as_str(),
                    parent_id: root_id.as_str(),
                    features_visible,
                };
                (integrations, Some(catalog.access_view(viewer, &revoked)))
            }
            None => (Vec::new(), None),
        };

        let permission_state = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .permissions()
            .clone();

        let policy = CapabilityPolicy {
            tools: &self.tool_registry,
            mode: ModePolicy::Active {
                modes: mode_registry,
                id: &mode_id,
            },
        };
        let capabilities = HostCapabilities {
            integrations,
            rules: rules.clone(),
            grants: SessionGrants::new(),
            permission_state,
            mcp_view,
        };
        Ok(capture_host_authority(policy, capabilities))
    }
}

self_cell::self_cell! {
    /// The clock, timer, entropy and cancel handles, and the [`SessionHost`]
    /// that borrows them.
    struct HostCell {
        owner: HostParts,
        #[covariant]
        dependent: SessionHost,
    }
}

/// Owned data the runtime borrows.
///
/// The store is a clone rather than a borrow of `AskContext::store`, because
/// the context is later written through `&mut`, and a runtime pointing into
/// it would be left holding an invalidated borrow.
/// Mirrors `trogonai_harness_acp/src/prompt/subagent_host.rs`'s `BundleStorage`.
///
/// There is no child runner here. A child's turn runs against the calling
/// [`AskContext`], which this bundle cannot borrow because the context owns
/// it, so each call passes the runtime an [`AskChild`] over its own context.
struct BundleStorage {
    store: SessionStore,
    host: HostCell,
    resolver: StoredHostResolver,
    child_start: ChildSessionStart,
    /// What isolating a child in a git worktree takes, when the run allows
    /// isolation at all.
    worktrees: trogonai_harness_agent::subagent_execution::tool_host_runtime::worktrees::WorktreeSupport,
}

impl BundleStorage {
    fn runtime(&self, root: SessionId) -> SubagentHostRuntime<'_> {
        SubagentHostRuntime::new(
            &self.store,
            self.host.borrow_dependent(),
            root,
            &self.resolver,
            &self.child_start,
        )
    }
}

self_cell::self_cell! {
    /// The storage and the runtime that borrows it, in one allocation.
    struct RuntimeCell {
        owner: BundleStorage,
        #[covariant]
        dependent: SubagentHostRuntime,
    }
}

/// Everything one root session's subagent tool talks to.
pub(crate) struct SubagentHostBundle {
    cell: RuntimeCell,
    resume: ResumeOptions,
}

impl SubagentHostBundle {
    /// Builds a host bundle when persistence is available.
    pub fn new<T: HttpTransport + Clone + 'static>(
        ctx: &AskContext<'_, T>,
        store: SessionStore,
        root_id: SessionId,
    ) -> Self {
        let storage = BundleStorage {
            store,
            host: HostCell::new(HostParts::from_context(ctx), HostParts::session_host),
            resolver: StoredHostResolver::new(ctx),
            worktrees: trogonai_harness_agent::subagent_execution::tool_host_runtime::worktrees::WorktreeSupport::new(
                ctx.subagent_worktrees.then(|| ctx.deps.host.clone()),
                trogonai_harness_host::selected_profile(ctx.environment.as_ref())
                    .ok()
                    .flatten()
                    .as_ref(),
            ),
            child_start: ChildSessionStart {
                options: ctx.log_options.clone(),
                wait: HeldCommitWait {
                    within: HELD_COMMIT_WAIT,
                    clock: Arc::clone(&ctx.clock),
                    timer: Arc::clone(&ctx.timer),
                    cancel: ctx.cancel.clone(),
                },
            },
        };
        let running_limit = ctx.running_subagent_limit;
        let cell = RuntimeCell::new(storage, |storage| {
            storage
                .runtime(root_id)
                .with_running_child_limit(running_limit)
                .with_worktree_support(&storage.worktrees)
        });
        Self {
            cell,
            resume: ResumeOptions {
                allow_large_legacy: false,
                seed_preferences: None,
                log: ctx.log_options.clone(),
                keep_recorded_workspace: false,
            },
        }
    }

    /// The runtime parent turns acknowledge through.
    #[must_use]
    pub(crate) fn runtime(&self) -> &SubagentHostRuntime<'_> {
        self.cell.borrow_dependent()
    }

    fn resume_access(&self) -> ResumeAccess<'_> {
        ResumeAccess {
            resume: &self.resume,
            images: &NoImageRepair,
            wait: &self.cell.borrow_owner().child_start.wait,
        }
    }

    fn execute_options<'call, T: HttpTransport + Clone + 'static>(
        ctx: &AskContext<'_, T>,
        caller_id: SessionId,
        invocation_id: &ToolCallId,
        progress: Option<&'call dyn ProgressSink>,
    ) -> ExecuteOptions<'call> {
        let model = ModelId::new(ctx.model.clone())
            .unwrap_or_else(|_| ModelId::new("anthropic/claude-sonnet-4").expect("fallback model name"));
        let catalog_ids = ctx.capability_resolver.catalog_ids();
        ExecuteOptions {
            caller_id,
            invocation_id: invocation_id.clone(),
            parent_permission_mode: ctx.permission_mode,
            root_user_intent_context: None,
            root_user_evidence: None,
            defaults: Defaults {
                provider: ctx.provider,
                model,
                effort: ctx.effort.clone(),
                fast_mode: ctx.fast_mode,
                service_tier: ctx.service_tier.effective(),
                conversation_language: ctx
                    .session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .conversation_language()
                    .clone(),
            },
            max_result_bytes: ctx.max_tool_result_bytes,
            timestamp_ms: UnixMillis::from_system_time(ctx.clock.now()).unwrap_or(UnixMillis::new(0)),
            relationship_approval_id: None,
            model_override_resolver: Box::new(CatalogSnapshotResolver::new(catalog_ids)),
            identity_epoch: None,
            progress,
        }
    }

    /// Runs one checked command on behalf of the model.
    pub(crate) async fn execute<T: HttpTransport + Clone + 'static>(
        &self,
        ctx: &AskContext<'_, T>,
        command: &Command,
        invocation_id: &ToolCallId,
        progress: Option<&dyn ProgressSink>,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> (Outcome, Option<trogonai_harness_types::SubagentStatus>) {
        let request = match managed_request_from_command(command) {
            Some(request) => Some(request),
            None => self.runtime().managed_steering_request(command).await,
        };
        if let Some(request) = request {
            return self
                .execute_managed_request(ctx, &request, invocation_id, progress, trace_parent)
                .await;
        }
        let Some(caller_id) = ctx.tool_session_id() else {
            return (
                Outcome::refused(invocation_id.as_str(), "caller_unavailable", false),
                None,
            );
        };
        let options = Self::execute_options(ctx, caller_id, invocation_id, progress);
        let runtime = self.runtime();
        let child = AskChild::bound(ctx, runtime).with_trace_parent(trace_parent);
        let access = self.resume_access();
        let mut command = command.clone();
        // A headless run has no owner pump between tool calls, so the child a
        // command starts has to run inside this call; executing without driving
        // left a persistent child queued for good and skipped the running cap.
        let envelope = runtime.execute_owned(&child, &access, &mut command, options).await;
        (outcome_from_envelope(invocation_id.as_str(), &envelope), None)
    }

    /// Runs one managed request on behalf of the model.
    pub(crate) async fn execute_managed_request<T: HttpTransport + Clone + 'static>(
        &self,
        ctx: &AskContext<'_, T>,
        request: &trogonai_harness_subagent::model_contract::ModelRequest,
        invocation_id: &ToolCallId,
        progress: Option<&dyn ProgressSink>,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> (Outcome, Option<trogonai_harness_types::SubagentStatus>) {
        let Some(caller_id) = ctx.tool_session_id() else {
            return (
                Outcome::refused(invocation_id.as_str(), "caller_unavailable", false),
                None,
            );
        };
        let options = Self::execute_options(ctx, caller_id, invocation_id, progress);
        let runtime = self.runtime();
        let child = AskChild::bound(ctx, runtime).with_trace_parent(trace_parent);
        let access = self.resume_access();
        // This call owns the child driver; no background task can settle a pending run.
        match runtime
            .execute_managed(&child, request, &options, false, &access)
            .await
        {
            Ok(result) => {
                let completion = result.final_status.clone();
                (outcome_from_managed(invocation_id.as_str(), result), completion)
            }
            Err(
                trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedRuntimeError::Cancelled,
            ) => (
                Outcome::refused(invocation_id.as_str(), "child_cancelled", false),
                None,
            ),
            Err(
                trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedRuntimeError::StopTooLate,
            ) => (
                Outcome::refused(invocation_id.as_str(), "child_stop_too_late", false),
                None,
            ),
            Err(
                trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedRuntimeError::YieldCapacity,
            ) => (
                Outcome::limit_refused(
                    invocation_id.as_str(),
                    trogonai_harness_subagent::child_limit::ChildLimit::WaitingChildren,
                ),
                None,
            ),
            Err(_) => (
                Outcome::refused(invocation_id.as_str(), "host_failure", true),
                None,
            ),
        }
    }
}

pub(crate) async fn recover_managed_children_after_parent_open<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
) -> std::io::Result<()> {
    let Some(store) = ctx.store.as_ref() else {
        return Ok(());
    };
    let root_id = ctx
        .writable
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|session| session.active_id().clone())
        .ok_or_else(|| std::io::Error::other("parent session writer is unavailable"))?;
    let mut capability = store
        .open_subagent_control_writable(&root_id)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let mut registry = trogonai_harness_subagent::child_state::Store::new(&mut capability, root_id);
    trogonai_harness_subagent::managed_owner::recover_interrupted(
        &mut registry,
        ctx.clock.as_ref(),
        ctx.timer.as_ref(),
        &ctx.cancel,
    )
    .await
    .map_err(|error| std::io::Error::other(error.to_string()))
}

/// Installs a subagent host when session persistence is open.
pub(crate) fn try_install_subagent_host<T: HttpTransport + Clone + 'static>(ctx: &mut AskContext<'_, T>) {
    let Some(store) = ctx.store.clone() else {
        return;
    };
    let Some(root_id) = ctx.tool_session_id() else {
        return;
    };
    let bundle = SubagentHostBundle::new(ctx, store, root_id);
    ctx.subagent_host = Some(Box::new(bundle));
}

/// Maps a managed dispatch's flat `{"ok":...,"result":...,"error_code":...}`
/// body straight to the [`Outcome`] the model sees.
///
/// This is deliberately not `outcome_from_envelope(invocation_id, &result.body)`: that function is built for the `Command`-dispatch surface's scheduler-identity envelope (`operation_id`/`child_id`/`status`, from `encode_result`/`tool_host.rs:246`), and reusing it here fabricates an `operation_id`, drops `child_id`, hardcodes `status: "created"` regardless of whether the child actually finished, and nests the whole flat body a second time under `requested`. `OutcomeReport::Reached`'s `verbatim` flag and `Outcome::with_verbatim` (the `Refused` counterpart) carry that through `Outcome::render`.
fn outcome_from_managed(invocation_id: &str, result: ManagedExecutionResult) -> Outcome {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&result.body) else {
        return Outcome::refused(invocation_id, "invalid_json", true);
    };
    let Some(ok) = value.get("ok").and_then(serde_json::Value::as_bool) else {
        return Outcome::refused(invocation_id, "invalid_envelope", true);
    };
    if !ok {
        let code = value
            .get("error_code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("host_failure");
        let retryable = value
            .get("retryable")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let reason = value
            .get("result")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        return Outcome::refused(invocation_id, code, retryable)
            .with_reason(reason)
            .with_verbatim(result.body);
    }
    Outcome {
        operation_id: OperationId::for_invocation(invocation_id),
        child_id: None,
        cursor: None,
        report: trogonai_harness_subagent::outcome::OutcomeReport::Reached {
            status: trogonai_harness_subagent::outcome::OutcomeStatus::Reached(
                trogonai_harness_subagent::operation::OutcomeCode::Created,
            ),
            requested: result.body,
            verbatim: true,
        },
    }
}

fn outcome_from_envelope(invocation_id: &str, envelope: &str) -> Outcome {
    // Three distinct conditions used to collapse into one "host_failure" code: the envelope was not JSON at all, the envelope was JSON but not the expected shape, and (below) a well-formed refusal that omitted its own `error_code`. Named after the sibling conventions already in the tree: `invalid_json` for the first (`trogonai-harness-mcp::project_config::Error::InvalidJson`, `trogonai-harness-agent::tool_admission`'s `"malformed_json"`), `invalid_envelope` for the second, matching `trogonai-harness-tools::subagent`'s `invalid_root`/ `invalid_field_type` family for "parsed, but not the shape expected".
    let Ok(value) = serde_json::from_str::<serde_json::Value>(envelope) else {
        return Outcome::refused(invocation_id, "invalid_json", true);
    };
    let Some(ok) = value.get("ok").and_then(serde_json::Value::as_bool) else {
        return Outcome::refused(invocation_id, "invalid_envelope", true);
    };
    if !ok {
        let code = value
            .get("error_code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("host_failure");
        let retryable = value
            .get("retryable")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        // A refusal rendered by `Outcome::render` carries its reason under `requested`.
        let reason = value
            .get("result")
            .and_then(serde_json::Value::as_str)
            .or_else(|| value.get("requested").and_then(serde_json::Value::as_str))
            .map(str::to_owned);
        return Outcome::refused(invocation_id, code, retryable).with_reason(reason);
    }
    let operation_id = value
        .get("operation_id")
        .and_then(serde_json::Value::as_str)
        .map_or_else(
            || OperationId::for_invocation(invocation_id),
            |text| OperationId::new(text).unwrap_or_else(|_| OperationId::for_invocation(invocation_id)),
        );
    let child_id = value
        .get("child_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|text| SessionId::new(text).ok());
    Outcome {
        operation_id,
        child_id,
        cursor: None,
        report: trogonai_harness_subagent::outcome::OutcomeReport::Reached {
            status: trogonai_harness_subagent::outcome::OutcomeStatus::Reached(
                trogonai_harness_subagent::operation::OutcomeCode::Created,
            ),
            requested: envelope.to_owned(),
            verbatim: false,
        },
    }
}

#[cfg(test)]
mod tests;
