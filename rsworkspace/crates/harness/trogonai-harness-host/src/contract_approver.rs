//! Deciding whether a contract the model proposed may hold the run.
//!
//! The model may draft its own definition of done, but it may never approve it:
//! a draft becomes the contract only when something other than the model says
//! so, a person or a policy. A host offers that as a capability; one that cannot
//! answer leaves the draft inert.

use async_trait::async_trait;
use trogonai_harness_types::contract::TaskContract;

/// What an approver decided about a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// The draft may hold the run.
    Approve,
    /// The draft may not, for this reason.
    Deny {
        /// Why, in words the model can act on.
        reason: String,
    },
}

/// Something that approves or refuses a contract the model proposed.
///
/// Answering `None` means the approver could not decide: nobody to ask, a
/// policy that trapped or ran out of time, a request that was cancelled. A
/// caller treats that as a refusal, the same as an approval request nobody
/// answered.
#[async_trait(?Send)]
pub trait ContractApprover: Send + Sync {
    /// Reviews `draft`.
    async fn review(&self, draft: &TaskContract) -> Option<ApprovalDecision>;
}

#[cfg(feature = "memory")]
pub use scripted::ScriptedContractApprover;

#[cfg(feature = "memory")]
mod scripted {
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
}
