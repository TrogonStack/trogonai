//! Reciprocal identity check before managed Team enrollment.

#[cfg(test)]
mod tests;

use tokio::sync::oneshot;
use trogon_team_rpc::{HandoffRoute, TrustedPeerRun, TrustedPeerRunError};

/// Each worker checks its verified route against its partner's before
/// installation. Dropping either endpoint releases a waiting partner.
pub(in crate::provider_connection) struct PairGate {
    send: oneshot::Sender<(String, HandoffRoute)>,
    receive: oneshot::Receiver<(String, HandoffRoute)>,
}

impl PairGate {
    #[cfg(any(test, feature = "session-monitor"))]
    pub(in crate::provider_connection) fn channel() -> (Self, Self) {
        let (left, receive_left) = oneshot::channel();
        let (right, receive_right) = oneshot::channel();
        (
            Self {
                send: left,
                receive: receive_right,
            },
            Self {
                send: right,
                receive: receive_left,
            },
        )
    }

    pub(super) async fn confirm(self, project: &str, run: &TrustedPeerRun) -> Result<(), TrustedPeerRunError> {
        let route = run.handoff_route()?;
        self.send
            .send((project.to_owned(), route.clone()))
            .map_err(|_| TrustedPeerRunError::Assignment)?;
        let (other_project, other_route) = self.receive.await.map_err(|_| TrustedPeerRunError::Assignment)?;
        if other_project != project || other_route != route {
            return Err(TrustedPeerRunError::Assignment);
        }
        Ok(())
    }
}
