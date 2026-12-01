//! Releasing terminal leases a turn tracked.

use async_trait::async_trait;
use trogonai_harness_agent::finalization::{AgentTerminalLeaseReleaser, TurnClosingError};

use crate::prompt::handle_prompt::SharedTurn;

#[async_trait(?Send)]
impl<Transport> AgentTerminalLeaseReleaser for SharedTurn<Transport> {
    async fn release_agent_terminal_lease(&self, _session_id: &str) -> Result<(), TurnClosingError> {
        Ok(())
    }
}
