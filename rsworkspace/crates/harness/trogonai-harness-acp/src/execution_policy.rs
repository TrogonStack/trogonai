//! Default bounded, connection-local execution admission.

use std::cell::RefCell;
use std::collections::VecDeque;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    ExecutionAdmission, ExecutionPolicy, ExecutionPolicyDisposition, ExecutionPolicyError, ExecutionTerminal,
    OperationId,
};
use trogonai_harness_types::{ContentHash, TurnOperation};

use crate::jsonrpc::{ErrorData, RpcError, error_code};

mod constants;
pub(crate) use constants::MAX_RETAINED_OPERATIONS;

// Older sessions store bare successes. An absent answer still means the turn was interrupted.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredFailure {
    code: i64,
    message: String,
    data: Option<Value>,
}

pub(crate) fn store_answer(answer: Result<Value, RpcError>) -> Value {
    match answer {
        Ok(result) => result,
        Err(error) => {
            let mut envelope = Value::Null;
            envelope["error"] = serde_json::to_value(StoredFailure {
                code: error.code,
                message: error.message,
                data: error.data.as_ref().map(ErrorData::to_value),
            })
            .unwrap_or_default();
            envelope
        }
    }
}

pub(crate) fn restore_answer(mut answer: Value) -> ExecutionTerminal {
    let Some(error) = answer
        .as_object_mut()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.remove("error"))
    else {
        return ExecutionTerminal::Result(answer);
    };
    match serde_json::from_value(error) {
        Ok(StoredFailure { code, message, data }) => ExecutionTerminal::Error { code, message, data },
        Err(_) => ExecutionTerminal::Error {
            code: error_code::INTERNAL_ERROR,
            message: "Invalid stored prompt error".to_owned(),
            data: None,
        },
    }
}

#[derive(Clone, Debug)]
struct Entry {
    id: OperationId,
    fingerprint: ContentHash,
    claimed: bool,
    terminal: Option<ExecutionTerminal>,
}

#[derive(Debug, Default)]
/// In-memory policy used when a host did not supply durable admission. What
/// it admitted outlives the process only through the turns a session stores.
pub struct MemoryExecutionPolicy {
    entries: RefCell<VecDeque<Entry>>,
}

impl MemoryExecutionPolicy {
    /// A policy that knows the operations a stored session kept, oldest
    /// first. One with no answer was cut off, and a retry resumes it.
    #[must_use]
    pub(crate) fn remembering(operations: Vec<TurnOperation>) -> Self {
        let policy = Self::default();
        let mut entries = policy.entries.borrow_mut();
        for operation in operations {
            entries.retain(|entry| entry.id != operation.id);
            if entries.len() == MAX_RETAINED_OPERATIONS {
                entries.pop_front();
            }
            entries.push_back(Entry {
                id: operation.id,
                fingerprint: operation.fingerprint,
                claimed: false,
                terminal: operation.answer.map(restore_answer),
            });
        }
        drop(entries);
        policy
    }

    /// Whether [`ExecutionPolicy::admit`] would let `operation_id` start a
    /// turn now, without claiming it. `false` means admit answers the retry
    /// (finished, running, or bound to other input), so nothing needs
    /// preparing for a turn.
    ///
    /// The answer holds only until the next await: call admit right after a
    /// `false` with nothing awaited between. Admit never awaits and a session's
    /// connection is single-threaded, so then nothing can change the entry in
    /// between. A `true` promises nothing: the operation may be bound before
    /// admit runs, and admit stays the one that decides.
    #[must_use]
    pub(crate) fn would_run(&self, operation_id: &OperationId, fingerprint: ContentHash) -> bool {
        self.entries
            .borrow()
            .iter()
            .find(|entry| entry.id == *operation_id)
            .is_none_or(|entry| entry.fingerprint == fingerprint && entry.terminal.is_none() && !entry.claimed)
    }
}

#[async_trait(?Send)]
impl ExecutionPolicy for MemoryExecutionPolicy {
    async fn admit(
        &self,
        operation_id: &OperationId,
        fingerprint: ContentHash,
    ) -> Result<ExecutionAdmission, ExecutionPolicyError> {
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == *operation_id) {
            if entry.fingerprint != fingerprint {
                return Ok(ExecutionAdmission::Conflict);
            }
            if let Some(terminal) = &entry.terminal {
                return Ok(ExecutionAdmission::Terminal(terminal.clone()));
            }
            if entry.claimed {
                return Ok(ExecutionAdmission::Active);
            }
            entry.claimed = true;
            return Ok(ExecutionAdmission::Resume);
        }
        if entries.len() == MAX_RETAINED_OPERATIONS {
            let Some(index) = entries
                .iter()
                .position(|entry| !entry.claimed && entry.terminal.is_some())
            else {
                return Err(ExecutionPolicyError {
                    message: "execution admission capacity is exhausted".to_owned(),
                    disposition: ExecutionPolicyDisposition::Retry,
                });
            };
            entries.remove(index);
        }
        entries.push_back(Entry {
            id: operation_id.clone(),
            fingerprint,
            claimed: true,
            terminal: None,
        });
        Ok(ExecutionAdmission::Execute)
    }

    async fn complete(
        &self,
        operation_id: &OperationId,
        fingerprint: ContentHash,
        terminal: ExecutionTerminal,
    ) -> Result<(), ExecutionPolicyError> {
        let mut entries = self.entries.borrow_mut();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == *operation_id) else {
            return Err(ExecutionPolicyError {
                message: "execution completed without admission".to_owned(),
                disposition: ExecutionPolicyDisposition::Fatal,
            });
        };
        if entry.fingerprint != fingerprint {
            return Err(ExecutionPolicyError {
                message: "execution fingerprint changed after admission".to_owned(),
                disposition: ExecutionPolicyDisposition::Fatal,
            });
        }
        entry.terminal = Some(terminal);
        entry.claimed = false;
        Ok(())
    }

    async fn release(&self, operation_id: &OperationId) {
        if let Some(entry) = self
            .entries
            .borrow_mut()
            .iter_mut()
            .find(|entry| entry.id == *operation_id)
        {
            entry.claimed = false;
        }
    }
}

#[cfg(test)]
mod tests;
