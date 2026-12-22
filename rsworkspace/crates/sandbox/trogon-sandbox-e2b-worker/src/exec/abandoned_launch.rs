use std::collections::BTreeMap;

use trogon_sandbox_contract::{ExecutionId, LeaseError};
use trogon_sandbox_protocol::MAX_CUSTODY_ATTEMPTS;

use super::command_phase::CommandPhase;
use super::constants::{ABANDONED_PREPARING_USER, SETTLE_ABANDONED_PREPARING_SCRIPT};
use super::e2b_exec::E2bExec;
use super::execution::Execution;
use super::failure::custody_unavailable;
use super::stored_command::StoredCommand;
use crate::LeaseSandbox;

/// What proving and ending an unbound `Preparing` record found.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum AbandonedPreparing {
    /// The guest proved the launch left nothing and was fenced; the record ended in this phase.
    Settled(CommandPhase),
    /// A launcher, runner or directory of the launch remains, or the record moved on.
    Unproven,
}

impl E2bExec {
    /// Proves the execution directory of an unbound `Preparing` launch is free and no launcher or runner process
    /// still names it, fencing any later launcher with an empty marker at the directory path.
    async fn prove_abandoned_preparing_empty(&self, sandbox: &LeaseSandbox, execution_id: &ExecutionId) -> bool {
        let dir = Execution::directory(execution_id);
        self.script_output(
            sandbox,
            ABANDONED_PREPARING_USER,
            SETTLE_ABANDONED_PREPARING_SCRIPT,
            &[dir],
            &BTreeMap::new(),
            None,
        )
        .await
        .is_ok_and(|output| output.exit_code == 0)
    }

    /// Ends an unbound `Preparing` record after proving its guest is empty and fenced. A cancellation that reached
    /// the record first still settles it as canceled; only a cancellation may turn a record it reached after a failed
    /// settlement into canceled.
    pub(super) async fn settle_abandoned_preparing(
        &self,
        sandbox: &LeaseSandbox,
        mut stored: StoredCommand,
        cancellation: bool,
    ) -> Result<AbandonedPreparing, LeaseError> {
        let Some(execution_id) = stored.record.execution_id.clone() else {
            return Ok(AbandonedPreparing::Unproven);
        };
        if !self.prove_abandoned_preparing_empty(sandbox, &execution_id).await {
            return Ok(AbandonedPreparing::Unproven);
        }
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            if stored.record.phase == CommandPhase::Canceled {
                return Ok(AbandonedPreparing::Settled(CommandPhase::Canceled));
            }
            if stored.record.phase == CommandPhase::Failed && !cancellation {
                return Ok(AbandonedPreparing::Settled(CommandPhase::Failed));
            }
            if !matches!(stored.record.phase, CommandPhase::Preparing | CommandPhase::Failed) {
                return Ok(AbandonedPreparing::Unproven);
            }
            if stored.record.phase == CommandPhase::Preparing
                && stored.record.execution_id.as_ref() != Some(&execution_id)
            {
                return Ok(AbandonedPreparing::Unproven);
            }
            let mut ended = stored.record.clone();
            ended.execution = None;
            if cancellation || ended.cancel_requested {
                ended.cancel_requested = true;
                ended.phase = CommandPhase::Canceled;
            } else {
                ended.phase = CommandPhase::Failed;
            }
            match self.command_custody.replace(&stored, ended).await {
                Ok(Some(next)) => return Ok(AbandonedPreparing::Settled(next.record.phase)),
                Ok(None) => {}
                Err(_) => return Err(custody_unavailable()),
            }
            stored = match self
                .command_custody
                .load(&stored.record.owner, &stored.record.launch_key)
                .await
            {
                Ok(Some(next)) => next,
                _ => return Err(custody_unavailable()),
            };
        }
        Err(custody_unavailable())
    }
}
