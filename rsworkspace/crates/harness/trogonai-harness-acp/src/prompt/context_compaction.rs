//! Durable model-context compaction shared by ACP and typed guest prompts.

use crate::active_session::ActiveSessionState;
use crate::jsonrpc::{RpcError, error_code};
use crate::prompt::agent_config::{cache_partition, configured_responses};
use crate::prompt::context::AcpContext;
use crate::prompt::handle_prompt::SharedTurn;
use crate::prompt::history_turn::give_up_kept_turn;
use crate::prompt::recovery_checkpoint::kept_checkpoint;
use crate::prompt_seam::TerminalOutcome;
use crate::server::ServerHost;
use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_agent::context_compaction::{CompactionPolicy, ContextCompactionRequest, ResultStorage, compact};
use trogonai_harness_agent::runtime_deps::{CompactionCommitError, ContextCompactionCommitEffect};
use trogonai_harness_contracts::provider::{ProviderOptions, ProviderRequest, ResponsesOutputLimit};
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};

pub(crate) async fn commit_compaction(
    session: &ActiveSessionState,
    host: &ServerHost,
    summary: CompactedSummaryHistoryTurn,
    prefix: Option<AssistantHistoryTurn>,
    cut: Option<ContextHistoryCut>,
) -> Result<CompactedSummaryHistoryTurn, CompactionCommitError> {
    if summary.summary.trim().is_empty() || prefix.as_ref().is_some_and(|prefix| !prefix.assistant.is_empty()) {
        return Err(CompactionCommitError::new("invalid context compaction"));
    }
    let error = |error: &dyn std::fmt::Display| CompactionCommitError::new(error.to_string());
    // The recorded request carries the history this compaction replaces.
    session.last_turn_request.clear();
    let mut log = session.log.lock().await;
    if session.journal.is_attached() {
        let state = session
            .journal
            .replace_history(summary.clone(), prefix.clone(), cut)
            .await
            .map_err(|e| error(&e))?;
        let HistoryTurn::CompactedSummary(summary) = &state.history()[state.context_history_start()] else {
            return Err(CompactionCommitError::new("missing committed compaction"));
        };
        let summary = summary.clone();
        session
            .runtime
            .borrow_mut()
            .restore_shared_history(
                std::sync::Arc::new(state.history().to_vec()),
                state.context_history_start(),
            )
            .map_err(|e| error(&e))?;
        if let Some(writable) = log.as_mut() {
            if let Err(failure) = writable
                .commit_context_compaction(summary.clone(), prefix, cut, &host.session_host())
                .await
            {
                session.journal.fence().await;
                return Err(error(&failure));
            }
        } else {
            let has_wasm = session.wasm.borrow().is_some();
            if has_wasm
                && let Err(failure) = session
                    .history_turn_committer
                    .commit_context_history(session, host)
                    .await
            {
                session.journal.fence().await;
                return Err(error(&failure));
            }
        }
        session.publish_kernel_snapshot(state.open_turn().map(|open| open.resume_checkpoint()));
        return Ok(summary);
    }
    let mut history = session.runtime.borrow().snapshot_history();
    let context_start = session.runtime.borrow().context_history_start();
    if let Some(prefix) = &prefix {
        history.push(HistoryTurn::Assistant(Box::new(prefix.clone())));
    }
    let raw = trogonai_harness_session::context_history::raw_history_turn_count(&history);
    let summary = CompactedSummaryHistoryTurn::new(summary.summary, raw, history.len() - raw + 1);
    let retained = match cut {
        Some(cut) => trogonai_harness_session::context_history::prepare_compacted_history(
            &history[context_start..],
            summary.clone(),
            cut,
        )
        .map_err(|e| error(&e))?,
        None => vec![HistoryTurn::CompactedSummary(summary.clone())],
    };
    let start = history.len();
    history.extend(retained);
    if let Some(writable) = log.as_mut() {
        writable
            .commit_context_compaction(summary.clone(), prefix, cut, &host.session_host())
            .await
            .map_err(|e| error(&e))?;
        session
            .runtime
            .borrow_mut()
            .restore_shared_history(std::sync::Arc::new(history), start)
            .map_err(|e| error(&e))?;
    } else if session.wasm.borrow().is_some() {
        let previous = session.runtime.borrow().snapshot_history();
        session
            .runtime
            .borrow_mut()
            .restore_shared_history(std::sync::Arc::new(history), start)
            .map_err(|e| error(&e))?;
        if let Err(failure) = session
            .history_turn_committer
            .commit_context_history(session, host)
            .await
        {
            session
                .runtime
                .borrow_mut()
                .restore_shared_history(std::sync::Arc::new(previous), context_start)
                .map_err(|e| error(&e))?;
            session.journal.fence().await;
            return Err(error(&failure));
        }
    } else {
        return Err(CompactionCommitError::new(
            "this session does not support durable compaction",
        ));
    }
    let checkpoint = kept_checkpoint(session, log.as_ref());
    session.publish_kernel_snapshot(checkpoint);
    Ok(summary)
}

impl<Transport> AcpContext<Transport> {
    /// Commits a summary before replacing the runtime's model context.
    pub async fn commit_context_compaction(
        &self,
        summary: CompactedSummaryHistoryTurn,
        mut active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), CompactionCommitError> {
        let handles = self.handles();
        // The commit clears the turn's checkpoint, so what the turn did so far
        // has to say whose it is until the next one.
        if let Some(prefix) = &mut active_prefix {
            self.keep_operations(&mut prefix.user.operations, None);
        }
        let summary = commit_compaction(
            &handles.session,
            &handles.host,
            summary.clone(),
            active_prefix,
            retained_from,
        )
        .await?;
        self.observe(trogonai_harness_output::session_event::SessionEvent::Compaction {
            summary: summary.summary,
            removed_turn_count: summary.removed_turn_count as u64,
            compaction_count: summary.compaction_count as u64,
        });
        Ok(())
    }
}

#[async_trait(?Send)]
impl<Transport> ContextCompactionCommitEffect for SharedTurn<Transport> {
    #[allow(clippy::await_holding_refcell_ref)]
    async fn commit(
        &self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), CompactionCommitError> {
        self.shared()
            .borrow()
            .commit_context_compaction(summary, active_prefix, retained_from)
            .await
    }
}

pub(crate) fn is_compaction_prompt(params: Option<&serde_json::Value>) -> bool {
    params
        .and_then(|params| params["prompt"].as_array())
        .is_some_and(|blocks| blocks.len() == 1 && blocks[0]["type"] == "text" && blocks[0]["text"] == "/compact")
}

pub(crate) async fn compact_prompt<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: crate::prompt_seam::PromptHandles<T>,
) -> crate::prompt_seam::TerminalOutcome {
    match summarize_for(&handles, CompactionTrigger::Requested).await {
        Ok(()) => TerminalOutcome::StopReason(crate::wire::StopReason::EndTurn),
        Err(error) => TerminalOutcome::RpcError(RpcError::new(error_code::INTERNAL_ERROR, error.to_string())),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactionTrigger {
    Requested,
    AfterTurn,
    OpenTurn,
}

/// Summarizes older history while a turn is still open, for a later step or retry.
pub(crate) async fn summarize_open_turn<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: &crate::prompt_seam::PromptHandles<T>,
) -> Result<(), CompactionCommitError> {
    summarize_for(handles, CompactionTrigger::OpenTurn).await
}

/// Summarizes older history after a turn, retaining the strategy's recent token region.
///
/// # Errors
/// Returns why nothing was summarized: too few turns, an interrupted turn
/// not yet resolved, or a summary request or commit that failed.
pub(crate) async fn summarize<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: &crate::prompt_seam::PromptHandles<T>,
) -> Result<(), CompactionCommitError> {
    summarize_for(handles, CompactionTrigger::AfterTurn).await
}

async fn summarize_for<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: &crate::prompt_seam::PromptHandles<T>,
    trigger: CompactionTrigger,
) -> Result<(), CompactionCommitError> {
    let summary = run_compaction(handles, trigger).await?;
    if let Some(observer) = &handles.observation {
        let turn = trogonai_harness_types::TurnId::new(handles.host.tracer.next_turn().get());
        observer.observe(
            &handles.session.session_id,
            turn,
            trogonai_harness_output::session_event::SessionEvent::Compaction {
                summary: summary.summary,
                removed_turn_count: summary.removed_turn_count as u64,
                compaction_count: summary.compaction_count as u64,
            },
        );
    }
    Ok(())
}

async fn run_compaction<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: &crate::prompt_seam::PromptHandles<T>,
    trigger: CompactionTrigger,
) -> Result<CompactedSummaryHistoryTurn, CompactionCommitError> {
    // The compaction replaces the prefix the keep-alive re-sends.
    crate::prompt::cache_keepalive::settle(&handles.session, &handles.host).await;
    let current = || {
        let runtime = handles.session.runtime.borrow();
        runtime.history()[runtime.context_history_start()..].to_vec()
    };
    let mut history = current();
    if trogonai_harness_session::context_history::raw_history_turn_count(&history) < 2 {
        return Err(CompactionCommitError::new("there is no older context to compact"));
    }
    if trigger != CompactionTrigger::OpenTurn
        && handles
            .session
            .journal
            .state()
            .await
            .is_some_and(|state| state.open_turn().is_some())
    {
        return Err(CompactionCommitError::new(
            "an interrupted turn must be resolved before compaction",
        ));
    }
    // Committing a compaction clears the checkpoint of a turn that was cut off.
    // An overflow compact leaves the open turn in place, so it does not give
    // that checkpoint up.
    let kept = if trigger == CompactionTrigger::OpenTurn || handles.session.journal.is_attached() {
        None
    } else {
        kept_checkpoint(&handles.session, handles.session.log.lock().await.as_ref())
    };
    if let Some(kept) = kept {
        give_up_kept_turn(&handles.session, kept, &handles.host)
            .await
            .map_err(|error| CompactionCommitError::new(error.to_string()))?;
        // The recorded request may carry the turn just given up.
        handles.session.last_turn_request.clear();
        history = current();
    }
    // An explicit /compact keeps just the last turn, even for short conversations.
    let keep_recent = match trigger {
        CompactionTrigger::Requested => 0,
        CompactionTrigger::AfterTurn | CompactionTrigger::OpenTurn => handles.cfg.history_strategy.keep_recent_tokens(),
    };
    let Some(cut) = trogonai_harness_session::keep_recent_history_cut(&history, keep_recent) else {
        return Err(CompactionCommitError::new("there is no older context to compact"));
    };
    let Some(retain) = raw_turn_index(&history, cut.turns) else {
        return Err(CompactionCommitError::new("there is no older context to compact"));
    };
    let mut messages = Vec::new();
    trogonai_harness_session::history_messages::append_history_messages(&mut messages, &history[..retain]);
    let cached_prefix = if trigger == CompactionTrigger::OpenTurn {
        // The recorded request can already contain the active task and its tool steps.
        None
    } else {
        let mut last_turn = Vec::new();
        trogonai_harness_session::history_messages::append_history_messages(&mut last_turn, &history[retain..]);
        handles.session.last_turn_request.prefix_for(&last_turn)
    };
    let handoff = request_summary(handles, &messages, SummarySource::History(cached_prefix.as_ref())).await?;
    commit_compaction(
        &handles.session,
        &handles.host,
        CompactedSummaryHistoryTurn::new(handoff, 0, 0),
        None,
        Some(cut),
    )
    .await
}

/// Summarizes only the supplied prefix. The last request can include newer
/// steps that must stay out of the summary and remain in the active turn.
pub(crate) async fn summarize_active_prefix<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: &crate::prompt_seam::PromptHandles<T>,
    messages: &[trogonai_harness_types::Message],
    includes_first_task: bool,
) -> Option<String> {
    if messages.is_empty() || handles.session.cancel_token.is_cancelled() {
        return None;
    }
    request_summary(handles, messages, SummarySource::ActivePrefix { includes_first_task })
        .await
        .ok()
}

#[derive(Clone, Copy)]
enum SummarySource<'a> {
    History(Option<&'a ProviderRequest>),
    ActivePrefix { includes_first_task: bool },
}

fn summary_options<T>(
    handles: &crate::prompt_seam::PromptHandles<T>,
    source: SummarySource<'_>,
) -> (
    ProviderOptions,
    Option<u32>,
    Option<trogonai_harness_agent::runtime_config::SummaryPrompt>,
) {
    let policy = handles.cfg.turn_policy;
    let Some(summary) = policy.responses_summary.filter(|_| configured_responses(handles)) else {
        return (ProviderOptions::default(), Some(2048), None);
    };
    let settings = handles.session.settings();
    let capabilities = handles
        .connection
        .borrow()
        .available_capabilities(settings.provider, &settings.model);
    let mut options = capabilities.provider_options(&settings.effort, false);
    options.responses = policy.responses;
    options.responses.output_limit = ResponsesOutputLimit::Explicit;
    if !summary.share_cache {
        options.responses.session_cache = None;
    }
    options.prompt_cache_key = cache_partition(options.responses.session_cache, handles.session.session_id.as_str());
    let limit = trogonai_harness_agent::request_shape::request_max_output_tokens(&capabilities)
        .map(|budget| summary.ceiling.map_or(budget, |cap| cap.min(budget)).get());
    let prompt = match source {
        SummarySource::History(_) => summary.prompt.copied(),
        SummarySource::ActivePrefix { includes_first_task } => {
            let mut prompt = summary.active_prompt.or(summary.prompt).copied();
            if !includes_first_task && let Some(prompt) = &mut prompt {
                prompt.split = None;
            }
            prompt
        }
    };
    (options, limit, prompt)
}

async fn request_summary<T: trogonai_harness_host::http::HttpTransport + Clone + 'static>(
    handles: &crate::prompt_seam::PromptHandles<T>,
    messages: &[trogonai_harness_types::Message],
    source: SummarySource<'_>,
) -> Result<String, CompactionCommitError> {
    let settings = handles.session.settings().clone();
    let provider = crate::server::stream_provider_for(
        &handles.cfg,
        settings.provider,
        &handles.connection.borrow(),
        &handles.host,
        handles.session.cancel_token.clone(),
        Some(&handles.session.session_id),
    );
    let provider = CompactionProvider {
        inner: handles.session.journal.guard_provider(provider),
        usage: Default::default(),
    };
    // The summary request has its own trace, separate from normal replies.
    let telemetry = handles
        .host
        .telemetry
        .as_ref()
        .map(|sink| crate::prompt::trace_context::session_telemetry(handles, sink).detached());
    let (provider_options, max_output_tokens, summary_prompt) = summary_options(handles, source);
    let compacted = compact(
        &provider,
        messages,
        &mut ResultStorage::Unavailable,
        ContextCompactionRequest {
            summary_prompt: summary_prompt.as_ref(),
            cooperative_pulse: None,
            model: settings.model,
            retry_count: 0,
            cancel: &handles.session.cancel_token,
            accepted_tokens: 2048,
            max_output_tokens,
            deadline: None,
            compactor_input_tokens: Some(24_000),
            provider_options,
            policy: CompactionPolicy::Legacy,
            usage: None,
            trace: TraceContext::default(),
            tracer: &handles.host.tracer,
            clock: handles.host.clock.as_ref(),
            journal: Some(handles.session.diagnostics.as_ref()),
            retained_context: &[],
            observation: None,
            telemetry: telemetry.as_ref(),
            network: Some(handles.session.diagnostics.as_ref()),
            cached_prefix: match source {
                SummarySource::History(prefix) => prefix,
                SummarySource::ActivePrefix { .. } => None,
            },
        },
    )
    .await
    .map_err(|error| CompactionCommitError::new(error.to_string()))?;
    let replies = std::mem::take(&mut *lock_usage(&provider.usage));
    handles
        .session
        .persist_provider_usage(&handles.host, replies)
        .await
        .map_err(|error| CompactionCommitError::new(error.to_string()))?;
    Ok(compacted.handoff)
}

/// The history index of the raw turn `turns` from the start of `history`.
fn raw_turn_index(history: &[HistoryTurn], turns: usize) -> Option<usize> {
    let mut raw = 0usize;
    for (index, turn) in history.iter().enumerate() {
        if matches!(turn, HistoryTurn::CompactedSummary(_)) {
            continue;
        }
        if raw == turns {
            return Some(index);
        }
        raw += 1;
    }
    None
}

/// The last request a session's turn sent, shared with the provider that
/// records it.
#[derive(Clone, Default)]
pub struct LastTurnRequest(std::sync::Arc<std::sync::Mutex<Option<RecordedRequest>>>);

struct RecordedRequest {
    request: ProviderRequest,
    /// When it was sent, on the host's monotonic clock. A prompt cache
    /// entry's lifetime counts from the start of the request that last wrote
    /// or read it.
    sent_at: std::time::Duration,
}

impl LastTurnRequest {
    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means another thread already panicked mid-update"
    )]
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<RecordedRequest>> {
        self.0.lock().expect("last turn request lock")
    }

    pub(crate) fn record(&self, request: ProviderRequest, sent_at: std::time::Duration) {
        *self.lock() = Some(RecordedRequest { request, sent_at });
    }

    pub(crate) fn clear(&self) {
        *self.lock() = None;
    }

    /// When the recorded request was sent.
    pub(crate) fn sent_at(&self) -> Option<std::time::Duration> {
        Some(self.lock().as_ref()?.sent_at)
    }

    /// The recorded request extended with the reply that ended its turn.
    ///
    /// A turn's last request never carries its own final reply, so the reply
    /// is taken from `last_turn`, the last history turn's messages, unless the
    /// request already ends with it.
    pub(crate) fn prefix_for(&self, last_turn: &[trogonai_harness_types::chat::Message]) -> Option<ProviderRequest> {
        let mut request = self.lock().as_ref()?.request.clone();
        let reply = last_turn
            .last()
            .filter(|message| matches!(message, trogonai_harness_types::chat::Message::Assistant { .. }));
        if let Some(reply) = reply
            && request.messages.last() != Some(reply)
        {
            request.messages.push(reply.clone());
        }
        Some(request)
    }
}

/// Takes the costs the compaction's provider calls reported.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
fn lock_usage(
    usage: &std::sync::Mutex<Vec<trogonai_harness_types::ProviderUsage>>,
) -> std::sync::MutexGuard<'_, Vec<trogonai_harness_types::ProviderUsage>> {
    usage.lock().expect("compaction usage lock")
}

struct CompactionProvider {
    inner: std::sync::Arc<dyn trogonai_harness_contracts::provider::StreamProvider>,
    usage: std::sync::Arc<std::sync::Mutex<Vec<trogonai_harness_types::ProviderUsage>>>,
}

#[async_trait]
impl trogonai_harness_contracts::provider::StreamProvider for CompactionProvider {
    async fn models(
        &self,
    ) -> Result<Vec<trogonai_harness_types::ModelId>, trogonai_harness_contracts::provider::ProviderError> {
        self.inner.models().await
    }

    async fn premium_latency_capability(
        &self,
        model: &trogonai_harness_types::ModelId,
        routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<
        trogonai_harness_types::service_tier::PremiumLatencyCapability,
        trogonai_harness_contracts::provider::ProviderError,
    > {
        self.inner.premium_latency_capability(model, routing).await
    }

    async fn stream(
        &self,
        request: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, trogonai_harness_contracts::provider::ProviderError>
    {
        let usage = self.usage.clone();
        let stream = self.inner.stream(request).await?;
        Ok(Box::pin(stream.map(move |event| {
            if let Ok(trogonai_harness_contracts::provider::StreamEvent::Finished(completion)) = &event {
                lock_usage(&usage).push(completion.usage);
            }
            event
        })))
    }
}
