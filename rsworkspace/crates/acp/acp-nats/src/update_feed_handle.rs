//! The bridge's view of a running stored-notification feed (see
//! `client::update_feed`): how far it has delivered, so a turn's answer can
//! wait for the turn's last updates.

use std::sync::Arc;

use futures::future::BoxFuture;
use tokio::sync::watch;
use tracing::warn;

use crate::constants::UPDATE_CATCH_UP_TIMEOUT;
use crate::session_id::AcpSessionId;

pub(crate) type LastStored = Arc<dyn Fn(AcpSessionId) -> BoxFuture<'static, Option<u64>> + Send + Sync>;

/// What a running feed lets the bridge ask: how far it has delivered, and
/// where the stream's last update for a session is.
#[derive(Clone)]
pub(crate) struct UpdateFeedHandle {
    delivered: watch::Receiver<u64>,
    last_stored: LastStored,
}

impl UpdateFeedHandle {
    pub(crate) fn new(delivered: watch::Receiver<u64>, last_stored: LastStored) -> Self {
        Self { delivered, last_stored }
    }

    /// The stream sequence of the last notification the feed delivered.
    #[cfg(test)]
    pub(crate) fn delivered(&self) -> u64 {
        *self.delivered.borrow()
    }

    /// Waits until the feed has delivered every notification the stream held
    /// for `session_id` when this was called, or [`UPDATE_CATCH_UP_TIMEOUT`].
    ///
    /// The agent stores a turn's updates before it answers the turn, and the
    /// answer reaches the bridge on another stream, so without this a client
    /// could see the turn end before its last chunks and put them in the next.
    pub(crate) async fn caught_up(&self, session_id: &AcpSessionId) {
        let Some(target) = (self.last_stored)(session_id.clone()).await else {
            return;
        };
        let mut delivered = self.delivered.clone();
        let wait = delivered.wait_for(|seen| *seen >= target);
        if tokio::time::timeout(UPDATE_CATCH_UP_TIMEOUT, wait).await.is_err() {
            warn!(
                session_id = %session_id,
                target,
                delivered = *self.delivered.borrow(),
                "Answering before every update of the session reached the client"
            );
        }
    }
}
