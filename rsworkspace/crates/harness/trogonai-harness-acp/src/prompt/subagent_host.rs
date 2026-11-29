//! Installing the subagent tool host for one persisted ACP session.
//!
//! Mirrors `trogonai-harness-cli`'s ask `subagent_host` in shape: a [`Runtime`](SubagentHostRuntime) borrows the
//! session store, its session host and the authority resolver. The bundle owns
//! everything the runtime borrows in one shared allocation, and the runtime
//! itself is only ever reached through `&`, so several calls of one parallel
//! group can be inside it at once. The runner a child's turn goes through is
//! built per call over that call's detached [`AcpContext`].

#![allow(dead_code)]

use crate::subagent_backend::SubagentBackendFamily;
use std::rc::Rc;
use std::sync::Arc;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::RuntimeBackend;

use async_trait::async_trait;
use trogonai_harness_agent::subagent_execution::owner::ResumeAccess;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{
    ChildSessionStart, Runtime as SubagentHostRuntime,
};
use trogonai_harness_gateway::capabilities::CapabilityResolver;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::{Clock, Entropy, Timer};
use trogonai_harness_session::ResumeOptions;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::resume::NoImageRepair;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::child_limit::ChildLimit;
use trogonai_harness_subagent::command::Command;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::model_contract::{ModelRequest, managed_request_from_command};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::tool_host::managed::ManagedExecutionResult;
use trogonai_harness_subagent::tool_host::options::{CatalogSnapshotResolver, Defaults, ExecuteOptions};
use trogonai_harness_subagent::tool_host::status_publisher::ProgressSink;
use trogonai_harness_subagent::{AdmissionSnapshot, Outcome, QueuedMessage};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, SubagentStatus, ToolCallId};

use crate::hooks::{ChildWork, Delegation, DelegationPhase};
use crate::prompt::context::AcpContext;
use crate::prompt::subagent_child::SubagentChild;
use crate::prompt_seam::PromptHandles;
use crate::subagent_authority::SubagentAuthority;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::{DelegationNote, DelegationStep};

mod constants;
use constants::HELD_COMMIT_WAIT;

/// Clock, timer, entropy, cancel, and trace handles a [`SessionHost`] is built from.
struct HostParts {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Arc<dyn Entropy>,
    cancel: trogonai_harness_host::cancel::CancelToken,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
}

impl HostParts {
    fn from_handles<Transport>(handles: &PromptHandles<Transport>) -> Self {
        Self {
            clock: Arc::clone(&handles.host.clock),
            timer: Arc::clone(&handles.host.timer),
            entropy: Arc::clone(&handles.host.entropy),
            cancel: handles.session.cancel_token.clone(),
            tracer: Arc::clone(&handles.host.tracer),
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

/// Runs one call's child turns over a context detached from the active turn.
///
/// The runtime calls back into this runner from inside
/// [`SubagentHostBundle::execute`], so each call builds its own and passes it
/// in. The context is owned, so a child never aliases the live turn a sibling
/// may be writing.
struct ContextChildRunner<'call, T: HttpTransport + Clone + 'static> {
    ctx: AcpContext<T>,
    invocation: &'call ToolCallId,
    runtime: &'call SubagentHostRuntime<'call>,
}

impl<T: HttpTransport + Clone + 'static> ContextChildRunner<'_, T> {
    fn delegation(
        &self,
        turn: &trogonai_harness_agent::subagent_execution::turn_context::TurnContext<'_>,
        message: &QueuedMessage,
    ) -> Option<Delegation> {
        let ctx = &self.ctx;
        let hooks = ctx.handles().hooks.as_ref()?;
        let child = turn.child_id()?;
        let work = turn.active_work_id()?;
        Some(hooks.delegation(
            ctx.session_id().clone(),
            ctx.turn_id(),
            self.invocation,
            ChildWork {
                session_id: child.as_str(),
                work_id: work.as_str(),
                operation_id: message.id.as_str(),
            },
        ))
    }
}

#[async_trait(?Send)]
impl<T> trogonai_harness_agent::subagent_execution::tool_host_runtime::ChildRunner for ContextChildRunner<'_, T>
where
    T: HttpTransport + Clone + 'static,
{
    fn note_delegation(&self, note: DelegationNote<'_>) {
        let ctx = &self.ctx;
        let Some(hooks) = ctx.handles().hooks.as_ref() else {
            return;
        };
        hooks.delegation_step(
            ctx.session_id().clone(),
            ctx.turn_id(),
            self.invocation,
            ChildWork {
                session_id: note.child_id.as_str(),
                work_id: note.work_id,
                operation_id: note.operation_id,
            },
            match note.step {
                DelegationStep::Replayed => DelegationPhase::Replayed,
                DelegationStep::FeedbackQueued => DelegationPhase::FeedbackQueued,
                DelegationStep::FeedbackApplied => DelegationPhase::FeedbackApplied,
                DelegationStep::FeedbackNotApplied => DelegationPhase::FeedbackNotApplied,
            },
        );
    }

    async fn run(
        &self,
        turn: &mut trogonai_harness_agent::subagent_execution::turn_context::TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &trogonai_harness_host::cancel::CancelToken,
        communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        let delegation = self.delegation(turn, &message);
        let child = SubagentChild::<'_, T>::new(&self.ctx);
        child.bind(self.runtime);
        let result = child.run(turn, message, admission, cancel, communication).await;
        if let Some(delegation) = delegation {
            delegation.end(match &result {
                Ok(RunOutcome::Completed) => DelegationPhase::Completed,
                Ok(_) => DelegationPhase::Yielded,
                Err(_) if cancel.is_cancelled() => DelegationPhase::Cancelled,
                Err(_) => DelegationPhase::Failed,
            });
        }
        result
    }
}

/// Resolves host authority from the active session handles at call time.
struct HandlesHostResolver<Transport> {
    handles: PromptHandles<Transport>,
}

impl<Transport> HandlesHostResolver<Transport> {
    fn new(handles: &PromptHandles<Transport>) -> Self {
        Self {
            handles: handles.clone(),
        }
    }
}

impl<Transport> trogonai_harness_subagent::authority::HostResolver for HandlesHostResolver<Transport> {
    fn resolve(
        &self,
        root_id: &SessionId,
    ) -> Result<
        trogonai_harness_subagent::authority::HostAuthority,
        trogonai_harness_subagent::authority::HostResolveError,
    > {
        SubagentAuthority::new(std::rc::Rc::clone(&self.handles.cfg), self.handles.session.clone()).resolve(root_id)
    }
}

struct NativeFamily(SessionStore);
impl SubagentBackendFamily for NativeFamily {
    fn backend<'a>(&'a self, start: &'a ChildSessionStart) -> RuntimeBackend<'a> {
        RuntimeBackend::native(&self.0, start)
    }
}
self_cell::self_cell! {
    struct HostCell {
        owner: HostParts,
        #[covariant]
        dependent: SessionHost,
    }
}
struct BundleStorage<T: HttpTransport + Clone + 'static> {
    family: Rc<dyn SubagentBackendFamily>,
    host: HostCell,
    resolver: HandlesHostResolver<T>,
    child_start: ChildSessionStart,
    /// What isolating a child in a git worktree takes, when the connection
    /// allows isolation at all.
    worktrees: trogonai_harness_agent::subagent_execution::tool_host_runtime::worktrees::WorktreeSupport,
}
trait RuntimeStorage {
    fn runtime(&self, root: SessionId) -> SubagentHostRuntime<'_>;
}
impl<T: HttpTransport + Clone + 'static> RuntimeStorage for BundleStorage<T> {
    fn runtime(&self, root: SessionId) -> SubagentHostRuntime<'_> {
        SubagentHostRuntime::with_backend(
            self.family.backend(&self.child_start),
            self.host.borrow_dependent(),
            root,
            &self.resolver,
        )
        .with_worktree_support(&self.worktrees)
    }
}
self_cell::self_cell! {
    struct RuntimeCell {
        owner: Rc<dyn RuntimeStorage>,
        #[covariant]
        dependent: SubagentHostRuntime,
    }
}
pub(crate) struct SubagentHostBundle<T: HttpTransport + Clone + 'static> {
    cell: Rc<RuntimeCell>,
    storage: Rc<BundleStorage<T>>,
    resume: ResumeOptions,
}
impl<T: HttpTransport + Clone + 'static> SubagentHostBundle<T> {
    pub(crate) fn new(handles: &PromptHandles<T>, store: SessionStore, root_id: SessionId) -> Self {
        Self::with_family(handles, Rc::new(NativeFamily(store)), root_id)
    }
    fn with_family(handles: &PromptHandles<T>, family: Rc<dyn SubagentBackendFamily>, root_id: SessionId) -> Self {
        let storage = Rc::new(BundleStorage {
            family,
            host: HostCell::new(HostParts::from_handles(handles), |parts| parts.session_host()),
            resolver: HandlesHostResolver::new(handles),
            worktrees: trogonai_harness_agent::subagent_execution::tool_host_runtime::worktrees::WorktreeSupport::new(
                handles
                    .connection
                    .borrow()
                    .subagent_worktrees
                    .then(|| handles.host.platform.clone()),
                handles.host.home.as_ref().map(|home| home.profile()).as_ref(),
            ),
            child_start: ChildSessionStart {
                options: handles.host.log_options.clone(),
                wait: HeldCommitWait {
                    within: HELD_COMMIT_WAIT,
                    clock: Arc::clone(&handles.host.clock),
                    timer: Arc::clone(&handles.host.timer),
                    cancel: handles.session.cancel_token.clone(),
                },
            },
        });
        let owner: Rc<dyn RuntimeStorage> = storage.clone();
        let running_limit = handles.connection.borrow().running_subagent_limit;
        let cell = Rc::new(RuntimeCell::new(owner, |storage| {
            storage.runtime(root_id).with_running_child_limit(running_limit)
        }));
        Self {
            cell,
            storage,
            resume: ResumeOptions {
                allow_large_legacy: false,
                seed_preferences: None,
                log: handles.host.log_options.clone(),
                keep_recorded_workspace: false,
            },
        }
    }
    fn resume_access(&self) -> ResumeAccess<'_> {
        ResumeAccess {
            resume: &self.resume,
            images: &NoImageRepair,
            wait: &self.storage.child_start.wait,
        }
    }

    fn execute_options<'call>(
        ctx: &AcpContext<T>,
        caller_id: SessionId,
        invocation_id: &ToolCallId,
        progress: Option<&'call dyn ProgressSink>,
    ) -> ExecuteOptions<'call> {
        let settings = ctx.handles().session.settings();
        let connection = ctx.handles().connection.borrow();
        let model = settings.model.clone();
        let catalog_ids = connection.capability_resolver.catalog_ids();
        ExecuteOptions {
            caller_id,
            invocation_id: invocation_id.clone(),
            parent_permission_mode: ctx.captured().permission_mode,
            root_user_intent_context: None,
            root_user_evidence: None,
            defaults: Defaults {
                provider: settings.provider,
                model,
                effort: connection.effort.clone(),
                fast_mode: connection.fast_mode,
                service_tier: settings.service_tier.effective(),
                conversation_language: ctx.handles().session.runtime.borrow().conversation_language().clone(),
            },
            max_result_bytes: settings.max_tool_result_bytes.max_bytes,
            timestamp_ms: UnixMillis::from_system_time(ctx.handles().host.clock.now()).unwrap_or(UnixMillis::new(0)),
            relationship_approval_id: None,
            model_override_resolver: Box::new(CatalogSnapshotResolver::new(catalog_ids)),
            identity_epoch: None,
            progress,
        }
    }

    /// Runs one checked command on behalf of the model, with any child it
    /// starts running over `ctx`, a context detached from the live turn.
    pub(crate) async fn execute(
        &self,
        ctx: AcpContext<T>,
        command: &Command,
        invocation_id: &ToolCallId,
        progress: Option<&dyn ProgressSink>,
    ) -> (Outcome, Option<SubagentStatus>) {
        let request = match managed_request_from_command(command) {
            Some(request) => Some(request),
            None => self.cell.borrow_dependent().managed_steering_request(command).await,
        };
        if let Some(request) = request {
            return self
                .execute_managed_request(ctx, &request, invocation_id, progress)
                .await;
        }
        let caller_id = ctx.session_id().clone();
        let options = Self::execute_options(&ctx, caller_id, invocation_id, progress);
        let runner = self.runner(ctx, invocation_id);
        let runtime = runner.runtime;
        let access = self.resume_access();
        let mut command = command.clone();
        let envelope = runtime.execute_owned(&runner, &access, &mut command, options).await;
        (outcome_from_envelope(invocation_id.as_str(), &envelope), None)
    }

    /// The runner for one call: it owns the call's context and reaches the
    /// bundle's runtime for as long as the call runs.
    fn runner<'call>(&'call self, ctx: AcpContext<T>, invocation: &'call ToolCallId) -> ContextChildRunner<'call, T> {
        ContextChildRunner {
            // Whatever this call's child says to the client is said on the
            // call's behalf, and is marked as such.
            ctx: ctx.delegated_by(invocation.clone()),
            invocation,
            runtime: self.cell.borrow_dependent(),
        }
    }

    /// Runs one managed request, with any child it starts running over `ctx`.
    pub(crate) async fn execute_managed_request(
        &self,
        ctx: AcpContext<T>,
        request: &ModelRequest,
        invocation_id: &ToolCallId,
        progress: Option<&dyn ProgressSink>,
    ) -> (Outcome, Option<SubagentStatus>) {
        let caller_id = ctx.session_id().clone();
        let options = Self::execute_options(&ctx, caller_id, invocation_id, progress);
        let runner = self.runner(ctx, invocation_id);
        let runtime = runner.runtime;
        let access = self.resume_access();
        match runtime
            .execute_managed(&runner, request, &options, false, &access)
            .await
        {
            Ok(result) => {
                let completion = result.final_status.clone();
                (
                    outcome_from_managed(invocation_id.as_str(), result),
                    completion,
                )
            }
            Err(
                trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedRuntimeError::Cancelled,
            ) => (
                Outcome::refused(invocation_id.as_str(), "child_cancelled", false),
                None,
            ),
            Err(
                trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedRuntimeError::YieldCapacity,
            ) => (
                Outcome::limit_refused(invocation_id.as_str(), ChildLimit::WaitingChildren),
                None,
            ),
            Err(_) => (
                Outcome::refused(invocation_id.as_str(), "host_failure", true),
                None,
            ),
        }
    }
}

/// A subagent host for this turn, when session persistence is open.
pub(crate) fn try_install_subagent_host<T: HttpTransport + Clone + 'static>(
    handles: &PromptHandles<T>,
) -> Option<Rc<SubagentHostBundle<T>>> {
    let connection = handles.connection.borrow();
    let root_id = handles.session.session_id.clone();
    let family = if let Some(factory) = &connection.subagent_backend_factory {
        factory.issue(&root_id)?
    } else {
        Rc::new(NativeFamily(connection.subagent_store.clone()?)) as Rc<dyn SubagentBackendFamily>
    };
    Some(Rc::new(SubagentHostBundle::with_family(handles, family, root_id)))
}

/// Maps a managed dispatch's flat `{"ok":...,"result":...,"error_code":...}`
/// body straight to the [`Outcome`] the model sees.
fn outcome_from_managed(invocation_id: &str, result: ManagedExecutionResult) -> Outcome {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&result.body) else {
        return Outcome::refused(invocation_id, "host_failure", true);
    };
    let Some(ok) = value.get("ok").and_then(serde_json::Value::as_bool) else {
        return Outcome::refused(invocation_id, "host_failure", true);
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
    let Ok(value) = serde_json::from_str::<serde_json::Value>(envelope) else {
        return Outcome::refused(invocation_id, "host_failure", true);
    };
    let Some(ok) = value.get("ok").and_then(serde_json::Value::as_bool) else {
        return Outcome::refused(invocation_id, "host_failure", true);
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
