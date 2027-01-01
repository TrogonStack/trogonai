//! A model seeing a correction is distinct from the host delivering an answer to it.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Hosted metadata is assembled dynamically from runtime state."
    )
)]

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_agent::model_call_hook::ModelCallReport;
use trogonai_harness_types::{Message, ProviderReplay, ProviderSelection, ProviderUsage, StepId};

use super::{HostedTurn, history};
use crate::jsonrpc::{self, RpcError, error_code};
use crate::prompt_seam::TerminalOutcome;
use crate::wire::{self, ProtocolVersion, StopReason};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Correction {
    id: String,
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CallUsage {
    step: StepId,
    call: u64,
    attempt: u32,
    elapsed_ms: u128,
    usage: ProviderUsage,
}

#[derive(Default)]
struct Progress {
    seen: HashMap<String, String>,
    pending: Vec<String>,
    received: Vec<String>,
    calls: Vec<Value>,
    transcript: Vec<Message>,
    omitted_history_messages: usize,
}

pub(crate) struct TurnRecord {
    export: bool,
    pub(crate) track: bool,
    usage: bool,
    responses_route: Option<ProviderSelection>,
    progress: Mutex<Progress>,
}

impl TurnRecord {
    pub(super) fn new(export: bool, track: bool, usage: bool, responses_route: Option<ProviderSelection>) -> Self {
        Self {
            export,
            track,
            usage,
            responses_route,
            progress: Mutex::default(),
        }
    }

    pub(crate) fn accept(&self, value: Value) -> Option<Vec<String>> {
        let offered: Vec<Correction> = serde_json::from_value(value).ok()?;
        let mut state = self.progress.lock().ok()?;
        let mut batch = HashMap::new();
        for Correction { id, text } in &offered {
            if id.trim().is_empty()
                || id.len() > 128
                || text.trim().is_empty()
                || state.seen.get(id).is_some_and(|prior| prior != text)
                || batch.insert(id, text).is_some_and(|prior| prior != text)
            {
                return None;
            }
        }
        let mut messages = Vec::new();
        for Correction { id, text } in offered {
            if state.seen.contains_key(&id) {
                continue;
            }
            state.seen.insert(id.clone(), text.clone());
            state.pending.push(id);
            messages.push(text);
        }
        Some(messages)
    }

    pub(crate) fn answered(
        &self,
        report: &ModelCallReport<'_>,
        history: &[Message],
        injected_history_len: usize,
        omitted_history_messages: usize,
    ) -> Option<Vec<String>> {
        if !self.export && !self.usage && !self.track && omitted_history_messages == 0 {
            return Some(Vec::new());
        }
        let mut state = self.progress.lock().ok()?;
        state.omitted_history_messages = omitted_history_messages;
        if self.export {
            let sent_non_system: Vec<&Message> = report
                .sent
                .iter()
                .skip_while(|message| matches!(message, Message::System { .. }))
                .collect();
            // HostedCall::layout inserts fitted history immediately after the system prefix.
            // Export the original history so a fitted summary never replaces the persisted exchanges.
            let live = sent_non_system.get(injected_history_len..)?;
            state.transcript = history.iter().chain(live.iter().copied()).cloned().collect();
            let provider_replay = self
                .responses_route
                .as_ref()
                .zip(report.reply.provider_state_json.as_ref())
                .map(|(source, parts_json)| ProviderReplay {
                    source: source.clone(),
                    parts_json: parts_json.clone(),
                });
            state.transcript.push(Message::Assistant {
                content: report.reply.content.clone(),
                tool_calls: report.reply.tool_calls.clone(),
                provider_replay,
                standalone_response: false,
            });
        }
        let received = std::mem::take(&mut state.pending);
        state.received.extend(received.iter().cloned());
        if self.usage {
            state.calls.push(
                serde_json::to_value(CallUsage {
                    step: report.call.step,
                    call: report.call.call.get(),
                    attempt: report.call.attempt.get(),
                    elapsed_ms: report.elapsed.as_millis(),
                    usage: report.usage,
                })
                .ok()?,
            );
        }
        Some(received)
    }

    pub(crate) fn complete_step(&self, suffix: &[Message]) {
        if !self.export {
            return;
        }
        let Ok(mut state) = self.progress.lock() else { return };
        let Some(Message::Assistant { tool_calls, .. }) = state.transcript.last() else {
            return;
        };
        if tool_calls.is_empty() {
            return;
        }
        let results = suffix
            .iter()
            .rev()
            .take_while(|m| matches!(m, Message::ToolResult { .. }))
            .count();
        state.transcript.extend_from_slice(&suffix[suffix.len() - results..]);
    }
}

impl HostedTurn {
    pub(crate) fn finish(&self, ending: TerminalOutcome) -> TerminalOutcome {
        // The agent can reject an oversized request after admission but before transport.
        self.requests.approved.store(false, Ordering::SeqCst);
        let ending = self
            .tool_state
            .as_ref()
            .and_then(|state| state.error())
            .map_or(ending, TerminalOutcome::RpcError);
        let record = &self.record;
        if !record.export
            && !record.track
            && !record.usage
            && self.tool_state.is_none()
            && self.response_scope.is_none()
            && !self.auto_fit_context
        {
            return ending;
        }
        let Ok(mut state) = record.progress.lock() else {
            return TerminalOutcome::RpcError(RpcError::new(
                error_code::INTERNAL_ERROR,
                "hosted turn state unavailable",
            ));
        };
        let mut meta = Value::Object(Default::default());
        if self.auto_fit_context {
            meta["omittedHistoryMessages"] = Value::from(state.omitted_history_messages);
        }
        if let Some(tools) = &self.tool_state {
            meta["toolBatches"] = tools.batches();
        }
        if record.track {
            meta["receivedMessageIds"] = Value::from(state.received.clone());
            meta["pendingMessageIds"] = Value::from(state.pending.clone());
        }
        if record.usage {
            meta["calls"] = Value::Array(std::mem::take(&mut state.calls));
        }
        if let TerminalOutcome::RpcError(error) = ending {
            return TerminalOutcome::RpcError(error.with_hosted(meta));
        }
        let (reason, usage) = match ending {
            TerminalOutcome::StopReason(reason) => (reason, None),
            TerminalOutcome::StopReasonWithUsage(reason, usage) => (reason, Some(usage)),
            _ => return ending,
        };
        if matches!(reason, StopReason::EndTurn | StopReason::MaxModelTurns)
            && let Some(checkpoint) = self.requests.continuation.checkpoint()
        {
            meta["responseCheckpoint"] = checkpoint;
        }
        if record.export && matches!(reason, StopReason::EndTurn | StopReason::MaxModelTurns) {
            if let Some(result) = self.terminal_result.lock().ok().and_then(|mut v| v.take())
                && matches!(state.transcript.last(), Some(Message::Assistant { .. }))
            {
                state.transcript.push(result);
            }
            match history::encode(&state.transcript, record.responses_route.as_ref()) {
                Ok(history) if !state.transcript.is_empty() => meta["history"] = history,
                _ => {
                    if let Some(fields) = meta.as_object_mut() {
                        fields.remove("responseCheckpoint");
                    }
                    meta["historyUnavailable"] = Value::from("incomplete");
                }
            }
        }
        if self.protocol_version == ProtocolVersion::V2 {
            *self
                .terminal_metadata
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(meta);
            return ending;
        }
        let Some(mut response) = wire::prompt_response(ProtocolVersion::V1, reason, usage) else {
            return ending;
        };
        response["_meta"]["libtrogonai"]["hosted"] = meta;
        bound_response(&mut response);
        TerminalOutcome::Response(response)
    }
}

fn hosted_metadata(response: &mut Value) -> &mut Value {
    if response.get("sessionUpdate").is_some() {
        &mut response["_meta"]["libtrogonai/hosted"]
    } else {
        &mut response["_meta"]["libtrogonai"]["hosted"]
    }
}

// Keep receipt groups whole. A partial list would wrongly imply a missing action never ran.
pub(crate) fn bound_response(response: &mut Value) {
    let fits = |value: &Value| {
        serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() + 1024 <= jsonrpc::FRAME_RESOURCE_BYTE_LIMIT)
    };
    if fits(response) {
        return;
    }
    let meta = hosted_metadata(response);
    if meta.as_object_mut().and_then(|obj| obj.remove("history")).is_some() {
        if let Some(fields) = meta.as_object_mut() {
            fields.remove("responseCheckpoint");
        }
        meta["historyUnavailable"] = Value::from("frame_limit");
    }
    if fits(response) {
        return;
    }
    let meta = hosted_metadata(response);
    meta["metadataUnavailable"] = Value::from("frame_limit");
    for keys in [
        &["calls"][..],
        &["receivedMessageIds", "pendingMessageIds"],
        &["toolBatches"],
    ] {
        if let Some(obj) = hosted_metadata(response).as_object_mut() {
            for key in keys {
                obj.remove(*key);
            }
        }
        if fits(response) {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
