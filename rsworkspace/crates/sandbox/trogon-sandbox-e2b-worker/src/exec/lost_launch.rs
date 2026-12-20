use std::collections::BTreeMap;

use trogon_sandbox_contract::LeaseError;

use super::constants::{
    KILL_SCRIPT, LOST_LAUNCH_ATTEMPTS, LOST_LAUNCH_RETRY_INTERVAL, PROCESS_IDENTITY, SETTLE_LOST_LAUNCH_SCRIPT,
};
use super::e2b_exec::E2bExec;
use super::failure::denied;
use crate::LeaseSandbox;
use crate::bounded_retry::bounded_retry;
use crate::snapshots::ProcessIdentity;

/// What the worker knows about the launcher of a launch that failed.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Launcher {
    Ended,
    /// It may still be running, or may not have begun.
    Unconfirmed,
    /// It ended, and the runner it left may have been released or may still be.
    Releasing,
}

impl Launcher {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::Unconfirmed => "unconfirmed",
            Self::Releasing => "releasing",
        }
    }
}

impl E2bExec {
    /// Stops a command whose launch reply was lost, or keeps it from ever starting, and removes its directory.
    /// Returns the identity of a command that could not be proven stopped, or that was released and so left alone.
    pub(super) async fn settle_lost_launch(
        &self,
        sandbox: &LeaseSandbox,
        user: &str,
        dir: &str,
        launcher: Launcher,
    ) -> Result<Option<ProcessIdentity>, LeaseError> {
        let args = [dir, launcher.as_str(), KILL_SCRIPT, PROCESS_IDENTITY].map(str::to_owned);
        let exhausted = LeaseError::Backend {
            message: format!("the launch was not settled in {LOST_LAUNCH_ATTEMPTS} attempts"),
        };
        let identity = bounded_retry(LOST_LAUNCH_ATTEMPTS, exhausted, || async {
            let settled = self
                .script_output(sandbox, user, SETTLE_LOST_LAUNCH_SCRIPT, &args, &BTreeMap::new(), None)
                .await;
            match settled {
                Ok(output) if output.exit_code == 0 => Ok(Some(output.stdout)),
                Err(error) if !error.leaves_outcome_unknown() => Err(denied(&error)),
                Ok(_) | Err(_) => {
                    tokio::time::sleep(LOST_LAUNCH_RETRY_INTERVAL).await;
                    Ok(None)
                }
            }
        })
        .await?;
        if identity.is_empty() {
            return Ok(None);
        }
        ProcessIdentity::parse(&identity)
            .map(Some)
            .map_err(|error| LeaseError::Backend {
                message: format!("the lost launch has no valid identity: {error}"),
            })
    }
}
