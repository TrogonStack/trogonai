//! Hosted call receipts in provider order. Arguments and results never enter a receipt.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Tool receipts are dynamic state exported for reconciliation."
    )
)]

use std::collections::HashSet;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use crate::jsonrpc::{ErrorData, RpcError, error_code};

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    SkippedExclusive,
    NotDispatched,
    Denied,
    Superseded,
    Succeeded,
    Failed,
    Terminal,
    Unknown,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    tool_call_id: ToolCallId,
    name: ToolName,
    outcome: Outcome,
}

#[derive(Default)]
struct Ledger {
    seen: HashSet<ToolCallId>,
    batches: Vec<Vec<Receipt>>,
}

impl Ledger {
    fn batches(&self) -> Value {
        serde_json::to_value(&self.batches).unwrap_or_default()
    }

    fn current(&mut self, id: &ToolCallId) -> Option<&mut Receipt> {
        self.batches
            .last_mut()?
            .iter_mut()
            .find(|entry| entry.tool_call_id == *id)
    }

    fn unknown(&self) -> Option<&Receipt> {
        self.batches
            .last()?
            .iter()
            .find(|entry| entry.outcome == Outcome::Unknown)
    }
}

#[derive(Default)]
pub(crate) struct ToolState(Mutex<Ledger>);

impl ToolState {
    pub(crate) fn begin_batch(&self, calls: &[ToolCall], exclusive: &HashSet<ToolName>) {
        let Ok(mut ledger) = self.0.lock() else { return };
        if calls.is_empty() || ledger.unknown().is_some() {
            return;
        }
        let mut batch = Vec::with_capacity(calls.len());
        let mut repeated = HashSet::new();
        for call in calls {
            if !ledger.seen.insert(call.id.clone()) {
                repeated.insert(&call.id);
            }
            batch.push(Receipt {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                outcome: if call.id.as_str().len() > trogonai_harness_types::MAX_CONVERSATION_IDENTITY_BYTES {
                    Outcome::Denied
                } else if calls.len() > 1 && exclusive.contains(&call.name) {
                    Outcome::SkippedExclusive
                } else {
                    Outcome::NotDispatched
                },
            });
        }
        for entry in &mut batch {
            if repeated.contains(&entry.tool_call_id) {
                entry.outcome = Outcome::Denied;
            }
        }
        ledger.batches.push(batch);
    }

    pub(crate) fn blocked(&self) -> bool {
        !self.0.lock().is_ok_and(|ledger| ledger.unknown().is_none())
    }

    pub(crate) fn eligible(&self, id: &ToolCallId) -> bool {
        self.0.lock().is_ok_and(|mut ledger| {
            ledger
                .current(id)
                .is_some_and(|entry| entry.outcome == Outcome::NotDispatched)
        })
    }

    pub(crate) fn deny(&self, id: &ToolCallId) {
        if let Ok(mut ledger) = self.0.lock()
            && let Some(entry) = ledger.current(id)
            && entry.outcome == Outcome::NotDispatched
        {
            entry.outcome = Outcome::Denied;
        }
    }

    pub(crate) fn supersede(&self) {
        if let Ok(mut ledger) = self.0.lock()
            && let Some(batch) = ledger.batches.last_mut()
        {
            for entry in batch {
                if entry.outcome == Outcome::NotDispatched {
                    entry.outcome = Outcome::Superseded;
                }
            }
        }
    }

    // A dropped future may never return from the write or the wait. Only a validated response can clear uncertainty.
    pub(crate) fn dispatch(&self, id: &ToolCallId, name: &str) -> bool {
        let Ok(mut ledger) = self.0.lock() else { return false };
        if ledger.unknown().is_some() {
            return false;
        }
        let Some(entry) = ledger.current(id) else { return false };
        if entry.name.as_str() != name || entry.outcome != Outcome::NotDispatched {
            return false;
        }
        entry.outcome = Outcome::Unknown;
        true
    }

    pub(crate) fn settle(&self, id: &ToolCallId, failed: bool, terminal: bool) -> bool {
        let Ok(mut ledger) = self.0.lock() else { return false };
        let Some(entry) = ledger.current(id) else { return false };
        if entry.outcome != Outcome::Unknown {
            return false;
        }
        entry.outcome = if failed {
            Outcome::Failed
        } else if terminal {
            Outcome::Terminal
        } else {
            Outcome::Succeeded
        };
        true
    }

    pub(crate) fn batches(&self) -> Value {
        let ledger = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ledger.batches()
    }

    pub(crate) fn error(&self) -> Option<RpcError> {
        let ledger = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = ledger.unknown()?;
        let error = RpcError {
            code: error_code::INTERNAL_ERROR,
            message: "The host must reconcile the tool call before retrying.".into(),
            data: Some(ErrorData::ToolOutcomeUnknown {
                tool_call_id: pending.tool_call_id.as_str().to_owned(),
                batches: ledger.batches(),
            }),
        };
        Some(error.with_hosted(Value::Object(Default::default())))
    }
}

#[cfg(test)]
mod tests;
