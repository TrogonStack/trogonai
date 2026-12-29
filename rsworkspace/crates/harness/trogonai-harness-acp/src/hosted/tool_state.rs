//! Hosted call receipts in provider order. Arguments and results never enter a receipt.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Tool receipts are dynamic state exported for reconciliation."
    )
)]

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_contracts::{HostToolConcurrency, ToolConcurrencyCapacity};
use trogonai_harness_tooling::host_tool_runtime::HostToolDefinition;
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
    // A terminal snapshot cannot promise a reply for a callback still waiting.
    #[serde(rename = "unknown")]
    InFlight,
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
    reads: HashMap<ToolName, ToolConcurrencyCapacity>,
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

    fn pending(&self) -> Option<&Receipt> {
        self.batches
            .last()?
            .iter()
            .find(|entry| matches!(entry.outcome, Outcome::Unknown | Outcome::InFlight))
    }

    fn admits(&self, name: &ToolName, id: Option<&ToolCallId>) -> bool {
        let Some(batch) = self.batches.last() else { return true };
        let mut capacity = self.reads.get(name).copied().unwrap_or(ToolConcurrencyCapacity::SERIAL);
        let mut active = 0;
        let mut group = 0;
        let mut selected_group = None;
        for entry in batch {
            if entry.outcome == Outcome::Unknown {
                return false;
            }
            let read = self.reads.get(&entry.name);
            if read.is_none() {
                group += 1;
            }
            if entry.outcome == Outcome::InFlight {
                active += 1;
                capacity = capacity.min(read.copied().unwrap_or(ToolConcurrencyCapacity::SERIAL));
            }
            if (entry.outcome == Outcome::InFlight || id == Some(&entry.tool_call_id))
                && *selected_group.get_or_insert(group) != group
            {
                return false;
            }
        }
        active < capacity.get()
    }
}

#[derive(Default)]
pub(crate) struct ToolState(Mutex<Ledger>);

impl ToolState {
    pub(crate) fn new(tools: &[HostToolDefinition]) -> Self {
        let reads = tools
            .iter()
            .filter_map(|tool| match tool.execution_policy.concurrency() {
                HostToolConcurrency::BoundedRead(capacity) => Some((tool.spec.name.clone(), capacity)),
                HostToolConcurrency::Serial => None,
            })
            .collect();
        Self(Mutex::new(Ledger {
            reads,
            ..Ledger::default()
        }))
    }

    pub(crate) fn restricted(&self, name: &ToolName) -> bool {
        !self.0.lock().is_ok_and(|ledger| ledger.admits(name, None))
    }

    pub(crate) fn begin_batch(&self, calls: &[ToolCall], exclusive: &HashSet<ToolName>) {
        let Ok(mut ledger) = self.0.lock() else { return };
        if calls.is_empty() || ledger.pending().is_some() {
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
        !self.0.lock().is_ok_and(|ledger| ledger.pending().is_none())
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

    pub(crate) fn dispatch<'a>(&'a self, id: &'a ToolCallId, name: &ToolName) -> Option<Dispatch<'a>> {
        let mut ledger = self.0.lock().ok()?;
        if !ledger.admits(name, Some(id)) {
            return None;
        }
        let entry = ledger.current(id)?;
        if entry.name != *name || entry.outcome != Outcome::NotDispatched {
            return None;
        }
        entry.outcome = Outcome::InFlight;
        Some(Dispatch {
            state: self,
            id,
            outcome: Outcome::Unknown,
        })
    }

    pub(crate) fn batches(&self) -> Value {
        let ledger = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ledger.batches()
    }

    pub(crate) fn error(&self) -> Option<RpcError> {
        let ledger = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = ledger.pending()?;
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

// Dropping a callback during the write or wait leaves its own receipt unknown.
pub(crate) struct Dispatch<'a> {
    state: &'a ToolState,
    id: &'a ToolCallId,
    outcome: Outcome,
}

impl Dispatch<'_> {
    pub(crate) fn settle(mut self, failed: bool, terminal: bool) {
        self.outcome = if failed {
            Outcome::Failed
        } else if terminal {
            Outcome::Terminal
        } else {
            Outcome::Succeeded
        };
    }
}

impl Drop for Dispatch<'_> {
    fn drop(&mut self) {
        let mut ledger = self.state.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = ledger.current(self.id) {
            entry.outcome = self.outcome;
        }
    }
}

#[cfg(test)]
mod tests;
