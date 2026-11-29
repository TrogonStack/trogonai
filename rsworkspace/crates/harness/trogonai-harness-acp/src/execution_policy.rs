//! Default bounded, connection-local execution admission.

use std::cell::RefCell;
use std::collections::VecDeque;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    ExecutionAdmission, ExecutionPolicy, ExecutionPolicyDisposition, ExecutionPolicyError, ExecutionTerminal,
    OperationId,
};
use trogonai_harness_types::ContentHash;

mod constants;
use constants::MAX_RETAINED_OPERATIONS;

#[derive(Clone, Debug)]
struct Entry {
    id: OperationId,
    fingerprint: ContentHash,
    claimed: bool,
    terminal: Option<ExecutionTerminal>,
}

#[derive(Debug, Default)]
/// In-memory policy used when a host did not supply durable admission.
pub struct MemoryExecutionPolicy {
    entries: RefCell<VecDeque<Entry>>,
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
