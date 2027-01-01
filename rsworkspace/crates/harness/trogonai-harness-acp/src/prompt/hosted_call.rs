//! Host admission of model and tool calls in a single hosted turn.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The checkpoint payload is assembled from dynamic call state."
    )
)]

mod context;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_agent::model_call_hook::{CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport};
use trogonai_harness_types::{Message, SessionId, ToolCall};

use crate::jsonrpc::RequestId;
use crate::outbound::{OutboundKind, OutboundRequests};
use crate::prompt_seam::PromptHandles;
use crate::server::SharedWriter;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AfterModel<'a> {
    session_id: &'a str,
    step: u64,
    call: u64,
    received_message_ids: Vec<String>,
    ended_on_text: bool,
    tool_call_ids: Vec<&'a str>,
}

pub(super) enum Checkpoint {
    BeforeModel,
    AfterModel,
    BeforeTool,
}

/// Only a complete host response can admit a call. An empty list is an explicit approval.
pub(super) async fn checkpoint(
    outbound: &OutboundRequests,
    writer: &SharedWriter,
    cancelled: &AtomicBool,
    checkpoint: Checkpoint,
    params: Value,
    turn: Option<&crate::hosted::HostedTurn>,
) -> Option<Vec<String>> {
    if cancelled.load(Ordering::SeqCst) {
        return None;
    }
    let method = match checkpoint {
        Checkpoint::AfterModel => "_libtrogonai/after_model_call",
        Checkpoint::BeforeModel => "_libtrogonai/before_model_call",
        Checkpoint::BeforeTool => "_libtrogonai/before_tool_call",
    };
    let kind = OutboundKind::HostedCheckpoint;
    let id = outbound.begin(kind)?;
    let request_id = RequestId::Integer(i64::try_from(id).ok()?);
    if writer.lock().write_request(&request_id, method, &params).is_err() {
        outbound.cancel(id);
        let _ = outbound.await_response(id, kind).await;
        return None;
    }
    let response = outbound.await_response(id, kind).await?;
    if cancelled.load(Ordering::SeqCst) || response.cancelled || response.error_json.is_some() {
        return None;
    }
    let Value::Object(mut result) = response.result_json? else {
        return None;
    };
    if matches!(checkpoint, Checkpoint::BeforeModel)
        && let Some(turn) = turn
    {
        turn.approve_storage(result.remove("responses"))?;
    }
    if result.len() != 1 {
        return None;
    }
    let offered = result.remove("messages")?;
    if let Some(turn) = turn.filter(|turn| turn.record.track) {
        return turn.record.accept(offered);
    }
    let messages: Vec<String> = serde_json::from_value(offered).ok()?;
    messages.iter().all(|text| !text.trim().is_empty()).then_some(messages)
}

pub(super) struct HostedCall {
    outbound: Arc<OutboundRequests>,
    writer: SharedWriter,
    session_id: SessionId,
    cancelled: Arc<AtomicBool>,
    turn: Option<Arc<crate::hosted::HostedTurn>>,
    history: Vec<Message>,
    context: Option<context::ContextFit>,
    batch: Arc<Mutex<Vec<ToolCall>>>,
    corrections: Arc<Mutex<Vec<String>>>,
    // Each request is assembled afresh. Anchor corrections to the reply that followed
    // them so a retry retains their order even if the system overlay changes.
    before_reply: Mutex<BTreeMap<usize, Vec<String>>>,
}

impl HostedCall {
    pub(super) fn new<Transport>(
        handles: &PromptHandles<Transport>,
        history: Vec<Message>,
        batch: Arc<Mutex<Vec<ToolCall>>>,
        corrections: Arc<Mutex<Vec<String>>>,
    ) -> Self {
        Self {
            outbound: Arc::clone(&handles.outbound),
            writer: handles.writer.clone(),
            session_id: handles.session.session_id.clone(),
            cancelled: Arc::clone(&handles.session.cancel_flag),
            turn: handles.connection.borrow().hosted.clone(),
            context: context::ContextFit::new(handles, &history),
            history,
            batch,
            corrections,
            before_reply: Mutex::new(BTreeMap::new()),
        }
    }

    fn refuse(&self) -> CallMessages {
        if let Some(turn) = &self.turn {
            turn.model_call_refused.store(true, Ordering::SeqCst);
        }
        CallMessages::Abort
    }

    fn layout(&self, assembled: &[Message], mut latest: Vec<String>) -> CallMessages {
        let Ok(mut queued) = self.corrections.lock() else {
            return self.refuse();
        };
        let Ok(mut corrections) = self.before_reply.lock() else {
            return self.refuse();
        };
        let (system, conversation) =
            assembled.split_at(assembled.partition_point(|m| matches!(m, Message::System { .. })));
        if self.history.is_empty() && corrections.is_empty() && queued.is_empty() && latest.is_empty() {
            if let Some(turn) = &self.turn
                && turn.record.stage_live(conversation).is_none()
            {
                return self.refuse();
            }
            return CallMessages::Keep;
        }
        let mut messages = Vec::with_capacity(assembled.len() + self.history.len());
        messages.extend_from_slice(system);

        let mut replies = 0;
        for message in conversation {
            if matches!(message, Message::Assistant { .. }) {
                if let Some(earlier) = corrections.get(&replies) {
                    messages.extend(earlier.iter().map(Message::user));
                }
                replies += 1;
            }
            messages.push(message.clone());
        }
        if corrections
            .last_key_value()
            .is_some_and(|(&position, _)| position > replies)
        {
            return self.refuse();
        }
        if !queued.is_empty() || !latest.is_empty() {
            let current = corrections.entry(replies).or_default();
            current.append(&mut queued);
            current.append(&mut latest);
        }
        if let Some(current) = corrections.get(&replies) {
            messages.extend(current.iter().map(Message::user));
        }
        if let Some(turn) = &self.turn
            && turn.record.stage_live(&messages[system.len()..]).is_none()
        {
            return self.refuse();
        }
        let policy = self.turn.as_ref().and_then(|turn| turn.requests.policy.as_deref());
        if let Some(context) = &self.context {
            let Some(fitted) = context.fit(&self.history, &messages, policy) else {
                return self.refuse();
            };
            messages.splice(system.len()..system.len(), fitted);
        } else {
            messages.splice(system.len()..system.len(), self.history.iter().cloned());
        }
        CallMessages::Replace(messages)
    }
}

#[async_trait(?Send)]
impl ModelCallHook for HostedCall {
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        if self.turn.as_ref().is_some_and(|turn| {
            turn.model_call_refused.load(Ordering::SeqCst)
                || turn.requests.failure().is_some()
                || turn.tool_state.as_ref().is_some_and(|state| state.blocked())
        }) {
            return CallMessages::Abort;
        }
        let mut params = serde_json::Map::new();
        params.insert("sessionId".to_owned(), Value::from(self.session_id.as_str()));
        params.insert("step".to_owned(), Value::from(call.step.get()));
        params.insert("call".to_owned(), Value::from(call.call.get()));
        if let Some(parent) = self
            .turn
            .as_ref()
            .and_then(|turn| turn.requests.continuation.checkpoint())
        {
            params.insert("responseCheckpoint".to_owned(), parent);
        }
        let Some(messages) = checkpoint(
            &self.outbound,
            &self.writer,
            &self.cancelled,
            Checkpoint::BeforeModel,
            Value::Object(params),
            self.turn.as_deref(),
        )
        .await
        else {
            return self.refuse();
        };
        let layout = self.layout(assembled, messages);
        if !matches!(layout, CallMessages::Abort)
            && let Some(turn) = &self.turn
            && !turn.requests.admit()
        {
            return self.refuse();
        }
        if !matches!(layout, CallMessages::Abort)
            && call.call.get() == 1
            && call.attempt.get() == 1
            && call.step.get() == 1
            && let Some(context) = &self.context
        {
            context.remember_opening(assembled);
        }
        layout
    }

    async fn rejected(
        &self,
        call: ModelCallIndex,
        error: &trogonai_harness_contracts::ProviderError,
    ) -> Option<String> {
        let context = self.context.as_ref()?;
        let turn = self.turn.as_ref()?;
        if call.call.get() != 1 || call.attempt.get() != 1 || call.step.get() != 1 {
            return None;
        }
        let opening = context.take_opening(&self.history, &turn.requests, error)?;
        // The ledger skips before_call for restored messages. Obtain a separate
        // approval, including any new corrections and Responses grant, here.
        let retry = ModelCallIndex {
            call: call.call.saturating_add(1),
            attempt: call.attempt.saturating_add(1),
            ..call
        };
        let CallMessages::Replace(messages) = self.before_call(retry, &opening).await else {
            return None;
        };
        context.approve(messages)?;
        Some(String::new())
    }

    fn restored_messages(&self, _: &[Message], _: &str) -> Option<Vec<Message>> {
        self.context.as_ref()?.take_approved()
    }

    async fn after_call(&self, report: &ModelCallReport<'_>) -> Option<String> {
        if let Ok(mut batch) = self.batch.lock() {
            batch.clone_from(&report.reply.tool_calls);
        } else {
            self.refuse();
            return None;
        }
        if let Some(turn) = &self.turn {
            if let Some(state) = &turn.tool_state {
                state.begin_batch(&report.reply.tool_calls, &turn.exclusive_tools);
            }
            let Some(omitted_count) = self
                .context
                .as_ref()
                .map_or(Some(0), context::ContextFit::omitted_count)
            else {
                self.refuse();
                return None;
            };
            let Some(received) = turn.record.answered(report, &self.history, omitted_count) else {
                self.refuse();
                return None;
            };
            turn.requests.continuation.accepted();
            if turn.record.track {
                let Ok(params) = serde_json::to_value(AfterModel {
                    session_id: self.session_id.as_str(),
                    step: report.call.step.get(),
                    call: report.call.call.get(),
                    received_message_ids: received,
                    ended_on_text: report.reply.tool_calls.is_empty()
                        && report
                            .reply
                            .content
                            .as_deref()
                            .is_some_and(|text| !text.trim().is_empty()),
                    tool_call_ids: report.reply.tool_calls.iter().map(|call| call.id.as_str()).collect(),
                }) else {
                    self.cancelled.store(true, Ordering::SeqCst);
                    return None;
                };
                let result = checkpoint(
                    &self.outbound,
                    &self.writer,
                    &self.cancelled,
                    Checkpoint::AfterModel,
                    params,
                    Some(turn),
                )
                .await;
                if let (Some(messages), Ok(mut queued)) = (result, self.corrections.lock()) {
                    if !messages.is_empty()
                        && let Some(state) = &turn.tool_state
                    {
                        state.supersede();
                    }
                    queued.extend(messages);
                } else {
                    self.refuse();
                }
            }
        }
        None
    }

    fn completed_messages(&self, messages: &[Message]) {
        if let Some(turn) = &self.turn {
            turn.record.complete_step(messages);
        }
    }
}

#[cfg(test)]
mod tests;
