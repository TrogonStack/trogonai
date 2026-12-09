use serde::{Deserialize, Serialize};

use crate::HoldId;

/// Offered with a [`RequestDecideRequest`](crate::RequestDecideRequest) when the proxy can hold the request.
///
/// The decider may then answer [`RequestDecideResponse::Hold`](crate::RequestDecideResponse::Hold) and send its
/// verdict later, within `expires_in_ms`, on the lease's held-verdict subject for `id`. A request still held when the
/// ticket expires is refused. Without a ticket a `hold` answer is a malformed verdict.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct HoldTicket {
    pub id: HoldId,
    pub expires_in_ms: u64,
}
