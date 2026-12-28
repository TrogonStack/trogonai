//! Role-based anycast work and fenced claim decisions.
//!
//! One stream holds the offer and claim history for a single task. The trusted
//! host supplies live role membership, capabilities and capacity; this module
//! never looks them up. Correlation and evidence references travel with the
//! work record and stay separate from Peer message content.

mod cancel;
mod claim;
mod codec;
mod complete;
mod constants;
mod domain;
mod error;
mod events;
mod offer;
mod renew;
mod state;

pub use cancel::CancelWork;
pub use claim::{ClaimWork, ClaimWorkParams};
pub use complete::{CompleteWork, CompleteWorkParams};
pub use constants::{PRIVATE_WORK_ATTEMPT_LIMIT, WORK_HISTORY_LIMIT};
pub use domain::{
    Budget, CallerId, CapabilityId, CorrelationId, EvidenceRef, FencingToken, OfferId, PrivateRecipient, ResultId,
    RoleId, TaskId, UnixMillis, WorkScope, WorkStreamId,
};
pub use error::WorkError;
pub use events::{
    PrivateWorkFailure, WorkCancelled, WorkClaimed, WorkCompleted, WorkEvent, WorkOffered, WorkPrivateOffered,
    WorkRenewed,
};
pub use offer::OfferWork;
pub use renew::RenewWork;
pub use state::{WorkPhase, WorkSnapshot, WorkState};
