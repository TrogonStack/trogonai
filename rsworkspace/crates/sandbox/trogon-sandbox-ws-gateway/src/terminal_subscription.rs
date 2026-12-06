use tokio::sync::oneshot;

use crate::TerminalDrainError;
use crate::terminal_subscription_state::TerminalSubscriptionState;

pub struct TerminalSubscription {
    state: TerminalSubscriptionState,
}

impl TerminalSubscription {
    pub fn new(exit_forwarded: oneshot::Receiver<()>) -> Self {
        Self {
            state: TerminalSubscriptionState::Waiting(exit_forwarded),
        }
    }

    pub async fn wait_for_exit(&mut self) -> Result<(), TerminalDrainError> {
        match &mut self.state {
            TerminalSubscriptionState::ExitForwarded => return Ok(()),
            TerminalSubscriptionState::ForwarderStopped => return Err(TerminalDrainError::ForwarderStopped),
            TerminalSubscriptionState::Waiting(receiver) => {
                self.state = if receiver.await.is_ok() {
                    TerminalSubscriptionState::ExitForwarded
                } else {
                    TerminalSubscriptionState::ForwarderStopped
                };
            }
        }
        match self.state {
            TerminalSubscriptionState::ExitForwarded => Ok(()),
            _ => Err(TerminalDrainError::ForwarderStopped),
        }
    }
}

#[cfg(test)]
mod tests;
