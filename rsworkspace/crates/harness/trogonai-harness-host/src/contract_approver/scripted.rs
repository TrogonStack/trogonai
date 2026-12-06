use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_types::contract::TaskContract;

use super::{ApprovalDecision, ContractApprover};

/// An approver that answers from a script and remembers every draft it saw.
#[derive(Debug, Default)]
pub struct ScriptedContractApprover {
    answer: Option<ApprovalDecision>,
    reviewed: Mutex<Vec<TaskContract>>,
}

impl ScriptedContractApprover {
    /// An approver that answers every draft with `answer`, or with nothing.
    #[must_use]
    pub fn answering(answer: Option<ApprovalDecision>) -> Self {
        Self {
            answer,
            reviewed: Mutex::default(),
        }
    }

    /// Every draft reviewed, in order.
    #[must_use]
    pub fn reviewed(&self) -> Vec<TaskContract> {
        self.reviewed
            .lock()
            .expect("scripted contract approver poisoned")
            .clone()
    }
}

#[async_trait(?Send)]
impl ContractApprover for ScriptedContractApprover {
    async fn review(&self, draft: &TaskContract) -> Option<ApprovalDecision> {
        self.reviewed
            .lock()
            .expect("scripted contract approver poisoned")
            .push(draft.clone());
        self.answer.clone()
    }
}
