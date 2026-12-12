use serde::{Deserialize, Serialize};

/// The NATS header a grant request carries its workload credential in.
///
/// Today the value is a JWT-SVID minted for this request, whose only audience is the broker's SPIFFE ID
/// (ADR#0098 allows a JWT-SVID across a layer-7 hop such as NATS). The name does not say JWT-SVID on purpose: a
/// WIMSE WIT-SVID with a Workload Proof Token bound to the message can replace the bearer token here without a new
/// header once those drafts settle.
pub const WORKLOAD_IDENTITY_HEADER: &str = "Trogon-Workload-Identity";

/// An agent's request for a Workload Authorization Grant to reach `resource`.
///
/// The agent is not a field: the broker reads it from the subject the request arrived on, which NATS permissions pin
/// to the caller, and the [`WORKLOAD_IDENTITY_HEADER`] must attest that same agent. A payload that names anything else
/// is refused, so a caller cannot ask for another agent's grant.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadGrantRequest {
    /// The protected resource the agent wants to reach, as an administrator bound it.
    pub resource: String,
    /// The authorization server the agent discovered for `resource`. It must be the server pinned for that resource;
    /// the grant's audience is always the pinned one.
    pub audience: String,
}
