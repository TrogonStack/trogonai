//! Releasing terminal leases a headless `trogonai-agent ask` turn tracked.
//!
//! `AskContext` does not carry a live terminal client or managed executions yet, so the release is a quiet no-op the same way `trogonai-harness-acp`'s connection does until those seams land.

use async_trait::async_trait;
use trogonai_harness_agent::finalization::{AgentTerminalLeaseReleaser, TurnClosingError};
use trogonai_harness_host::HttpTransport;

use super::run::AskContext;

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> AgentTerminalLeaseReleaser for AskContext<'ctx, T> {
    async fn release_agent_terminal_lease(&self, _session_id: &str) -> Result<(), TurnClosingError> {
        Ok(())
    }
}
