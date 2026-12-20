use trogon_sandbox_contract::{CommandDeadline, CommandExecution, ExecutionId, LeaseError, RunCommandRequest};
use trogon_sandbox_protocol::{effective_max_output_bytes, resolve_exec_cwd};

use super::constants::{DEFAULT_USER, LAUNCH_SCRIPT, WATCHDOG_SCRIPT};
use super::deadline::Deadline;
use super::e2b_exec::E2bExec;
use super::execution::Execution;
use super::failure::denied;
use super::launch_failure::LaunchFailure;
use super::launch_release::LaunchRelease;
use super::lost_launch::Launcher;
use crate::LeaseSandbox;
use crate::snapshots::ProcessIdentity;

impl E2bExec {
    pub(super) fn user_of(request: &RunCommandRequest) -> String {
        request
            .run_as_user
            .as_ref()
            .map_or_else(|| DEFAULT_USER.to_string(), |user| user.as_str().to_string())
    }

    /// The request's cwd with a relative one joined onto the user's home, which is where envd starts a
    /// process that names no cwd.
    pub(super) fn cwd_of(request: &RunCommandRequest) -> Option<String> {
        let cwd = request.cwd.as_deref()?;
        let user = Self::user_of(request);
        let home = if user == "root" {
            "/root".to_string()
        } else {
            format!("/home/{user}")
        };
        Some(resolve_exec_cwd(&home, Some(cwd)))
    }

    pub(super) async fn prepare_execution(
        &self,
        sandbox: &LeaseSandbox,
        request: &RunCommandRequest,
        execution_id: &ExecutionId,
        release: LaunchRelease,
    ) -> Result<Execution, LaunchFailure> {
        let dir = Execution::directory(execution_id);
        let user = Self::user_of(request);
        let requested = match &request.execution {
            CommandExecution::Detached { deadline, .. } => *deadline,
            CommandExecution::Attached => CommandDeadline::Timeout,
        };
        let deadline = Deadline::requested(requested, request.timeout_seconds).map_err(LaunchFailure::NothingLeft)?;
        let (budget, expiry) = deadline.launch_args().map_err(LaunchFailure::NothingLeft)?;
        let mut args = vec![
            dir.clone(),
            budget,
            expiry,
            WATCHDOG_SCRIPT.into(),
            release.as_str().into(),
        ];
        args.extend(request.command.iter().cloned());
        let launched = self
            .script_output(
                sandbox,
                &user,
                LAUNCH_SCRIPT,
                &args,
                request.env.as_map(),
                Self::cwd_of(request),
            )
            .await;
        let execution = |identity| Execution {
            lease_id: request.lease_id.clone(),
            dir: dir.clone(),
            user: user.clone(),
            identity,
            max_output_bytes: effective_max_output_bytes(request.max_output_bytes, usize::MAX),
            deadline,
        };
        let (failure, launcher) = match launched {
            Ok(output) if output.exit_code != 0 => ("detached bootstrap failed".to_owned(), Launcher::Ended),
            Ok(output) => match ProcessIdentity::parse(&output.stdout) {
                Ok(identity) => return Ok(execution(identity)),
                Err(error) => (
                    format!("detached bootstrap outcome is unknown: {error}"),
                    Launcher::Ended,
                ),
            },
            Err(error) if error.leaves_outcome_unknown() => (error.to_string(), Launcher::Unconfirmed),
            Err(error) => return Err(LaunchFailure::NothingLeft(denied(&error))),
        };
        let message = match self.settle_lost_launch(sandbox, &user, &dir, launcher).await {
            Ok(None) => return Err(LaunchFailure::NothingLeft(LeaseError::Backend { message: failure })),
            Ok(Some(identity)) if release == LaunchRelease::Immediate => {
                self.remember_execution(sandbox, &request.lease_id, execution_id, execution(identity))
                    .await;
                format!("{failure}; the command could not be stopped and is listed as {execution_id}")
            }
            // Nothing releases a deferred command whose launch failed, so its runner gives up without starting it.
            Ok(Some(_)) => failure,
            Err(error) => {
                tracing::warn!(%execution_id, %error, "could not settle a command launch whose reply was lost");
                format!("{failure}; the command may still be running")
            }
        };
        Err(LaunchFailure::Unproven(LeaseError::Backend { message }))
    }
}
