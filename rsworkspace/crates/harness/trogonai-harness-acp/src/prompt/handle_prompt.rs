//! Running one `session/prompt` end to end, over ACP.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use trogonai_harness_agent::attempt_loop::{AttemptLoopError, TurnCredential, TurnProviders};
use trogonai_harness_agent::context_contract::InitialContextInput;
use trogonai_harness_agent::finalization::{PromptOutcome, TurnClosing, TurnClosingError};
use trogonai_harness_agent::gateway_step::{TurnAccounting, UnusableAnswer};
use trogonai_harness_agent::lifecycle::LifecycleContext;
use trogonai_harness_agent::local_usage::LocalUsage;
use trogonai_harness_agent::parallel_execution::{InnerToolUsageSink, ToolRunError};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_agent::runtime_deps::{
    CheckpointNotKept, CommandOutputSink, DiffBlockSink, DiffMarkerStyles, FullDetailRecordPublisher, GrantPropagation,
    HttpFailureSink, NoticeSink, ParentTurnDeliveryAck, PermissionFeedbackPublisher, PreparedParentTurnContext,
    RecoveryCheckpointStore, ReportedUsage, RouteRecoverySink, SessionWriterCheck, SurfaceContext, TextEmission,
    TextEmitter, ToolExecutor, UsageTally,
};
use trogonai_harness_agent::subagent_adapter::Describer;
use trogonai_harness_agent::tool_batch::OutputPreparation;
use trogonai_harness_agent::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use trogonai_harness_agent::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use trogonai_harness_agent::turn_execution::{
    ParentTurnContext, TurnExecutionError, TurnRun, TurnRunSeams, run_prompt,
};
use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_gateway::capabilities::{Cancelled, Capabilities, CapabilityResolver};
use trogonai_harness_gateway::trace::CallOrigin;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_host::trace_log;
use trogonai_harness_images::store::SnapshotFailureError;
use trogonai_harness_mcp::runtime::DynamicToolCaller;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_skills::{
    Catalog, LoadEnv, SkillExecution, SkillHost, SkillOutput, SkillRequest, explicit_binding_plan,
    explicit_prompt_section, load_skill,
};
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::recovery::RouteRecoveryStatus;
use trogonai_harness_types::{
    CredentialSource, Disposition, HttpStatus, Message, ModelId, ProviderUsage, ToolLifecycleId, ToolName, ToolUsage,
    TurnId, TurnPresentationOutcome,
};
use trogonai_harness_workspace::access::AccessScope;

use crate::context_used::ContextUsed;
use crate::jsonrpc::{RpcError, error_code};
use crate::native_sessions::{
    send_active_session_info_update_for_handles, send_active_session_usage_update_for_handles,
};
use crate::prompt::agent_config::{AgentConfigSections, build_agent_config};
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt::gateway_tools::build_gateway_tool_projection;
use crate::prompt::history_turn::give_up_kept_turn;
use crate::prompt::image_capture::prompt_image_snapshot_directory;
use crate::prompt::input::{ConversationImages, ParsedPromptInput, PromptImagesStopped};
use crate::prompt::mcp_bridge::AcpLiveMcpCaller;
use crate::prompt::project_context::refresh_project_context;
use crate::prompt::prompt_failure::{PromptInputFailure, prompt_input_failure};
use crate::prompt::recovery_checkpoint::kept_checkpoint;
use crate::prompt::subagent_host::try_install_subagent_host;
use crate::prompt::subagent_status_renderer::AcpSubagentStatusRenderer;
use crate::prompt::title_task::{complete_acp_title_task, maybe_start_acp_title_task};
use crate::prompt::tool_execution::{
    ToolCallExecutionPrelude, begin_tool_call_execution, finish_tool_call_execution, format_tool_execution_error,
    push_tool_lifecycle,
};
use crate::prompt::tool_outcome::AcpToolOutcomes;
use crate::prompt::tool_world;
use crate::prompt_seam::{PromptError, PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use crate::wire::StopReason;

/// One turn, reached by every seam through the same [`Rc`].
///
/// Every trait below borrows the context for exactly one statement, so no
/// borrow spans another seam's turn at it. [`ToolExecutor::execute`] is the
/// one method that ever needed to hold a borrow across an `.await`
/// (`execute_authorized` takes the turn exclusively for the whole call by
/// design), and it no longer does: checking every step
/// `execute_tool_call`'s dispatch can reach, namely
/// `execute_authorized`/`run_request`/`execute_resolved_call`/
/// `dispatcher.dispatch`, and the permission, elicitation and outcome seams
/// they can call out to (`AcpPrompter`, `AcpElicitationResponder`,
/// `AcpToolOutcomes`), found no path that reacquires this same turn while
/// the outer borrow is held (permission is decided before dispatch starts;
/// the lifecycle push is sequential, not nested; `dispatcher.dispatch` is
/// handed no callback into the turn). `on_command_output_chunk` and
/// `on_mcp_progress` are the two seams that could one day change that, and
/// both are currently unwired dead code on this path; `on_mcp_progress`'s
/// generic seam is `Send + Sync`-bound besides, which this `Rc<RefCell<_>>`
/// turn structurally cannot satisfy regardless of how it is wired. Rather
/// than lean on that absence of reentrancy to justify holding the borrow
/// across the await anyway (the fragile choice, sound only until one of
/// those two seams is wired up), [`ToolExecutor::execute`] is split around
/// the await instead, see [`ToolCallExecutionPrelude`], so no borrow is
/// ever live across it, and this file needs no `expect` at all.
pub struct SharedTurn<Transport> {
    turn: Rc<RefCell<AcpContext<Transport>>>,
    /// Whether a completion in this turn has reported usage yet, so the first
    /// report replaces the turn's totals rather than adding to them.
    usage_reported: Cell<bool>,
    error_reported: Cell<bool>,
    reply_usage_receipts: RefCell<
        std::collections::HashMap<
            trogonai_harness_agent::runtime_deps::ReplyUsagePosition,
            trogonai_harness_session::reply_usage::ReplyUsage,
        >,
    >,
    replay_call: Option<trogonai_harness_types::ToolCall>,
    replay_provider: RefCell<Option<Arc<dyn StreamProvider>>>,
    local_usage: Option<LocalUsage>,
}

impl<Transport> SharedTurn<Transport> {
    /// The seam view of `turn`.
    #[must_use]
    pub fn new(turn: Rc<RefCell<AcpContext<Transport>>>) -> Self {
        Self {
            turn,
            usage_reported: Cell::new(false),
            error_reported: Cell::new(false),
            reply_usage_receipts: RefCell::new(Default::default()),
            replay_call: None,
            replay_provider: RefCell::new(None),
            local_usage: None,
        }
    }

    /// Another handle to the same turn.
    #[must_use]
    pub fn shared(&self) -> Rc<RefCell<AcpContext<Transport>>> {
        Rc::clone(&self.turn)
    }

    /// A standalone [`AcpContext`] sharing this turn's connection, for a seam
    /// method whose entire behavior is a pure function of the connection
    /// (`handles`) and the policy the turn was dispatched under (`captured`)
    /// rather than of anything the live turn tracks about itself (which
    /// calls it has already announced, or how it means to stop), so a fresh
    /// instance is exactly interchangeable with the turn's own for that
    /// method, and calling on it needs no borrow of `self.turn` held past the
    /// synchronous statement that builds it. Every method below that uses
    /// this is one whose body was read to confirm it, transitively, only
    /// ever reaches `handles()`/`captured()`, except the message being
    /// streamed, which the copy shares with the turn.
    fn detached(&self) -> AcpContext<Transport> {
        let turn = self.turn.borrow();
        turn.detached_in_message()
    }
}

/// A tool's own model spend, such as a search worker's or an image
/// describer's, counts toward the turn's token totals. It does not count toward
/// the context used: those tokens never entered the conversation.
impl<Transport> InnerToolUsageSink for SharedTurn<Transport> {
    fn record(&self, _tool_name: &ToolName, usage: &ToolUsage) {
        let turn = self.turn.borrow();
        let session = &turn.handles().session;
        session.kernel_turn_usage.borrow_mut().observe((*usage).into());
        session.count_tool_usage((*usage).into());
    }
}

#[async_trait(?Send)]
impl<Transport> UsageTally for SharedTurn<Transport> {
    async fn report_usage(&self, usage: ReportedUsage) {
        self.report_reasoning_usage(usage, None).await;
    }

    async fn report_reasoning_usage(&self, usage: ReportedUsage, reasoning: Option<u64>) {
        self.report_provider_usage(ProviderUsage {
            input_tokens: usage.input,
            output_tokens: usage.output,
            reasoning_tokens: reasoning,
            ..Default::default()
        })
        .await;
    }

    async fn report_provider_usage(&self, reported: ProviderUsage) {
        // The session's totals are token counts; only the local record keeps
        // the charge.
        let provider_usage = reported.without_charge();
        let first_report = !self.usage_reported.replace(true);
        {
            let handles = self.turn.borrow();
            let session = &handles.handles().session;
            let mut total = session.kernel_turn_usage.borrow_mut();
            if first_report {
                // The totals were zeroed when the turn began, so all they can
                // hold yet is a tool's own spend, which has no reasoning count:
                // add to it, keeping the provider's reasoning as reported.
                total.observe(provider_usage);
            } else {
                let mut reasoning = total.reasoning_tokens;
                accumulate_usage(&mut reasoning, provider_usage.reasoning_tokens, false);
                total.observe(provider_usage);
                total.reasoning_tokens = reasoning;
            }
            session
                .context_used
                .set(session.context_used.get().after(provider_usage));
        }
        if let Some(local) = &self.local_usage {
            local.record_provider(reported).await;
        }
    }

    async fn report_reply_usage(
        &self,
        position: trogonai_harness_agent::runtime_deps::ReplyUsagePosition,
        usage: ProviderUsage,
    ) -> Result<(), trogonai_harness_agent::runtime_deps::UsagePersistenceError> {
        let (session, host) = {
            let turn = self.turn.borrow();
            (turn.handles().session.clone(), turn.handles().host.clone())
        };
        // The receipt keeps token counts only; the charge goes to the local
        // record through `report_provider_usage` below.
        let counted = usage.without_charge();
        let (receipt, fresh) = {
            let mut receipts = self.reply_usage_receipts.borrow_mut();
            if let Some(receipt) = receipts.get(&position) {
                if receipt.usage != counted {
                    return Err(trogonai_harness_agent::runtime_deps::UsagePersistenceError::Conflict);
                }
                (receipt.clone(), false)
            } else {
                let receipt = trogonai_harness_session::reply_usage::ReplyUsage {
                    id: trogonai_harness_session::event_log::EventIdentifier::generate(host.entropy.as_ref()),
                    usage: counted,
                };
                receipts.insert(position, receipt.clone());
                (receipt, true)
            }
        };
        if fresh {
            self.report_provider_usage(usage).await;
        }
        session.persist_reply_usage(&host, receipt).await
    }
}

fn accumulate_usage(total: &mut Option<u64>, value: Option<u64>, first_report: bool) {
    if first_report {
        *total = value;
    } else {
        *total = total.zip(value).map(|(total, value)| total.saturating_add(value));
    }
}

#[async_trait(?Send)]
impl<Transport> SurfaceContext for SharedTurn<Transport> {
    fn return_unadmitted_context(&self, messages: &[Message]) {
        self.detached().return_unadmitted_context(messages);
    }

    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        self.detached().append_fixed(messages).await;
    }

    async fn append_current(&self, messages: &mut Vec<Message>) {
        self.detached().append_current(messages).await;
    }
}

impl<Transport> CapabilityResolver for SharedTurn<Transport> {
    fn available(&self, model: &ModelId) -> Capabilities {
        self.turn.borrow().available(model)
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.turn.borrow().resolve(model)
    }
}

#[async_trait(?Send)]
impl<Transport> ParentTurnContext for SharedTurn<Transport> {
    async fn prepare(&self) -> Option<PreparedParentTurnContext> {
        self.detached().prepare().await
    }

    async fn acknowledge(&self, acknowledgements: &[ParentTurnDeliveryAck]) {
        self.detached().acknowledge(acknowledgements).await;
    }
}

#[async_trait(?Send)]
impl<Transport: HttpTransport + Clone + 'static> trogonai_harness_agent::history_recovery::HistoryRecovery
    for SharedTurn<Transport>
{
    fn summarizes_first_task(&self) -> bool {
        let turn = self.turn.borrow();
        let handles = turn.handles();
        handles
            .cfg
            .turn_policy
            .responses_summary
            .and_then(|settings| settings.active_prompt)
            .is_some_and(|prompt| prompt.split.is_some())
            && super::agent_config::configured_responses(handles)
    }

    async fn summarize_steps(&self, messages: &[trogonai_harness_types::Message]) -> Option<String> {
        let handles = self.turn.borrow().handles().clone();
        crate::prompt::context_compaction::summarize_active_prefix(&handles, messages, false).await
    }

    async fn summarize_first_task(&self, messages: &[trogonai_harness_types::Message]) -> Option<String> {
        let handles = self.turn.borrow().handles().clone();
        crate::prompt::context_compaction::summarize_active_prefix(&handles, messages, true).await
    }

    async fn compact_overflow(&self) -> Option<Vec<trogonai_harness_types::Message>> {
        let handles = {
            let turn = self.turn.borrow();
            turn.handles().clone()
        };
        crate::prompt::context_compaction::summarize_open_turn(&handles)
            .await
            .ok()?;
        let runtime = handles.session.runtime.borrow();
        let start = runtime.context_history_start();
        let history = runtime.snapshot_history();
        let visible = history.get(start..).unwrap_or_default();
        let mut messages = Vec::new();
        trogonai_harness_session::history_messages::append_history_messages_budgeted_with_steering(
            &mut messages,
            visible,
            trogonai_harness_session::history_messages::HistoryBudget::UNLIMITED,
            trogonai_harness_agent::runtime_execution_memory::restored_steering_message,
        );
        Some(messages)
    }
}

impl<Transport: HttpTransport + Clone + 'static> TurnProviders for SharedTurn<Transport> {
    /// The provider selected by the embedding host or the native gateway default.
    fn serving(&self) -> Arc<dyn StreamProvider> {
        let turn = self.turn.borrow();
        let provider = crate::server::stream_provider_for(
            &turn.handles().cfg,
            turn.handles().session.settings().provider,
            &turn.handles().connection.borrow(),
            &turn.handles().host,
            turn.handles().session.cancel_token.clone(),
            Some(&turn.handles().session.session_id),
        );
        let provider = match &self.replay_call {
            Some(call) => self
                .replay_provider
                .borrow_mut()
                .get_or_insert_with(|| crate::session_journal::rerun_provider(provider, call.clone()))
                .clone(),
            None => provider,
        };
        let session = &turn.handles().session;
        session.journal.guard_provider(turn.mcp_advertisement.recording(
            provider,
            &session.last_turn_request,
            Arc::clone(&turn.handles().host.clock),
        ))
    }
}

#[async_trait(?Send)]
impl<Transport> TextEmitter for SharedTurn<Transport> {
    async fn observe(&self, event: trogonai_harness_output::session_event::SessionEvent) {
        if matches!(
            event,
            trogonai_harness_output::session_event::SessionEvent::Error { .. }
        ) {
            self.error_reported.set(true);
        }
        TextEmitter::observe(&self.detached(), event).await;
    }

    async fn push_text(&self, emission: TextEmission) {
        self.detached().push_text(emission).await;
    }
}

#[async_trait(?Send)]
impl<Transport> NoticeSink for SharedTurn<Transport> {
    async fn push_system(&self, text: &str) {
        self.detached().push_system(text).await;
    }

    async fn push_context(&self, text: &str) {
        self.detached().push_context(text).await;
    }
}

#[async_trait(?Send)]
impl<Transport> DiffBlockSink for SharedTurn<Transport> {
    async fn push_diff_block(&self, entry: &DiffEntryPayload) {
        self.detached().push_diff_block(entry).await;
    }
}

#[async_trait(?Send)]
impl<Transport> CommandOutputSink for SharedTurn<Transport> {
    async fn complete(&self, lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        self.detached().complete(lifecycle).await
    }
}

#[async_trait(?Send)]
impl<Transport> HttpFailureSink for SharedTurn<Transport> {
    async fn push_http_error(&self, status: HttpStatus, detail: &str, credential: Option<CredentialSource>) {
        self.error_reported.set(true);
        self.detached().push_http_error(status, detail, credential).await;
    }
}

#[async_trait(?Send)]
impl<Transport> RouteRecoverySink for SharedTurn<Transport> {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.detached().show(status).await;
    }

    async fn clear(&self) {
        RouteRecoverySink::clear(&self.detached()).await;
    }
}

#[async_trait(?Send)]
impl<Transport> SessionWriterCheck for SharedTurn<Transport> {
    async fn confirm_session_writer(&self) -> Result<(), LoadedWritableError> {
        self.detached().confirm_session_writer().await
    }
}

#[async_trait(?Send)]
impl<Transport> RecoveryCheckpointStore for SharedTurn<Transport> {
    fn journals_progress(&self) -> bool {
        let session = self.turn.borrow().handles().session.clone();
        session.journal.is_attached() || session.wasm.borrow().is_some()
    }

    async fn progress(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKept> {
        let session = self.turn.borrow().handles().session.clone();
        if !session.journal.is_attached() && session.wasm.borrow().is_some() {
            return self.set(checkpoint).await;
        }
        let steers = session.steering.snapshot();
        session
            .journal
            .progress(checkpoint.clone(), &steers)
            .await
            .map_err(|error| CheckpointNotKept::new(format!("portable journal: {error}")))?;
        if session.journal.is_attached() {
            session.publish_kernel_snapshot(Some(checkpoint));
        }
        Ok(())
    }

    async fn tool_intent(
        &self,
        mut checkpoint: RecoveryCheckpoint,
        calls: &[trogonai_harness_types::ToolCall],
    ) -> Result<(), CheckpointNotKept> {
        let session = self.turn.borrow().handles().session.clone();
        if !session.journal.is_attached() && !calls.is_empty() {
            checkpoint.tool_state = trogonai_harness_session::RecoveryToolState::Uncertain;
        }
        self.progress(checkpoint).await?;
        let journal = self.turn.borrow().handles().session.journal.clone();
        journal
            .intent(calls)
            .await
            .map_err(|error| CheckpointNotKept::new(format!("portable journal: {error}")))
    }

    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKept> {
        if let Some(input) = self.turn.borrow().current_prompt_input.borrow().as_ref() {
            input.borrow_mut().retain_image_snapshots();
        }
        self.detached().set(checkpoint).await
    }

    async fn clear(&self) -> Result<(), CheckpointNotKept> {
        RecoveryCheckpointStore::clear(&self.detached()).await
    }
}

impl<Transport: HttpTransport + Clone + 'static> SharedTurn<Transport> {
    /// The session's MCP catalog and this step's advertisement, when native MCP is admitted.
    fn admitted_mcp_catalog(
        &self,
    ) -> Option<(
        super::mcp_catalog::SessionMcpCatalog<Transport>,
        super::mcp_catalog::StepMcpAdvertisement,
    )> {
        let turn = self.turn.borrow();
        turn.native_mcp_admission.as_ref()?;
        Some((
            super::mcp_catalog::SessionMcpCatalog::new(turn.handles().clone(), turn.captured().clone()),
            turn.mcp_advertisement.clone(),
        ))
    }
}

#[async_trait(?Send)]
impl<Transport: HttpTransport + Clone + 'static> ToolExecutor for SharedTurn<Transport> {
    async fn resolve_unselected_mcp_tool(
        &self,
        name: &ToolName,
    ) -> Result<
        Option<trogonai_harness_agent::tool_contracts::SelectedDynamicTool>,
        trogonai_harness_agent::runtime_deps::ToolInquiryFailed,
    > {
        let Some((catalog, advertisement)) = self.admitted_mcp_catalog() else {
            return Ok(None);
        };
        let answer = trogonai_harness_mcp::runtime::DynamicToolCatalog::schema_for(
            &catalog,
            name.as_str(),
            trogonai_harness_mcp::runtime::Access::Unrestricted,
            None,
        )
        .await
        .map_err(|error| trogonai_harness_agent::runtime_deps::ToolInquiryFailed::new(error.to_string()))?;
        let Some(trogonai_harness_mcp::runtime::ToolSchemaResult::Selected(payload)) = answer else {
            return Ok(None);
        };
        if !advertisement
            .record_resolved(name, &payload)
            .map_err(|error| trogonai_harness_agent::runtime_deps::ToolInquiryFailed::new(error.to_string()))?
        {
            return Ok(None);
        }
        Ok(Some(trogonai_harness_agent::tool_contracts::SelectedDynamicTool {
            name: name.as_str().to_owned(),
            schema_json: payload.model_output,
            mcp_binding: payload.binding,
        }))
    }

    async fn upfront_mcp_tools(&self) -> trogonai_harness_agent::tool_contracts::UpfrontMcpTools {
        let Some((catalog, advertisement)) = self.admitted_mcp_catalog() else {
            return trogonai_harness_agent::tool_contracts::UpfrontMcpTools::default();
        };
        let upfront = catalog.upfront_tools().await;
        let chosen = upfront.tools.len();
        let tools = upfront
            .tools
            .into_iter()
            .filter_map(|tool| {
                let name = ToolName::new(tool.name.as_str()).ok()?;
                let payload = trogonai_harness_mcp::runtime::SchemaPayload {
                    model_output: tool.schema_json,
                    notice: None,
                    binding: tool.mcp_binding,
                };
                matches!(advertisement.record_resolved(&name, &payload), Ok(true)).then(|| {
                    trogonai_harness_agent::tool_contracts::SelectedDynamicTool {
                        name: tool.name,
                        schema_json: payload.model_output,
                        mcp_binding: payload.binding,
                    }
                })
            })
            .collect();
        trogonai_harness_agent::tool_contracts::UpfrontMcpTools::offered(tools, chosen, upfront.complete)
    }

    /// See [`ToolCallExecutionPrelude`] for why the two synchronous halves cannot be collapsed
    /// into one.
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        let log = self.turn.borrow().handles().session.log.clone();
        let mut result_writer = {
            let mut writable = log.lock().await;
            writable
                .as_mut()
                .and_then(|session| session.child_capability().ok())
                .and_then(|capability| capability.tool_results_writer().ok())
        };
        let limit = trogonai_harness_tooling::OutputLimit {
            max_bytes: request.max_tool_result_bytes,
        };
        let journal = self.turn.borrow().handles().session.journal.clone();
        journal
            .before_effect(&request.call)
            .await
            .map_err(|error| ToolRunError::Failed(format!("portable journal: {error}")))?;
        let invocation = (request.call.name.as_str() == "subagent").then(|| {
            let lifecycle_id = request
                .lifecycle_id
                .clone()
                .unwrap_or_else(|| ToolLifecycleId::new(TurnId::new(0), request.call.id.clone()));
            let provider = Arc::clone(&self.turn.borrow().handles().subagent_provider);
            provider.enter_invocation(&request.call, lifecycle_id)
        });

        let cancel_flag = Arc::clone(&self.turn.borrow().handles().session.cancel_flag);
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "AcpContext is Rc-shared with the ACP turn; this caller is used on that same thread"
        )]
        let mcp_caller: Arc<dyn DynamicToolCaller> = Arc::new(AcpLiveMcpCaller::new(
            Rc::clone(&self.turn),
            request.call.id.clone(),
            request.call.name.clone(),
            request.max_tool_result_bytes,
            cancel_flag,
        ));
        let prelude: ToolCallExecutionPrelude =
            begin_tool_call_execution(&mut self.turn.borrow_mut(), &request).with_dynamic_tools(mcp_caller);
        let mut outcome = journal.run_effect(prelude.execute(request)).await;
        if let Ok(result) = &mut outcome {
            let inline = self.turn.borrow().handles().cfg.inline_tool_results;
            trogonai_harness_agent::runtime_execution_memory::retain_tool_text_with_display(
                result_writer.as_mut(),
                prelude.call(),
                result,
                limit,
                inline,
            )
            .await;
        }
        journal.record_result(prelude.call(), &outcome).await;
        if let (Some(invocation), Ok(result)) = (&invocation, &mut outcome) {
            result.subagent_completion = invocation.take_completion();
        }
        drop(invocation);
        finish_tool_call_execution(&mut self.turn.borrow_mut(), prelude, outcome)
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        format_tool_execution_error(tool_name, error)
    }
}

impl<Transport> ToolLifecycleSink for SharedTurn<Transport> {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        push_tool_lifecycle(&mut self.turn.borrow_mut(), event)
    }
}

#[async_trait(?Send)]
impl<Transport> TurnClosing for SharedTurn<Transport> {
    fn record_stop(&self, outcome: PromptOutcome) {
        self.turn.borrow_mut().record_stop(outcome);
    }

    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        if outcome == TurnPresentationOutcome::Failed && !self.error_reported.replace(true) {
            let context = self.turn.borrow();
            context.observe(trogonai_harness_output::session_event::SessionEvent::Error {
                message: context.failure_message().into(),
            });
        }
        self.turn.borrow_mut().finalize_turn(turn, outcome, disposition);
        Ok(())
    }

    fn note_ending(&self, outcome: TurnPresentationOutcome, disposition: Option<Disposition>) {
        self.turn.borrow_mut().note_ending(outcome, disposition);
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        let mut turn_ctx = self.detached();
        turn_ctx.take_ending_of(&self.turn.borrow());
        turn_ctx
            .propagate_history_turn(turn)
            .await
            .map_err(|error| TurnClosingError::new(error.to_string()))
    }

    /// ACP has no publication surface for a finished prompt beyond the
    /// updates already streamed and the `session/prompt` response
    /// [`handle_prompt`](PromptHandler::handle_prompt) itself returns, so
    /// there is nothing left to publish here.
    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

#[async_trait(?Send)]
impl<Transport> FullDetailRecordPublisher for SharedTurn<Transport> {
    async fn push_full_detail_record(&self, _notice: trogonai_harness_types::SemanticNotice) {}
}

#[async_trait(?Send)]
impl<Transport> PermissionFeedbackPublisher for SharedTurn<Transport> {
    async fn push_user_feedback(&self, text: &str) {
        NoticeSink::push_system(self, text).await;
    }
}

#[async_trait(?Send)]
impl<Transport> GrantPropagation for SharedTurn<Transport> {
    async fn retain(&self, grant: &SessionGrant) {
        self.turn
            .borrow()
            .handles()
            .session
            .settings_mut()
            .session_grants
            .allow(grant.clone());
    }

    async fn announce(&self, _grant: &SessionGrant) {}
}

/// The `session/prompt` handler: runs a turn the way `handlePrompt` does.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcpPromptHandler;

/// The `session/prompt` error for an input the turn will not carry.
#[expect(dead_code, reason = "Retained for the owning runtime integration.")]
fn invalid_params(message: impl Into<String>) -> TerminalOutcome {
    TerminalOutcome::RpcError(RpcError::new(error_code::INVALID_PARAMS, message))
}

/// The `session/prompt` error for a value this turn cannot proceed without,
/// distinct from [`invalid_params`] in that nothing the client sent is at
/// fault.
fn internal_error(message: impl Into<String>) -> TerminalOutcome {
    TerminalOutcome::RpcError(RpcError::new(error_code::INTERNAL_ERROR, message))
}

#[async_trait(?Send)]
impl<Transport: HttpTransport + Clone + 'static> PromptHandler<Transport> for AcpPromptHandler {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<Transport>,
        mut request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        // `startPrompt` read the input and snapshotted its images before it
        // admitted the operation and journaled the input. This is the one
        // place they are let go: whichever way the turn ends, a snapshot the
        // turn did not retain is discarded here, so no return of
        // `run_prompt` has to remember to.
        let parsed = Rc::new(RefCell::new(std::mem::take(&mut request.input)));
        let outcome = self.run_prompt(handles, request, Rc::clone(&parsed)).await;
        let mut leftover = std::mem::take(&mut *parsed.borrow_mut());
        leftover.discard_unretained_snapshots().await;
        outcome
    }
}

impl AcpPromptHandler {
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "Retained for the owning runtime integration."
    )]
    async fn run_prompt<Transport: HttpTransport + Clone + 'static>(
        &self,
        handles: PromptHandles<Transport>,
        request: PromptRequest,
        parsed: Rc<RefCell<ParsedPromptInput>>,
    ) -> Result<TerminalOutcome, PromptError> {
        let recorded_read_readmission = handles.session.journal.recorded_read_readmission.borrow_mut().take();
        let Some(workspace_root) = handles.workspace_root.clone() else {
            return Err(PromptError::Unsupported);
        };

        if let Err(error) = handles.session.journal.worker_check() {
            return Ok(internal_error(error.to_string()));
        }
        let hosted = handles.connection.borrow().hosted.clone();
        if hosted.is_none() && crate::prompt::context_compaction::is_compaction_prompt(request.params.as_ref()) {
            // `/compact` is a message too: version 2 accepts it before the
            // compaction it asks for runs. It shows the model no images.
            if let Err(error) = handles.lifecycle.accept(&handles, request.id.as_ref(), "/compact") {
                return Ok(internal_error(error));
            }
            return Ok(crate::prompt::context_compaction::compact_prompt(handles).await);
        }

        let journal_state = handles.session.journal.state().await;
        let mut recovered = if request
            .params
            .as_ref()
            .is_some_and(|params| params["_meta"]["trogonai"]["journalResume"].as_bool() == Some(true))
        {
            journal_state
                .as_ref()
                .and_then(|state| state.open_turn())
                .map(|open| open.resume_checkpoint())
        } else {
            None
        };
        let rerun_id = request
            .params
            .as_ref()
            .and_then(|params| params["_meta"]["trogonai"]["journalRerun"].as_str())
            .map(trogonai_harness_types::ToolCallId::new)
            .transpose();
        let rerun_id = match rerun_id {
            Ok(id) => id,
            Err(_) => {
                return Ok(internal_error("invalid rerun call identity"));
            }
        };
        // The calls a resume answers as possibly executed, rather than reruns.
        let unresolved: Vec<_> = match (&recovered, &journal_state) {
            (Some(_), Some(state)) => state
                .open_turn()
                .into_iter()
                .flat_map(|open| open.ambiguous_calls())
                .filter(|call| rerun_id.as_ref() != Some(&call.id))
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        if let (Some(checkpoint), Some(id)) = (&mut recovered, &rerun_id) {
            for step in &mut checkpoint.execution.tool_steps {
                step.tool_calls.retain(|call| call.id != *id);
                step.tool_results.retain(|result| result.call != *id);
            }
            checkpoint
                .execution
                .tool_steps
                .retain(|step| !step.tool_calls.is_empty());
        }
        // The input is read and its images are held, so nothing left can
        // refuse the message itself: from here a failure is how the turn
        // ended, which version 2 reports as idle rather than as an error.
        if let Err(error) = handles
            .lifecycle
            .accept(&handles, request.id.as_ref(), &parsed.borrow().text)
        {
            return Ok(internal_error(error));
        }

        if recovered.is_none() {
            // A journaled session keeps its open turn in the journal instead,
            // and names no operations in it.
            let kept = if parsed.borrow().continue_recovery || !handles.session.journal.is_attached() {
                kept_checkpoint(&handles.session, handles.session.log.lock().await.as_ref())
            } else {
                None
            };
            // A retry of the prompt that was cut off asks for that turn, not
            // for a second one.
            let retried = kept
                .as_ref()
                .is_some_and(|kept| handles.lifecycle.is_named_in(&kept.user.operations));
            if parsed.borrow().continue_recovery || retried {
                let Some(kept) = kept else {
                    return Ok(internal_error("there is no saved turn to continue"));
                };
                recovered = Some(kept);
            } else if let Some(kept) = kept
                && let Err(error) = give_up_kept_turn(&handles.session, kept, &handles.host).await
            {
                return Ok(internal_error(format!(
                    "the interrupted turn could not be kept: {error}"
                )));
            }
        }
        let recorded_read = match (&recorded_read_readmission, &recovered) {
            (Some(grant), Some(checkpoint))
                if rerun_id.is_none()
                    && parsed.borrow().continue_recovery
                    && grant.matches_request(&request)
                    && grant.validate(&handles, checkpoint).await.is_ok() =>
            {
                Some((grant, checkpoint))
            }
            _ => None,
        };
        if let Some(checkpoint) = &recovered {
            let settings = handles.session.settings();
            let account = match settings
                .account_id
                .as_deref()
                .map(trogonai_harness_types::CredentialAccountId::parse)
                .transpose()
            {
                Ok(account) => account,
                Err(_) => {
                    return Ok(internal_error(
                        "the saved turn requires its captured credential account",
                    ));
                }
            };
            let recovery_model = if handles.session.journal.worker_authority().is_some() {
                &checkpoint.authority.model
            } else {
                &settings.model
            };
            let host_readmitted = handles.session.wasm.borrow().is_some()
                && !handles.session.journal.is_attached()
                && settings.authorization.is_host_managed()
                && matches!(
                    settings.credential_source,
                    None | Some(trogonai_harness_types::CredentialSource::HostManaged)
                )
                && checkpoint.disposition == trogonai_harness_session::RecoveryCheckpointDisposition::Continuable
                && checkpoint.authority.credential_source.is_none()
                && checkpoint.authority.credential_identity.is_none();
            if !checkpoint.authority.provider.same_authority(settings.provider)
                || &checkpoint.authority.model != recovery_model
                || (!host_readmitted
                    && recorded_read.is_none()
                    && if checkpoint.authority.credential_source
                        == Some(trogonai_harness_types::CredentialSource::HostManaged)
                    {
                        checkpoint.disposition == trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
                            || !settings.authorization.is_host_managed()
                            || !matches!(
                                settings.credential_source,
                                None | Some(trogonai_harness_types::CredentialSource::HostManaged)
                            )
                            || account.is_some()
                    } else {
                        trogonai_harness_agent::checkpoint::should_reject_recovery_authority(
                            checkpoint,
                            settings.credential_source,
                            account.as_ref(),
                        ) || !trogonai_harness_agent::checkpoint::recovery_credential_authority_matches(
                            checkpoint,
                            settings.credential_source,
                            account.as_ref(),
                        )
                    })
            {
                return Ok(internal_error(
                    "the saved turn requires its captured provider, model, and credential authority",
                ));
            }
            parsed.borrow_mut().text.clone_from(&checkpoint.user.text);
        }
        let fresh_output = parsed.borrow().fresh_output;
        let captured = CapturedTurnPolicy::captured_from(&request);
        let permission_mode = captured.permission_mode;

        // Read once and cloned out, so no borrow of the settings outlives this
        // block: the prompter writes them back while the turn runs.
        let (model, authorization, credential_source, session_grants, max_tool_result_bytes) = {
            let settings = handles.session.settings();
            (
                recovered
                    .as_ref()
                    .filter(|_| handles.session.journal.worker_authority().is_some())
                    .map_or_else(
                        || settings.model.clone(),
                        |checkpoint| checkpoint.authority.model.clone(),
                    ),
                settings.authorization.clone(),
                settings.credential_source,
                settings.session_grants.clone(),
                settings.max_tool_result_bytes,
            )
        };
        if handles.session.journal.worker_authority().is_some()
            && recovered
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.authority.provider != handles.session.settings().provider)
        {
            return Ok(internal_error("the resumed turn requires its captured provider"));
        }
        let captured_account = handles
            .session
            .settings()
            .account_id
            .as_deref()
            .map(trogonai_harness_types::CredentialAccountId::parse)
            .transpose()
            .map_err(|_| PromptError::Unsupported)?;
        let mcp_advertisement = super::mcp_catalog::StepMcpAdvertisement::default();
        let bound_host_provider = if rerun_id.is_none() {
            let provider = crate::server::stream_provider_for(
                &handles.cfg,
                handles.session.settings().provider,
                &handles.connection.borrow(),
                &handles.host,
                handles.session.cancel_token.clone(),
                Some(&handles.session.session_id),
            );
            let provider = handles.session.journal.guard_provider(mcp_advertisement.recording(
                provider,
                &handles.session.last_turn_request,
                Arc::clone(&handles.host.clock),
            ));
            trogonai_harness_contracts::provider::BoundHostProvider::capture(provider)
        } else {
            None
        };
        if let Some((grant, checkpoint)) = recorded_read
            && (bound_host_provider.is_some() || grant.validate(&handles, checkpoint).await.is_err())
        {
            return Ok(internal_error(
                "the saved turn requires its captured provider, model, and credential authority",
            ));
        }
        let credential_source = if authorization.is_host_managed() {
            if !matches!(
                credential_source,
                None | Some(trogonai_harness_types::CredentialSource::HostManaged)
            ) || captured_account.is_some()
            {
                return Ok(internal_error(
                    "host provider binding contradicts the turn authorization",
                ));
            }
            if bound_host_provider.is_some() {
                Some(trogonai_harness_types::CredentialSource::HostManaged)
            } else {
                credential_source
            }
        } else {
            if bound_host_provider.is_some()
                || credential_source == Some(trogonai_harness_types::CredentialSource::HostManaged)
            {
                return Ok(internal_error(
                    "host provider binding contradicts the turn authorization",
                ));
            }
            credential_source
        };
        if let Some(checkpoint) = &recovered
            && checkpoint.authority.credential_source == Some(trogonai_harness_types::CredentialSource::HostManaged)
            && (trogonai_harness_agent::checkpoint::should_reject_recovery_authority_with_host_provider(
                checkpoint,
                credential_source,
                captured_account.as_ref(),
                bound_host_provider.as_ref(),
            ) || !trogonai_harness_agent::checkpoint::recovery_credential_authority_matches_with_host_provider(
                checkpoint,
                credential_source,
                captured_account.as_ref(),
                bound_host_provider.as_ref(),
            ))
        {
            return Ok(internal_error(
                "the saved turn requires its captured provider, model, and credential authority",
            ));
        }
        let history = {
            let runtime = handles.session.runtime.borrow();
            let start = runtime.context_history_start();
            let history = runtime.snapshot_history();
            history.get(start..).unwrap_or_default().to_vec()
        };
        let (context_enabled, host_instructions) = {
            let connection = handles.connection.borrow();
            (connection.context_enabled, connection.host_instructions.clone())
        };

        crate::prompt::session_history::read_earlier_sessions(&handles).await;
        let active_tools =
            match crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, Some(&handles.subagent_provider)) {
                Ok(active_tools) => active_tools,
                Err(error) => {
                    return Ok(internal_error(format!("This turn's tools are unavailable: {error}")));
                }
            };

        let projection = build_gateway_tool_projection(&handles, &active_tools.registry);

        let limits = handles.context_limits;
        let trace_log_path = handles.host.tracer.log_path();
        let (skills_prompt_section, skills_omitted, skills_snapshot, diagnostics_snapshot) =
            if handles.cfg.composed_tools_only {
                (String::new(), false, Vec::new(), Vec::new())
            } else {
                let connection = handles.connection.borrow();
                let bounded = connection.skills.bounded_prompt_section(&limits, trace_log_path);
                (
                    bounded.text,
                    bounded.omitted_count > 0,
                    connection.skills.skills().to_vec(),
                    connection.skills.diagnostics().to_vec(),
                )
            };
        let catalog = Catalog {
            skills: &skills_snapshot,
            diagnostics: &diagnostics_snapshot,
        };
        let plan = explicit_binding_plan(catalog.skills, &parsed.borrow().text, &[]);
        let mut preloaded: HashMap<PathBuf, SkillExecution> = HashMap::with_capacity(plan.len());
        for binding in &plan {
            let request = SkillRequest {
                name: binding.name,
                location: Some(binding.path),
                resource: None,
                offset: 0,
            };
            let execution = load_skill(
                LoadEnv {
                    host: SkillHost::new(handles.host.files.as_ref(), handles.host.platform.directories()),
                    tracer: &handles.host.tracer,
                    catalog,
                    limits: &limits,
                    max_tool_result_bytes: Some(max_tool_result_bytes),
                    authorities: &handles.cfg.skill_symlink_authorities().current(),
                },
                request,
            )
            .await
            .unwrap_or_else(|error| {
                SkillExecution::Failure(SkillOutput {
                    model_output: error.to_string(),
                    ..SkillOutput::default()
                })
            });
            preloaded.insert(binding.path.to_path_buf(), execution);
        }
        let explicit_skills = explicit_prompt_section(catalog, &parsed.borrow().text, &[], |name, path| {
            preloaded.remove(path).unwrap_or_else(|| {
                SkillExecution::Failure(SkillOutput {
                    model_output: format!("the skill \"{name}\" was not preloaded for this turn"),
                    ..SkillOutput::default()
                })
            })
        });
        let sections = AgentConfigSections {
            host_instructions,
            client_system_prompt: handles.session.client_system_prompt.borrow().clone(),
            skills_prompt_section,
            skills_omitted,
            explicit_skills_prompt_section: explicit_skills.text,
            custom_tool_guidance: projection.custom_tool_guidance,
        };
        if let Some(bound) = handles.cfg.host_contract.as_ref()
            && !handles.session.contract_started.get()
        {
            let mut request = handles.session.contract_request.borrow_mut();
            if request.as_ref().is_some_and(|given| given != bound) {
                return Ok(internal_error("task contract differs from the host binding".to_owned()));
            }
            *request = Some(bound.clone());
        }
        if let Err(error) = handles
            .session
            .start_task_contract(&handles.host, workspace_root.as_path())
            .await
        {
            return Ok(internal_error(error));
        }
        let mut config = build_agent_config(&handles, sections, None);
        config.contract = handles.session.contract.clone();
        let access_scope = config
            .access_scope
            .clone()
            .unwrap_or_else(|| AccessScope::primary_only(workspace_root.clone()));

        let parsed_input = parsed.borrow();
        let targets = parsed_input.targets.clone();
        let omissions = parsed_input.omissions.clone();
        let omission_summary = parsed_input.omission_summary;
        drop(parsed_input);
        let tracer = Arc::clone(&handles.host.tracer);
        // A journal keeps its turn ids across a restart; the tracer's counter starts over with the
        // process, and a call's idempotency key has to tell the two apart.
        let sourced_turn = journal_state.as_ref().map_or_else(
            || tracer.next_process_turn(),
            |state| trogonai_harness_types::SourcedTurn::durable(TurnId::new(state.turn_id().get())),
        );
        let turn_id = sourced_turn.id();
        let context_turn = trogonai_harness_agent::context_contract::ContextTurnId::scoped(
            handles.session.session_id.as_str(),
            turn_id.get(),
        );
        let _context_turn_lease = handles.cfg.context_registry.begin_context_turn(context_turn);
        let initial_input = InitialContextInput {
            turn: context_turn,
            workspace_root: workspace_root.as_path(),
            access_scope: Some(&access_scope),
            targets: &targets,
            omissions: &omissions,
            omission_summary,
            context_limits: &config.context_limits,
            bounded_reconstruction: false,
        };
        let project_context =
            refresh_project_context(context_enabled, &handles.cfg.context_registry, &initial_input).await;
        if context_enabled {
            handles.connection.borrow_mut().context_snapshot = project_context.gathered().clone();
        }

        // The same projection the preamble's tool guidance comes from, so the
        // request offers only what host and permission policy admit.
        let offered_tools = super::gateway_tools::tool_advertisement(&handles, &active_tools.registry)
            .offered_specs()
            .to_vec();
        let vision_tool_registered = active_tools
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "vision");

        // Admitted before the job is built from the prompt's text, since an
        // image that cannot be fit is replaced by a note in that text.
        let image_limits = trogonai_harness_types::ModelProfile::for_model(&model).image_limits;
        // The prompt's own capture already resolved the directory; only a
        // prompt without images resolves it again, for the earlier turns.
        let earlier_snapshots = if !parsed.borrow().holds_snapshot_directory()
            && history
                .iter()
                .filter_map(trogonai_harness_types::HistoryTurn::user)
                .any(|user| !user.images.is_empty())
        {
            prompt_image_snapshot_directory(&handles).await.ok()
        } else {
            None
        };
        let mut held_images = handles.session.admitted_images.borrow_mut().take_for(image_limits);
        let admitted = parsed
            .borrow_mut()
            .admitted_images(
                ConversationImages {
                    earlier: &history,
                    earlier_snapshots: earlier_snapshots.as_ref(),
                    held: &mut held_images,
                },
                image_limits,
                &handles.session.cancel_token,
            )
            .await;
        let prompt_images = match admitted {
            Ok(images) => images,
            Err(stopped) => {
                return Ok(match stopped {
                    PromptImagesStopped::Unreadable(failure) => {
                        prompt_input_failure(snapshot_failure_as_input(failure))
                    }
                    PromptImagesStopped::Cancelled => TerminalOutcome::StopReason(StopReason::Cancelled),
                    PromptImagesStopped::AdmissionLost => {
                        internal_error("fitting the prompt's images to the provider stopped without answering")
                    }
                });
            }
        };
        let authorized_image_catalog = match handles.session.runtime.borrow().snapshot_image_catalog(&prompt_images) {
            Ok(catalog) => catalog,
            Err(error) => {
                return Ok(internal_error(format!(
                    "the conversation's images could not be catalogued: {}",
                    error.label()
                )));
            }
        };

        let mut job = QueuedPrompt {
            provider: handles.session.settings().provider,
            turn_id,
            history,
            grants: session_grants.clone(),
            skill_bindings: plan
                .iter()
                .filter_map(|binding| {
                    trogonai_harness_skills::SkillName::new(binding.name)
                        .ok()
                        .map(|name| trogonai_harness_agent::prompt_queue::SkillBinding::new(name, binding.path))
                })
                .collect(),
            context_snapshot: project_context.gathered().clone(),
            images: prompt_images,
            authorized_image_catalog,
            ..QueuedPrompt::new(
                parsed.borrow().text.clone(),
                PromptRoute {
                    model: model.clone(),
                    authorization: authorization.clone(),
                    credential_source,
                },
                PermissionSnapshot { mode: permission_mode },
            )
        };

        if journal_state
            .as_ref()
            .is_some_and(|state| state.has_confirmed_yielded_results())
            && handles.session.journal.worker_authority().is_some()
            && handles.session.journal.worker_check().is_ok()
        {
            job.recovery_continuation = trogonai_harness_agent::prompt_queue::RecoveryContinuation::Yielded;
        }
        if let Some(checkpoint) = recovered {
            job.images = checkpoint.user.images.clone();
            job.authorized_image_catalog = match handles.session.runtime.borrow().snapshot_image_catalog(&job.images) {
                Ok(catalog) => catalog,
                Err(error) => return Ok(internal_error(error.label())),
            };
            job.recovery = Some(trogonai_harness_agent::prompt_queue::QueuedRecovery {
                checkpoint,
                source_already_presented: !fresh_output,
            });
        }
        if let Some(hooks) = &handles.hooks {
            hooks.mark_rerun(None);
        }
        let replay_call = match rerun_id {
            Some(id) => {
                let published_mcp_repeats_safely = |name: &str| {
                    handles
                        .session
                        .mcp
                        .facts()
                        .catalog
                        .as_ref()
                        .and_then(|catalog| catalog.published_tool(name))
                        .is_some_and(|(_, tool)| tool.repeats_safely())
                };
                match handles
                    .session
                    .journal
                    .rerun(&id, &active_tools.registry, published_mcp_repeats_safely)
                    .await
                {
                    Ok(call) => {
                        if let Some(hooks) = &handles.hooks {
                            hooks.mark_rerun(Some(call.id.clone()));
                        }
                        Some(call)
                    }
                    Err(error) => return Ok(internal_error(error.to_string())),
                }
            }
            None => None,
        };
        let subagent_host = try_install_subagent_host(&handles);
        let prompt_hooks = handles.session.prompt_hooks.borrow().clone();
        let hook_policy = prompt_hooks.as_ref().map(|_| captured.clone());
        let mut turn_ctx = AcpContext::new(handles.clone(), captured)
            .with_active_tools(&active_tools)
            .with_turn(sourced_turn);
        // A client that reconnected never saw these calls, so each is
        // announced before it is marked, or the update has nothing to land on.
        for call in &unresolved {
            let acp_id = turn_ctx
                .send_tool_call_pending(call)
                .unwrap_or_else(|_| call.id.clone());
            super::tool_execution::send_tool_call_unknown(&turn_ctx, &acp_id, None, None);
        }
        turn_ctx.mcp_advertisement = mcp_advertisement;
        turn_ctx
            .refresh_statusline_identity(workspace_root.as_path().to_string_lossy().as_ref())
            .await;
        let turn = Rc::new(RefCell::new(turn_ctx));
        *turn.borrow_mut().current_prompt_input.borrow_mut() = Some(Rc::clone(&parsed));
        let _subagent_turn = subagent_host
            .as_ref()
            .map(|host| handles.subagent_provider.enter_turn(&turn, host));
        let mut shared = SharedTurn::new(Rc::clone(&turn));
        shared.replay_call = replay_call;
        shared.local_usage = LocalUsage::of(
            handles.host.usage_ledger.as_ref(),
            credential_source,
            job.provider,
            model.as_str(),
            &handles.host.tracer,
            &handles.session.cancel_token,
        );
        let outcomes = AcpToolOutcomes::new(Rc::clone(&turn));
        let clock = Arc::clone(&handles.host.clock);

        tool_world::assemble_tool_world!(
            world,
            handles: &handles,
            turn: &turn,
            shared: &shared,
            outcomes: &outcomes,
            workspace_root: &workspace_root,
            config: &config,
            access_scope: &access_scope,
            active_registry: &active_tools.registry,
        );

        let observation = handles
            .hooks
            .as_ref()
            .map(|hooks| hooks.observation(handles.session.session_id.clone(), job.turn_id));
        let turn_telemetry = handles.host.telemetry.as_ref().and_then(|sink| {
            let turn = std::num::NonZeroU64::new(job.turn_id.get())?;
            let session = crate::prompt::trace_context::session_telemetry(&handles, sink);
            Some(session.turn(
                turn,
                crate::prompt::trace_context::remote_parent(request.params.as_ref()),
            ))
        });
        let mut accounting = TurnAccounting {
            clock: clock.as_ref(),
            origin: CallOrigin::default(),
            cancel: &config.cancel,
            observation: observation.as_ref(),
            telemetry: turn_telemetry.as_ref(),
            network: Some(handles.session.diagnostics.as_ref()),
        };
        let describer = Describer::new(&active_tools.registry, config.workspace_root().to_str().unwrap_or(""));
        let diff_markers = DiffMarkerStyles::default();
        let subagent_status_renderer = AcpSubagentStatusRenderer::new(Rc::clone(&turn));
        let subagent_status_renderer = subagent_host
            .is_some()
            .then_some(&subagent_status_renderer as &dyn trogonai_harness_types::SubagentStatusRenderer);
        *handles.session.kernel_turn_usage.borrow_mut() = ProviderUsage::default();
        // Seeded before the turn sends anything, so every reply it accepts is counted.
        let tokens_spent = handles.session.tokens_spent().await;
        handles.session.context_used.set(ContextUsed::NONE);
        handles.session.steering.begin(job.turn_id);
        // Its own context, so a hook call never borrows the turn's.
        let hook_ctx = hook_policy.map(|policy| AcpContext::new(handles.clone(), policy));
        let mut steering = crate::prompt_hook_runner::PromptHookBoundary::new(
            &handles.session.steering,
            prompt_hooks
                .zip(hook_ctx.as_ref())
                .map(|(hooks, caller)| crate::prompt_hook_runner::HookRun {
                    hooks,
                    caller,
                    timer: handles.host.timer.as_ref(),
                    clock: clock.as_ref(),
                    tracer: tracer.as_ref(),
                    session_id: handles.session.session_id.as_str(),
                }),
        );
        let checkpoints = (handles.session.journal.is_attached()
            || handles.session.log.is_writable()
            || handles.session.wasm.borrow().is_some())
        .then_some(&shared as &dyn RecoveryCheckpointStore);
        let session_writer = handles
            .session
            .log
            .is_writable()
            .then_some(&shared as &dyn SessionWriterCheck);

        // A hook the embedding host gave this session wins over the launch's.
        let mut model_call_hook = handles.cfg.model_call_hook.clone();
        if let Some(hook) = handles.session.model_call_hook.borrow().clone() {
            model_call_hook = Some(hook);
        }
        if let Some(turn) = &hosted {
            model_call_hook = Some(Arc::new(super::hosted_call::HostedCall::new(
                &handles,
                turn.history.clone(),
                turn.batch.clone(),
                turn.corrections.clone(),
            )));
        }
        // Only a hook can send a conversation the turns would not lay out, and
        // only a writable log has a place to keep it, so a session without
        // both reads and writes nothing here.
        let adopted_transcripts = (hosted.is_none() && model_call_hook.is_some() && handles.session.log.is_writable())
            .then(|| {
                crate::adopted_transcripts::SessionTranscripts::new(
                    handles.session.log.clone(),
                    Rc::clone(&handles.host),
                )
            });
        let seams = TurnRunSeams {
            capabilities: &shared,
            surface: &shared,
            parent: Some(&shared),
            providers: &shared,
            credential: TurnCredential {
                active: authorization,
                source: credential_source,
                account_id: captured_account.as_ref(),
                bound_host_provider,
                refresher: Some(&shared),
            },
            accounting: &mut accounting,
            checkpoints,
            failed_prompt_restorer: None,
            session_writer,
            advisor: None,
            clock: clock.as_ref(),
            timer: handles.host.timer.as_ref(),
            text: &shared,
            notices: &shared,
            errors: &shared,
            statuses: &shared,
            rows: &shared,
            describer: &describer,
            registry: &active_tools.registry,
            diff_markers: &diff_markers,
            progress: None,
            semantic: None,
            usage: Some(&shared),
            session_spent: Some(tokens_spent),
            parent_budget: None,
            rejected: Some(&outcomes),
            failed: Some(&outcomes),
            full_detail: Some(&shared),
            inner_usage: Some(&shared),
            activity: None,
            preparation: OutputPreparation {
                store_available: false,
                limit: max_tool_result_bytes,
            },
            closing: &shared,
            lifecycle: LifecycleContext::new(world.hooks, world.scope),
            tools: world.tool_seams,
            tracer: tracer.as_ref(),
            context: TraceContext::default(),
            steering: Some(&mut steering),
            subagent_status_renderer,
            model_call: model_call_hook.as_deref(),
            adoptions: adopted_transcripts
                .as_ref()
                .map(|transcripts| transcripts as &dyn trogonai_harness_agent::model_call_hook::AdoptedTranscripts),
            history_recovery: Some(&shared),
        };
        let turn_run = TurnRun {
            config: &config,
            job: &job,
            context_enabled,
            images: &held_images,
            vision_tool_registered,
            offered_tools,
        };

        // The turn reads the cache itself from here on.
        super::cache_keepalive::settle(&handles.session, &handles.host).await;

        // The title is a model call of its own, made beside the turn, and a
        // count of the turn's calls has to include it.
        let title_provider = trogonai_harness_agent::journaled_provider::JournaledProvider::new(
            crate::server::stream_provider_for(
                &handles.cfg,
                handles.session.settings().provider,
                &handles.connection.borrow(),
                &handles.host,
                handles.session.cancel_token.clone(),
                Some(&handles.session.session_id),
            ),
            Arc::clone(&handles.session.diagnostics) as Arc<dyn trogonai_harness_agent::gateway_step::NetworkJournal>,
            Arc::clone(&handles.host.clock),
            trogonai_harness_gateway::ModelPurpose::Title,
        )
        .within(CallOrigin {
            turn: std::num::NonZeroU64::new(job.turn_id.get()),
            step: None,
            subagent: None,
        });
        maybe_start_acp_title_task(
            &handles.connection.borrow(),
            Arc::new(title_provider),
            &handles.session,
            &parsed.borrow().text,
            false,
        );

        let prompt_result = run_prompt(seams, turn_run).await;
        if let Err(error) = handles.session.persist_tool_usage(&handles.host).await {
            trace_log!(handles.host.tracer, "acp", "tool model usage not recorded: {error}");
        }
        if let Some(active) = handles.session.contract.current()
            && let Err(error) = handles
                .session
                .persist_task_contract(&handles.host, active.record())
                .await
        {
            // The turn already ended; the claims it spent stay spent in memory
            // for this connection, and the trace says the log did not take them.
            trace_log!(
                handles.host.tracer,
                "contract",
                "the claims this turn spent were not recorded err={error}"
            );
        }
        handles
            .session
            .admitted_images
            .borrow_mut()
            .keep(image_limits, held_images);
        handles.session.steering.finish(job.turn_id);
        handles.subagent_provider.clear_turn();
        complete_acp_title_task(&handles.session).await;

        if let Some(hosted) = &hosted {
            if hosted.completed.load(Ordering::SeqCst) {
                return Ok(hosted.finish(TerminalOutcome::ended(
                    StopReason::EndTurn,
                    *handles.session.kernel_turn_usage.borrow(),
                )));
            }
            if handles.session.cancel_flag.load(Ordering::SeqCst) {
                return Ok(hosted.finish(TerminalOutcome::StopReason(StopReason::Cancelled)));
            }
            if let Some(failure) = hosted.requests.failure() {
                return Ok(
                    hosted.finish(TerminalOutcome::RpcError(crate::jsonrpc::RpcError::provider_failure(
                        failure,
                    ))),
                );
            }
            if hosted.model_call_refused.load(Ordering::SeqCst) {
                return Ok(hosted.finish(TerminalOutcome::StopReason(StopReason::Refused)));
            }
            if matches!(
                &prompt_result,
                Err(TurnExecutionError::Attempting(
                    AttemptLoopError::ContextCapacityExceeded
                ))
            ) {
                return Ok(
                    hosted.finish(TerminalOutcome::RpcError(crate::jsonrpc::RpcError::provider_failure(
                        crate::jsonrpc::ProviderFailure::ContextCapacityExceeded,
                    ))),
                );
            }
        }
        if let Err(error) = prompt_result {
            // The failed turn's request carries a turn history does not.
            handles.session.last_turn_request.clear();
            let ending = match error {
                TurnExecutionError::Attempting(AttemptLoopError::ProviderFailed(_))
                | TurnExecutionError::Unusable(UnusableAnswer::ProviderFailed { .. } | UnusableAnswer::Interrupted) => {
                    turn.borrow().ending()
                }
                TurnExecutionError::Opening(_) => TerminalOutcome::StopReason(StopReason::Cancelled),
                _ => internal_error(error.to_string()),
            };
            return Ok(match hosted {
                Some(hosted) => hosted.finish(ending),
                None => ending,
            });
        }
        let ending = turn.borrow().ending();

        if hosted.is_none()
            && let Err(error) = send_active_session_info_update_for_handles(&handles).await
        {
            trace_log!(
                handles.host.tracer,
                "acp",
                "session info update not delivered after prompt: {error}"
            );
        }
        if let Err(error) = send_active_session_usage_update_for_handles(&handles) {
            trace_log!(
                handles.host.tracer,
                "acp",
                "session usage update not delivered after prompt: {error}"
            );
        }

        if hosted.is_none() {
            parsed.borrow_mut().retain_image_snapshots();
            // A summary replaces the prefix the keep-alive would re-send.
            super::history_summary::summarize_if_due(&handles, &ending).await;
            super::cache_keepalive::maybe_start(&handles);
        }

        Ok(match hosted {
            Some(hosted) => hosted.finish(ending),
            None => ending,
        })
    }
}

pub(crate) fn snapshot_failure_as_input(failure: SnapshotFailureError) -> PromptInputFailure {
    if matches!(failure, SnapshotFailureError::TooLarge) {
        PromptInputFailure::ImageTooLarge
    } else {
        PromptInputFailure::InvalidPromptImage
    }
}

#[cfg(test)]
mod tests;
