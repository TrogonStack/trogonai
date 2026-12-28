//! Host admission of model and tool calls in a single hosted turn.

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

pub(super) enum Checkpoint {
    BeforeModelCall,
    BeforeToolCall,
}

/// Only a complete host response can admit a call. An empty list is an explicit approval.
pub(super) async fn checkpoint(
    outbound: &OutboundRequests,
    writer: &SharedWriter,
    cancelled: &AtomicBool,
    checkpoint: Checkpoint,
    params: Value,
) -> Option<Vec<String>> {
    if cancelled.load(Ordering::SeqCst) {
        return None;
    }
    let method = match checkpoint {
        Checkpoint::BeforeModelCall => "_libtrogonai/before_model_call",
        Checkpoint::BeforeToolCall => "_libtrogonai/before_tool_call",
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
    if result.len() != 1 {
        return None;
    }
    let messages: Vec<String> = serde_json::from_value(result.remove("messages")?).ok()?;
    messages.iter().all(|text| !text.trim().is_empty()).then_some(messages)
}

pub(super) struct HostedCall {
    outbound: Arc<OutboundRequests>,
    writer: SharedWriter,
    session_id: SessionId,
    cancelled: Arc<AtomicBool>,
    requests: Option<Arc<crate::hosted::Requests>>,
    history: Vec<Message>,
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
            requests: handles
                .connection
                .borrow()
                .hosted
                .as_ref()
                .map(|turn| turn.requests.clone()),
            history,
            batch,
            corrections,
            before_reply: Mutex::new(BTreeMap::new()),
        }
    }

    fn interrupt(&self) -> CallMessages {
        self.cancelled.store(true, Ordering::SeqCst);
        CallMessages::Abort
    }

    fn layout(&self, assembled: &[Message], mut latest: Vec<String>) -> CallMessages {
        let Ok(mut queued) = self.corrections.lock() else {
            return self.interrupt();
        };
        let Ok(mut corrections) = self.before_reply.lock() else {
            return self.interrupt();
        };
        if self.history.is_empty() && corrections.is_empty() && queued.is_empty() && latest.is_empty() {
            return CallMessages::Keep;
        }
        let (system, conversation) =
            assembled.split_at(assembled.partition_point(|m| matches!(m, Message::System { .. })));
        let mut messages = Vec::with_capacity(assembled.len() + self.history.len());
        messages.extend_from_slice(system);
        messages.extend_from_slice(&self.history);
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
            return self.interrupt();
        }
        if !queued.is_empty() || !latest.is_empty() {
            let current = corrections.entry(replies).or_default();
            current.append(&mut queued);
            current.append(&mut latest);
        }
        if let Some(current) = corrections.get(&replies) {
            messages.extend(current.iter().map(Message::user));
        }
        CallMessages::Replace(messages)
    }
}

#[async_trait(?Send)]
impl ModelCallHook for HostedCall {
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        if self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.failure().is_some())
        {
            return CallMessages::Abort;
        }
        let mut params = serde_json::Map::new();
        params.insert("sessionId".to_owned(), Value::from(self.session_id.as_str()));
        params.insert("step".to_owned(), Value::from(call.step.get()));
        params.insert("call".to_owned(), Value::from(call.call.get()));
        let Some(messages) = checkpoint(
            &self.outbound,
            &self.writer,
            &self.cancelled,
            Checkpoint::BeforeModelCall,
            Value::Object(params),
        )
        .await
        else {
            return self.interrupt();
        };
        let layout = self.layout(assembled, messages);
        if !matches!(layout, CallMessages::Abort)
            && let Some(requests) = &self.requests
            && !requests.admit()
        {
            return if requests.failure().is_some() {
                CallMessages::Abort
            } else {
                self.interrupt()
            };
        }
        layout
    }

    async fn after_call(&self, report: &ModelCallReport<'_>) -> Option<String> {
        if let Ok(mut batch) = self.batch.lock() {
            batch.clone_from(&report.reply.tool_calls);
        } else {
            self.cancelled.store(true, Ordering::SeqCst);
        }
        None
    }
}

#[cfg(test)]
mod tests;
