use serde::{Deserialize, Serialize};

use super::{
    Budget, CallerId, CapabilityId, CorrelationId, EvidenceRef, FencingToken, OfferId, PrivateRecipient, ResultId,
    RoleId, UnixMillis, WorkScope,
};

/// Ordered history of one anycast work stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum WorkEvent {
    Offered(WorkOffered),
    PrivateOffered(WorkPrivateOffered),
    Claimed(WorkClaimed),
    Renewed(WorkRenewed),
    Completed(WorkCompleted),
    Cancelled(WorkCancelled),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkOffered {
    pub scope: WorkScope,
    pub revision: u64,
    pub offer_id: OfferId,
    pub role: RoleId,
    pub correlation: CorrelationId,
    pub evidence: EvidenceRef,
    pub required_capabilities: Vec<CapabilityId>,
    pub budget: Budget,
}

/// Privately bound offer. Distinct event type so older readers reject the payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPrivateOffered {
    pub offered: WorkOffered,
    pub recipient: PrivateRecipient,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkClaimed {
    pub scope: WorkScope,
    pub revision: u64,
    pub fencing_token: FencingToken,
    pub caller: CallerId,
    pub role: RoleId,
    pub capabilities: Vec<CapabilityId>,
    pub budget: Budget,
    pub expires_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRenewed {
    pub scope: WorkScope,
    pub revision: u64,
    pub fencing_token: FencingToken,
    pub caller: CallerId,
    pub expires_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkCompleted {
    pub scope: WorkScope,
    pub revision: u64,
    pub fencing_token: FencingToken,
    pub caller: CallerId,
    pub result_id: ResultId,
    pub correlation: CorrelationId,
    pub evidence: EvidenceRef,
}

/// Host-recorded reason a private pinned assignment closed without success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivateWorkFailure {
    /// Claim fence reached [`super::PRIVATE_WORK_ATTEMPT_LIMIT`] and the lease expired.
    RetriesExhausted,
    /// Private offer or claim could not be delivered to the pinned recipient.
    DeliveryFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkCancelled {
    pub scope: WorkScope,
    pub revision: u64,
    pub fencing_token: Option<FencingToken>,
    pub caller: Option<CallerId>,
    /// Absent for ordinary operator cancellation. Skipped on the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<PrivateWorkFailure>,
}
