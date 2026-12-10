use crate::client_handshake::unavailable;
use agent_client_protocol::Error;
use std::sync::Arc;
use tokio::sync::watch;

/// The kill switch of ADR 0070/0071: while a hold is placed, the host runs no
/// agent work.
///
/// Every request is refused before it reaches the agent, with an error naming
/// the hold, and a refused COMMANDS message is acked, so it is not redelivered
/// to this host or any other (see [`acp_nats_agent::ClientGate`]). Placing a
/// hold also cancels every turn already running (see
/// [`crate::initialized_agent::InitializedAgent`]). Lifting it lets the next
/// request through; nothing restarts.
///
/// The hold's text is its reason, shown to the client in every refusal.
#[derive(Debug, Clone)]
pub struct Hold(watch::Receiver<Option<Arc<str>>>);

/// Places and lifts the [`Hold`] it was made with.
pub type HoldSwitch = watch::Sender<Option<Arc<str>>>;

impl Hold {
    /// A hold and the switch that places and lifts it; it starts lifted.
    pub fn new() -> (HoldSwitch, Self) {
        let (switch, hold) = watch::channel(None);
        (switch, Self(hold))
    }

    /// Refuses with an error naming the hold, while one is placed.
    pub fn check(&self) -> Result<(), Error> {
        match self.0.borrow().as_deref() {
            Some(reason) => Err(held(reason)),
            None => Ok(()),
        }
    }

    /// Resolves with the hold's error once one is placed (at once if one
    /// already is); never, once the switch is gone with none placed.
    pub async fn placed(&self) -> Error {
        let mut hold = self.0.clone();
        if let Ok(placed) = hold.wait_for(Option::is_some).await
            && let Some(reason) = placed.as_deref()
        {
            return held(reason);
        }
        std::future::pending().await
    }
}

/// A host that is never held.
impl Default for Hold {
    fn default() -> Self {
        Self::new().1
    }
}

fn held(reason: &str) -> Error {
    unavailable(format!(
        "this acp-host is on hold ({reason}): it runs no agent work until the hold is lifted"
    ))
}

/// What a hold KV entry places: its value as the reason, or nothing for a
/// deleted, purged or blank entry.
pub fn reason_in(value: &[u8], removed: bool) -> Option<Arc<str>> {
    let reason = String::from_utf8_lossy(value);
    let reason = reason.trim();
    (!removed && !reason.is_empty()).then(|| reason.into())
}

#[cfg(test)]
mod tests;
