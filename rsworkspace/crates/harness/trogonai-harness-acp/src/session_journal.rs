//! Host-owned persistence shared by typed embedding and ACP turns.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use futures_util::lock::Mutex;
use serde_json::Value;
use trogonai_harness_agent::portable_journal::{
    InputDisposition, InputKind, Journal, JournalError, JournalEvent, JournalInput, JournalInputId, JournalProgress,
    JournalState, JournalToolResult, JournalTurnId,
};
use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_host::journal::{JournalId, JournalStore};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_types::{ToolCall, ToolCallId};

/// Why an explicit rerun was not recorded.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RerunError {
    /// The journal could not find or record the rerun.
    #[error("portable journal: {0}")]
    Journal(#[from] JournalError),
    /// Running the call twice is not known to be safe.
    #[error("a call to `{0}` is not known to be safe to run twice; resume the turn instead")]
    NotReplaySafe(trogonai_harness_types::ToolName),
}

/// Whether running `call` a second time is known to be safe.
///
/// A call no registered tool answers to is an MCP call, or one to a tool this
/// session no longer has; `published_mcp_repeats_safely` answers for it from
/// the session's MCP catalog. The server also gets the call's idempotency key,
/// but whether it deduplicates on it is up to the server.
fn call_repeats_safely(
    tools: &trogonai_harness_tooling::Registry,
    published_mcp_repeats_safely: impl FnOnce(&str) -> bool,
    call: &ToolCall,
) -> bool {
    match tools.get(&call.name) {
        Some(tool) => repeats_safely(tool.as_ref(), call),
        None => published_mcp_repeats_safely(call.name.as_str()),
    }
}

/// Whether running `call` to `tool` a second time is known to be safe.
///
/// A tool the embedding executes declares this in its replay policy, and the
/// default is that it is not; its runtime refuses a second start only while it
/// remembers the first, which a restart forgets. Of the tools the harness runs
/// itself, only a command that reads repeats: a command can change anything,
/// and nothing can recognise it run again. Other built-in calls are left to
/// whoever asked for the rerun.
fn repeats_safely(tool: &dyn trogonai_harness_contracts::Tool, call: &ToolCall) -> bool {
    if let Some(policy) = tool.host_execution_policy() {
        return policy.replay() == trogonai_harness_contracts::HostToolReplayPolicy::Idempotent;
    }
    let arguments = serde_json::from_str(&call.arguments_json).unwrap_or(Value::Null);
    !tool.uses_command_authority(&arguments) || tool.call_reads_only(&arguments)
}

/// Optional serialized owner of a portable session journal.
#[derive(Clone, Default)]
pub struct SessionJournal {
    owner: Rc<Mutex<Option<Journal>>>,
    claim_wait: Rc<RefCell<Option<trogonai_harness_host::claim_guard::ClaimWait>>>,
    attached: Rc<Cell<bool>>,
    fenced: Rc<Cell<bool>>,
    active_input: Rc<RefCell<Option<JournalInputId>>>,
    /// Names this opening's prompts apart from every earlier one's: a client
    /// numbers its requests from one again on each connection, so a journal
    /// reopened by a later connection already holds the same request ids.
    input_scope: Rc<RefCell<Option<String>>>,
    authority: Rc<RefCell<Option<crate::worker_handoff::WorkerAuthority>>>,
    pub(crate) recorded_read_readmission: Rc<RefCell<Option<crate::recorded_read_resume::RecordedReadReadmission>>>,
    pub(crate) recorded_read_generation: Rc<Cell<u64>>,
}

impl SessionJournal {
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.owner, &other.owner)
    }

    pub(crate) fn invalidate_recorded_read(&self) {
        self.recorded_read_generation
            .set(self.recorded_read_generation.get().saturating_add(1));
        self.recorded_read_readmission.borrow_mut().take();
    }

    pub(crate) fn bind_worker(
        &self,
        authority: crate::worker_handoff::WorkerAuthority,
        wait: trogonai_harness_host::claim_guard::ClaimWait,
    ) {
        self.invalidate_recorded_read();
        *self.authority.borrow_mut() = Some(authority);
        *self.claim_wait.borrow_mut() = Some(wait);
    }

    pub(crate) fn worker_authority(
        &self,
    ) -> Option<(
        Arc<dyn trogonai_harness_host::handoff::HandoffStore>,
        trogonai_harness_host::handoff::WorkerClaim,
    )> {
        self.authority
            .borrow()
            .as_ref()
            .map(|authority| (authority.store.clone(), authority.claim.clone()))
    }

    pub(crate) fn worker_check(&self) -> Result<(), JournalError> {
        if self.fenced.get() {
            return Err(JournalError::Poisoned);
        }
        self.authority
            .borrow()
            .as_ref()
            .map_or(Ok(()), crate::worker_handoff::WorkerAuthority::journal_check)
    }

    pub(crate) async fn run_effect<F, T>(
        &self,
        effect: F,
    ) -> Result<T, trogonai_harness_agent::parallel_execution::ToolRunError>
    where
        F: std::future::Future<Output = Result<T, trogonai_harness_agent::parallel_execution::ToolRunError>>,
    {
        let authority = self.authority.borrow().clone();
        let wait = self.claim_wait.borrow().clone();
        match (authority, wait) {
            (Some(authority), Some(wait)) => trogonai_harness_host::claim_guard::retain_current(
                authority.store.as_ref(),
                &authority.claim,
                &wait,
                effect,
            )
            .await
            .map_err(|error| match error {
                trogonai_harness_host::claim_guard::GuardError::Cancelled => {
                    trogonai_harness_agent::parallel_execution::ToolRunError::Cancelled
                }
                trogonai_harness_host::claim_guard::GuardError::Authority(error) => {
                    trogonai_harness_agent::parallel_execution::ToolRunError::Failed(error.to_string())
                }
            })?,
            (None, None) => effect.await,
            _ => Err(trogonai_harness_agent::parallel_execution::ToolRunError::Failed(
                "claimed execution is missing its host wait context".to_owned(),
            )),
        }
    }

    pub(crate) fn guard_provider(
        &self,
        provider: Arc<dyn trogonai_harness_contracts::provider::StreamProvider>,
    ) -> Arc<dyn trogonai_harness_contracts::provider::StreamProvider> {
        match self.authority.borrow().clone() {
            Some(authority) => crate::worker_handoff::guard_provider(provider, authority),
            None => provider,
        }
    }

    async fn append(&self, journal: &mut Journal, event: JournalEvent) -> Result<(), JournalError> {
        if self.authority.borrow().is_some() {
            journal.append_merging_inputs(event).await?;
        } else {
            journal.append(event).await?;
        }
        Ok(())
    }

    /// Names the prompts accepted from here on with `scope`, as well as their
    /// request id.
    pub(crate) fn scope_inputs(&self, scope: String) {
        *self.input_scope.borrow_mut() = Some(scope);
    }

    /// Whether this session has portable persistence.
    #[must_use]
    pub fn is_attached(&self) -> bool {
        self.attached.get()
    }

    /// Opens a bounded journal once, without dispatching restored work.
    pub async fn open(&self, store: Arc<dyn JournalStore>, id: JournalId) -> Result<JournalState, JournalError> {
        self.invalidate_recorded_read();
        let mut owner = self.owner.lock().await;
        if owner.is_some() {
            return Err(JournalError::Invalid);
        }
        let journal = Journal::open(store, id).await?;
        let state = journal.state().clone();
        *owner = Some(journal);
        self.attached.set(true);
        Ok(state)
    }

    /// Copies acknowledged state without granting execution authority.
    pub async fn state(&self) -> Option<JournalState> {
        self.confirmed_state().await.ok()
    }

    /// [`Self::state`], keeping why the stored journal could not be confirmed.
    pub(crate) async fn confirmed_state(&self) -> Result<JournalState, JournalError> {
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid)?;
        if self.authority.borrow().is_some() {
            journal.merge_inputs().await?;
        }
        Ok(journal.state().clone())
    }

    pub(crate) async fn replace_history(
        &self,
        summary: trogonai_harness_types::history::CompactedSummaryHistoryTurn,
        prefix: Option<trogonai_harness_types::history::AssistantHistoryTurn>,
        cut: Option<trogonai_harness_types::history::ContextHistoryCut>,
    ) -> Result<JournalState, JournalError> {
        self.worker_check()?;
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid)?;
        if self.authority.borrow().is_some() {
            journal.merge_inputs().await?;
        }
        let idle = journal.state().open_turn().is_none();
        let input = if idle { self.active_input.borrow().clone() } else { None };
        let replacement = journal
            .state()
            .prepare_history_replacement(summary, prefix, cut, input)?;
        self.append(journal, JournalEvent::ContextCompacted(Box::new(replacement)))
            .await?;
        if idle {
            *self.active_input.borrow_mut() = None;
        }
        Ok(journal.state().clone())
    }

    pub(crate) async fn apply_yielded_results(&self) -> Result<(), JournalError> {
        if self.authority.borrow().is_none() {
            return Err(JournalError::Invalid);
        }
        self.worker_check()?;
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid)?;
        journal.merge_inputs().await?;
        if !journal.state().open_turn().is_some_and(|open| open.is_yielded()) {
            return Err(JournalError::Invalid);
        }
        let pending = journal
            .state()
            .pending_external_results()
            .map(|result| result.receipt.clone())
            .collect::<Vec<_>>();
        for receipt in pending {
            self.append(journal, JournalEvent::ExternalResultApplied(receipt))
                .await?;
        }
        if journal
            .state()
            .open_turn()
            .is_none_or(|open| open.ambiguous_calls().next().is_some())
        {
            return Err(JournalError::Invalid);
        }
        self.worker_check()
    }

    /// Compacts acknowledged data without dropping pending inputs or open intent.
    pub async fn snapshot(&self) -> Result<(), JournalError> {
        self.owner
            .lock()
            .await
            .as_mut()
            .ok_or(JournalError::Invalid)?
            .snapshot()
            .await
    }

    /// Stops this owner after a host-reported fence, preserving acknowledged data.
    pub async fn fence(&self) {
        self.invalidate_recorded_read();
        self.fenced.set(true);
        if let Some(journal) = self.owner.lock().await.as_mut() {
            journal.fence();
        }
    }

    pub(crate) async fn ready(&self) -> Result<(), JournalError> {
        self.worker_check()?;
        if self.owner.lock().await.as_ref().is_some_and(Journal::is_poisoned) {
            return Err(JournalError::Poisoned);
        }
        Ok(())
    }

    pub(crate) async fn accept(&self, input: JournalInput) -> Result<(), JournalError> {
        self.worker_check()?;
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid)?;
        if self.authority.borrow().is_some() {
            journal.merge_inputs().await?;
        }
        if journal.is_poisoned() {
            return Err(JournalError::Poisoned);
        }
        if let Some(stored) = journal
            .state()
            .inputs()
            .iter()
            .find(|stored| stored.input.id == input.id)
        {
            return if stored.input == input {
                Ok(())
            } else {
                Err(JournalError::Invalid)
            };
        }
        self.append(journal, JournalEvent::InputAccepted(input)).await?;
        Ok(())
    }

    pub(crate) async fn begin(&self, request_id: &str, params: &Value) -> Result<(), JournalError> {
        if !self.is_attached() {
            return Ok(());
        }
        self.ready().await?;
        let meta = &params["_meta"]["trogonai"];
        let state = self.confirmed_state().await?;
        if meta["journalResume"].as_bool() == Some(true) {
            if state.open_turn().is_none() {
                return Err(JournalError::Invalid);
            }
            *self.active_input.borrow_mut() = None;
            return Ok(());
        }
        if let Some(open) = state.open_turn() {
            return Err(match open.ambiguous_calls().next() {
                Some(call) => JournalError::UnresolvedToolCall(call.id.clone()),
                None => JournalError::Invalid,
            });
        }
        let text = serde_json::to_string(params.get("prompt").ok_or(JournalError::Invalid)?)
            .map_err(|_| JournalError::Invalid)?;
        let id = match meta["journalInputId"].as_str() {
            Some(id) => JournalInputId::new(id)?,
            None => match self.input_scope.borrow().as_deref() {
                Some(scope) => JournalInputId::new(format!("prompt/{scope}/{request_id}"))?,
                None => JournalInputId::new(format!("prompt/{request_id}"))?,
            },
        };
        let existing = state.inputs().iter().find(|stored| stored.input.id == id);
        if let Some(existing) = existing {
            if existing.disposition != InputDisposition::Pending || existing.input.text != text {
                return Err(JournalError::Invalid);
            }
        } else if meta["journalInputId"].is_string() {
            return Err(JournalError::Invalid);
        } else {
            self.accept(JournalInput {
                id: id.clone(),
                operation: None,
                kind: InputKind::FollowUp,
                text,
            })
            .await?;
        }
        *self.active_input.borrow_mut() = Some(id);
        Ok(())
    }

    pub(crate) async fn progress(
        &self,
        mut checkpoint: RecoveryCheckpoint,
        steers: &[trogonai_harness_agent::kernel_snapshot::KernelSteerReceipt],
    ) -> Result<(), JournalError> {
        durable_execution(&mut checkpoint.execution);
        let mut owner = self.owner.lock().await;
        let Some(journal) = owner.as_mut() else {
            return Ok(());
        };
        if self.authority.borrow().is_some() {
            journal.merge_inputs().await?;
        }
        if let Some(open) = journal.state().open_turn() {
            checkpoint.authority = open.checkpoint().authority.clone();
        }
        let active_input = self.active_input.borrow().clone();
        let placed = journal
            .state()
            .pending_inputs()
            .filter(|input| {
                active_input.as_ref() == Some(&input.input.id)
                    || (input.input.kind == InputKind::Steer
                        && steers.iter().any(|steer| {
                            input.input.id.as_str().strip_prefix("steer/") == Some(steer.message_id.as_str())
                                && steer.model_call_index.is_some()
                        }))
            })
            .map(|input| input.input.id.clone())
            .collect();
        let turn_id = if journal.state().open_turn().is_none() {
            active_input
                .as_ref()
                .map(|id| JournalTurnId::new(id.as_str()))
                .transpose()?
        } else {
            None
        };
        self.append(
            journal,
            JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint,
                placed,
                model: None,
                turn_id,
            })),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn intent(&self, calls: &[ToolCall]) -> Result<(), JournalError> {
        let mut owner = self.owner.lock().await;
        if let Some(journal) = owner.as_mut() {
            if self.authority.borrow().is_some() {
                journal.merge_inputs().await?;
            }
            let pending = journal
                .state()
                .open_turn()
                .ok_or(JournalError::Invalid)?
                .ambiguous_calls()
                .collect::<Vec<_>>();
            let calls = calls
                .iter()
                .cloned()
                .map(durable_call)
                .filter(|call| !pending.contains(&call))
                .collect::<Vec<_>>();
            if !calls.is_empty() {
                self.append(journal, JournalEvent::ToolIntent(calls)).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn before_effect(&self, call: &ToolCall) -> Result<(), JournalError> {
        let mut owner = self.owner.lock().await;
        if let Some(journal) = owner.as_mut() {
            if self.authority.borrow().is_some() {
                journal.merge_inputs().await?;
            }
            let open = journal.state().open_turn().ok_or(JournalError::Invalid)?;
            let call = durable_call(call.clone());
            if !open.ambiguous_calls().any(|pending| *pending == call) {
                return Err(JournalError::Invalid);
            }
            let checkpoint = open.checkpoint().clone();
            self.append(
                journal,
                JournalEvent::TurnProgress(Box::new(JournalProgress {
                    checkpoint,
                    placed: Vec::new(),
                    model: None,
                    turn_id: None,
                })),
            )
            .await?;
        }
        self.worker_check()?;
        Ok(())
    }

    pub(crate) async fn record_reply_usage(
        &self,
        reply: trogonai_harness_session::reply_usage::ReplyUsage,
    ) -> Result<(), JournalError> {
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid)?;
        self.append(journal, JournalEvent::ReplyUsage(reply)).await
    }

    /// Records a finished call so a restart answers it with its real result.
    /// A result that cannot be recorded leaves the call to the next progress.
    pub(crate) async fn record_result(
        &self,
        call: &ToolCall,
        outcome: &Result<
            trogonai_harness_agent::tool_contracts::ToolExecutionResult,
            trogonai_harness_agent::parallel_execution::ToolRunError,
        >,
    ) {
        let Ok(result) = outcome else {
            return;
        };
        // A cancelled call is answered as possibly executed, except a program
        // that knows what it changed: its account is the better answer.
        if result.cancelled && result.script_changes.is_empty() {
            return;
        }
        let mut owner = self.owner.lock().await;
        let Some(journal) = owner.as_mut() else {
            return;
        };
        let announced = journal
            .state()
            .open_turn()
            .is_some_and(|open| open.ambiguous_calls().any(|pending| pending.id == call.id));
        if !announced {
            return;
        }
        let event = JournalEvent::ToolResult(JournalToolResult::new(
            call.id.clone(),
            call.name.clone(),
            if result.status == trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure
                && (result.denied
                    || result.failure_kind == trogonai_harness_agent::tool_contracts::ToolFailureKind::Denied)
            {
                trogonai_harness_types::PersistedToolStatus::Denied
            } else {
                match result.status {
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success => {
                        trogonai_harness_types::PersistedToolStatus::Success
                    }
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure => {
                        trogonai_harness_types::PersistedToolStatus::Failure
                    }
                }
            },
            result.model_output.clone(),
            result.images.clone(),
        ));
        let _ = self.append(journal, event).await;
    }

    async fn append_best_effort(&self, event: JournalEvent) {
        let mut owner = self.owner.lock().await;
        if let Some(journal) = owner.as_mut() {
            // A record that cannot be written only means a rerun goes live
            // from here, which is what it would do with no record at all.
            let _ = self.append(journal, event).await;
        }
    }

    /// Records an explicit rerun of one possibly executed call.
    ///
    /// A call that [`call_repeats_safely`] does not allow is refused before
    /// anything is recorded, and stays possibly executed.
    pub(crate) async fn rerun(
        &self,
        id: &ToolCallId,
        tools: &trogonai_harness_tooling::Registry,
        published_mcp_repeats_safely: impl FnOnce(&str) -> bool,
    ) -> Result<ToolCall, RerunError> {
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid)?;
        if self.authority.borrow().is_some() {
            journal.merge_inputs().await?;
        }
        let call = journal
            .state()
            .open_turn()
            .and_then(|open| open.ambiguous_calls().find(|call| call.id == *id))
            .cloned()
            .ok_or(JournalError::Invalid)?;
        if !call_repeats_safely(tools, published_mcp_repeats_safely, &call) {
            return Err(RerunError::NotReplaySafe(call.name));
        }
        self.append(journal, JournalEvent::ToolRerun(id.clone())).await?;
        Ok(call)
    }

    pub(crate) async fn commit(
        &self,
        mut turn: trogonai_harness_types::history::HistoryTurn,
        settings: &crate::active_session::SessionSettings,
        steers: &[trogonai_harness_agent::kernel_snapshot::KernelSteerReceipt],
    ) -> Result<trogonai_harness_types::history::HistoryTurn, JournalError> {
        if !self.is_attached() {
            return Ok(turn);
        }
        let state = self.confirmed_state().await?;
        if let Some(execution) = turn.execution_mut() {
            durable_execution(execution);
        }
        if let Some(user) = turn.user().cloned() {
            if let Some(open) = state.open_turn() {
                let resumed = open.resume_checkpoint();
                if let Some(execution) = turn.execution_mut() {
                    for step in resumed.execution.tool_steps {
                        for result in step.tool_results {
                            if execution
                                .tool_steps
                                .iter()
                                .flat_map(|step| &step.tool_results)
                                .any(|stored| stored.call == result.call)
                            {
                                continue;
                            }
                            let Some(call) = step.tool_calls.iter().find(|call| call.id == result.call) else {
                                continue;
                            };
                            if let Some(stored) = execution
                                .tool_steps
                                .iter_mut()
                                .find(|step| step.tool_calls.iter().any(|stored| stored.id == call.id))
                            {
                                stored.tool_results.push(result);
                            } else {
                                execution
                                    .tool_steps
                                    .push(trogonai_harness_types::execution::ToolExecutionStep::new(
                                        vec![call.clone()],
                                        vec![result],
                                    ));
                            }
                        }
                    }
                }
            }
            // A stopped turn's in-flight call is now answered in its execution as
            // possibly executed, which is the accurate answer for a call with
            // durable intent. Keeping it in flight as well would show the model the
            // same call twice, with a second answer that says it was aborted.
            if let trogonai_harness_types::history::HistoryTurn::Interrupted(entry) = &mut turn {
                entry.settle_answered_call();
            }
            let mut checkpoint = state.open_turn().map_or_else(
                || RecoveryCheckpoint {
                    disposition: trogonai_harness_session::durable_state::RecoveryCheckpointDisposition::Continuable,
                    turn_id: state.turn_id(),
                    user: user.clone(),
                    assistant_source: trogonai_harness_session::DurableBytes::new(Vec::new()),
                    execution: trogonai_harness_types::ExecutionMemory::default(),
                    cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
                    action: trogonai_harness_types::ModelRecoveryAction::Paused,
                    tool_state: trogonai_harness_session::RecoveryToolState::None,
                    authority: trogonai_harness_session::TurnAuthority::new(settings.provider, settings.model.clone()),
                    requested_fast_mode: settings.fast_mode,
                    fast_mode: settings.fast_mode,
                    attempts: trogonai_harness_session::ProviderAttempts::new(std::num::NonZeroUsize::MIN),
                },
                |open| open.checkpoint().clone(),
            );
            checkpoint.user = user;
            checkpoint.execution = turn.execution().cloned().unwrap_or_default();
            self.progress(checkpoint, steers).await?;
        }
        let mut owner = self.owner.lock().await;
        self.append(
            owner.as_mut().ok_or(JournalError::Invalid)?,
            JournalEvent::TurnCommitted(turn.clone()),
        )
        .await?;
        *self.active_input.borrow_mut() = None;
        Ok(turn)
    }
}

fn durable_call(mut call: ToolCall) -> ToolCall {
    call.provisional_id = None;
    call
}

fn durable_execution(execution: &mut trogonai_harness_types::ExecutionMemory) {
    for step in &mut execution.tool_steps {
        for call in &mut step.tool_calls {
            call.provisional_id = None;
        }
        for result in &mut step.tool_results {
            // The native durable codec reserves zero for an absent timestamp.
            result.created_at = result.created_at.filter(|at| at.as_millis() != 0);
        }
    }
}

pub(crate) fn prompt_blocks(text: &str, images: &[crate::embedding::PromptImage]) -> Vec<Value> {
    let mut text_block = serde_json::Map::new();
    text_block.insert("type".to_owned(), Value::String("text".to_owned()));
    text_block.insert("text".to_owned(), Value::String(text.to_owned()));
    let mut blocks = vec![Value::Object(text_block)];
    for image in images {
        let mut block = serde_json::Map::new();
        block.insert("type".to_owned(), Value::String("image".to_owned()));
        block.insert(
            "data".to_owned(),
            Value::String(trogonai_harness_text::base64::encode(&image.bytes)),
        );
        block.insert("mimeType".to_owned(), Value::String(image.media_type.clone()));
        blocks.push(Value::Object(block));
    }
    blocks
}

pub(crate) fn rerun_provider(
    provider: Arc<dyn trogonai_harness_contracts::provider::StreamProvider>,
    call: ToolCall,
) -> Arc<dyn trogonai_harness_contracts::provider::StreamProvider> {
    Arc::new(RerunProvider {
        provider,
        call: std::sync::Mutex::new(Some(call)),
    })
}

struct RerunProvider {
    provider: Arc<dyn trogonai_harness_contracts::provider::StreamProvider>,
    call: std::sync::Mutex<Option<ToolCall>>,
}

#[async_trait::async_trait]
impl trogonai_harness_contracts::provider::StreamProvider for RerunProvider {
    async fn stream(
        &self,
        request: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, trogonai_harness_contracts::provider::ProviderError>
    {
        #[expect(
            clippy::expect_used,
            reason = "a poisoned lock means another thread already panicked mid-update"
        )]
        let call = self.call.lock().expect("rerun provider poisoned").take();
        if let Some(call) = call {
            return Ok(Box::pin(futures_util::stream::iter([
                Ok(StreamEvent::ToolCallStarted {
                    id: call.id.clone(),
                    name: call.name.clone(),
                }),
                Ok(StreamEvent::ToolArguments {
                    id: call.id.clone(),
                    chunk: call.arguments_json.clone(),
                }),
                Ok(StreamEvent::Finished(Box::new(
                    trogonai_harness_types::ProviderCompletion {
                        finish_reason: Some(trogonai_harness_types::FinishReason::ToolCalls),
                        tool_calls: vec![call],
                        ..trogonai_harness_types::ProviderCompletion::default()
                    },
                ))),
            ])));
        }
        self.provider.stream(request).await
    }

    async fn models(
        &self,
    ) -> Result<Vec<trogonai_harness_types::ModelId>, trogonai_harness_contracts::provider::ProviderError> {
        self.provider.models().await
    }
}

/// A code-mode program's run is kept in the session's portable journal, so a
/// rerun of an interrupted `run_script` call replays what it was given.
#[async_trait::async_trait(?Send)]
impl trogonai_harness_agent::script_run::ScriptReplayJournal for SessionJournal {
    async fn recorded(&self, call: &ToolCallId) -> Option<trogonai_harness_agent::portable_journal::ScriptRecord> {
        let owner = self.owner.lock().await;
        owner.as_ref()?.state().open_turn()?.script(call).cloned()
    }

    async fn interrupted(&self, call: &ToolCallId) -> Option<trogonai_harness_agent::portable_journal::ScriptStart> {
        let owner = self.owner.lock().await;
        owner.as_ref()?.state().open_turn()?.interrupted_script(call).cloned()
    }

    async fn interrupted_changes(
        &self,
        call: &ToolCallId,
    ) -> Vec<trogonai_harness_agent::portable_journal::RecordedChange> {
        let owner = self.owner.lock().await;
        owner
            .as_ref()
            .and_then(|journal| journal.state().open_turn())
            .map(|open| open.interrupted_script_changes(call).to_vec())
            .unwrap_or_default()
    }

    async fn started(&self, start: trogonai_harness_agent::portable_journal::ScriptStart) {
        self.append_best_effort(JournalEvent::ScriptStarted(start)).await;
    }

    async fn answered(&self, answer: trogonai_harness_agent::portable_journal::ScriptAnswer) {
        self.append_best_effort(JournalEvent::ScriptAnswered(answer)).await;
    }

    async fn change_starting(
        &self,
        start: trogonai_harness_agent::portable_journal::ScriptChangeStart,
    ) -> Result<(), trogonai_harness_agent::script_run::ChangeNotRecordedError> {
        let not_recorded = |error: JournalError| {
            trogonai_harness_agent::script_run::ChangeNotRecordedError::new(format!("portable journal: {error}"))
        };
        let mut owner = self.owner.lock().await;
        let journal = owner.as_mut().ok_or(JournalError::Invalid).map_err(not_recorded)?;
        self.append(journal, JournalEvent::ScriptChangeStarted(start))
            .await
            .map_err(not_recorded)?;
        // A worker whose claim moved on while it was writing must not go on to
        // the change either.
        self.worker_check().map_err(not_recorded)
    }

    async fn change_ended(&self, end: trogonai_harness_agent::portable_journal::ScriptChangeEnd) {
        self.append_best_effort(JournalEvent::ScriptChangeEnded(end)).await;
    }

    async fn diverged(&self, divergence: trogonai_harness_agent::portable_journal::ScriptDivergence) {
        self.append_best_effort(JournalEvent::ScriptDiverged(divergence)).await;
    }
}

#[cfg(test)]
mod tests;
