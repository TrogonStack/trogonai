use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::time::timeout;
use trogon_sandbox_contract::{HoldId, HoldTicket, RequestDecideResponse};

use super::HeldRequests;

/// A reserved hold. Dropping it gives the reservation back, so a request
/// that ends for any reason leaves nothing waiting.
#[derive(Debug)]
pub(crate) struct Hold {
    held: Arc<HeldRequests>,
    id: HoldId,
    settled: Option<oneshot::Receiver<RequestDecideResponse>>,
}

impl Hold {
    pub(super) fn new(held: Arc<HeldRequests>, id: HoldId, settled: oneshot::Receiver<RequestDecideResponse>) -> Self {
        Self {
            held,
            id,
            settled: Some(settled),
        }
    }

    /// What the decider is told so it can answer `hold`.
    pub(crate) fn ticket(&self) -> HoldTicket {
        HoldTicket {
            id: self.id.clone(),
            expires_in_ms: u64::try_from(self.held.limits.timeout().as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// Counts the body bytes the held request keeps in memory, unless every
    /// hold together would keep more than the limit.
    pub(crate) fn keep_bytes(&self, bytes: usize) -> bool {
        self.held.keep_bytes(&self.id, bytes)
    }

    /// The verdict the decider sent, or `None` when none came before the
    /// ticket expired.
    pub(crate) async fn verdict(mut self) -> Option<RequestDecideResponse> {
        let settled = self.settled.take()?;
        timeout(self.held.limits.timeout(), settled).await.ok()?.ok()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.held.forget(&self.id);
    }
}
