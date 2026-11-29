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
mod scripted;
