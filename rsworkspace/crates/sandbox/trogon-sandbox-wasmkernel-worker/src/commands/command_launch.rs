use std::time::Duration;

use trogon_sandbox_contract::{
    CommandDeadline, CommandEnv, CommandExecution, EnvVarName, ExecutionId, RunCommandRequest, StdinMode,
};
use trogon_sandbox_protocol::resolve_exec_cwd;
use trogon_sandbox_wasmkernel_protocol::{Capacities, Command, Env, GuestPath, RequestId, RunRequest, TimeLimit, Who};
use uuid::Uuid;

use crate::admitted_spec::AdmittedSpec;
use crate::commands::CommandError;
use crate::who::who_named;

/// A command request the lease can run, under the id it will be known by.
pub(crate) struct CommandLaunch {
    pub(crate) execution_id: ExecutionId,
    pub(crate) detached: bool,
    command: Command,
    cwd: GuestPath,
    env: Env,
    who: Who,
    time_limit: TimeLimit,
}

impl CommandLaunch {
    pub(crate) fn parse(
        request: &RunCommandRequest,
        spec: &AdmittedSpec,
        capacities: &Capacities,
    ) -> Result<Self, CommandError> {
        if request.require_launch_cancellation.is_required() {
            return Err(CommandError::LaunchCancellation);
        }
        let detached = match &request.execution {
            CommandExecution::Attached => false,
            CommandExecution::Detached {
                stdin: StdinMode::Interactive,
                ..
            } => return Err(CommandError::InteractiveStdin),
            CommandExecution::Detached {
                deadline: CommandDeadline::Lease,
                ..
            } => return Err(CommandError::LeaseDeadline),
            CommandExecution::Detached { process: Some(_), .. } => return Err(CommandError::NamedProcess),
            CommandExecution::Detached { .. } => true,
        };
        let named = match &request.run_as_user {
            Some(name) => Some(who_named(name.as_str()).ok_or(CommandError::User)?),
            None => None,
        };
        let (who, folder) = spec.place(named);
        let execution_id = ExecutionId::new(Uuid::now_v7().to_string());
        Ok(Self {
            command: Command::new(request.command.iter().cloned())?,
            cwd: GuestPath::new(resolve_exec_cwd(folder, request.cwd.as_deref()))?,
            env: env(spec, request, &execution_id)?,
            who,
            time_limit: time_limit(request.timeout_seconds, capacities)?,
            detached,
            execution_id,
        })
    }

    pub(crate) fn time_limit(&self) -> Duration {
        self.time_limit.as_duration()
    }

    pub(crate) fn request(self, id: RequestId) -> RunRequest {
        RunRequest {
            id,
            command: self.command,
            cwd: Some(self.cwd),
            env: self.env,
            who: self.who,
            time_limit_ms: self.time_limit,
            max_output_bytes: None,
        }
    }
}

/// The lease's variables, then the request's, then the one the worker sets.
fn env(spec: &AdmittedSpec, request: &RunCommandRequest, execution_id: &ExecutionId) -> Result<Env, CommandError> {
    let name = |name: &str| EnvVarName::new(name).map_err(|_| CommandError::EnvName);
    let mut vars = spec.env.clone();
    for (key, value) in request.env.iter() {
        vars.insert(name(key)?, value.clone());
    }
    vars.insert(name(CommandEnv::RESERVED_KEY)?, execution_id.as_str().to_owned());
    Ok(Env::new(vars)?)
}

fn time_limit(seconds: u32, capacities: &Capacities) -> Result<TimeLimit, CommandError> {
    let max = capacities.max_time_limit_ms.as_duration();
    let limit = Duration::from_secs(u64::from(seconds));
    if limit.is_zero() || limit > max {
        return Err(CommandError::TimeLimit {
            max_seconds: max.as_secs(),
        });
    }
    Ok(TimeLimit::new(limit)?)
}

#[cfg(test)]
mod tests;
