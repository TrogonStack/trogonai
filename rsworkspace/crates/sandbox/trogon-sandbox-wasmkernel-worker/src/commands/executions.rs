use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use trogon_sandbox_contract::{CommandOutput, ExecutionId, LeaseError, PollCommandResponse};

use crate::commands::RunningCommand;
use crate::constants::FINISHED_COMMANDS;

/// The detached commands of one lease. Results past [`FINISHED_COMMANDS`] are forgotten, oldest first.
#[derive(Debug, Default)]
pub(crate) struct Executions(Mutex<Entries>);

#[derive(Debug, Default)]
struct Entries {
    by_id: HashMap<ExecutionId, Execution>,
    finished: VecDeque<ExecutionId>,
}

#[derive(Debug)]
enum Execution {
    Running(RunningCommand),
    Finished(Result<CommandOutput, LeaseError>),
}

impl Executions {
    pub(crate) fn start(&self, id: ExecutionId, command: RunningCommand) {
        self.entries().by_id.insert(id, Execution::Running(command));
    }

    pub(crate) fn finish(&self, id: &ExecutionId, result: Result<CommandOutput, LeaseError>) {
        let mut entries = self.entries();
        let was = entries.by_id.insert(id.clone(), Execution::Finished(result));
        entries.finished.push_back(id.clone());
        if entries.finished.len() > FINISHED_COMMANDS
            && let Some(oldest) = entries.finished.pop_front()
        {
            entries.by_id.remove(&oldest);
        }
        drop(entries);
        if let Some(Execution::Running(command)) = was {
            command.ended.cancel();
        }
    }

    pub(crate) fn poll(&self, id: &ExecutionId) -> PollCommandResponse {
        match self.entries().by_id.get(id) {
            None => PollCommandResponse::NotFound,
            Some(Execution::Running(_)) => PollCommandResponse::Running,
            Some(Execution::Finished(Ok(output))) => PollCommandResponse::Completed(output.clone()),
            Some(Execution::Finished(Err(error))) => PollCommandResponse::Denied(error.clone()),
        }
    }

    /// The command when it still runs, `Some(None)` when it has ended, and `None` when nobody started it here.
    pub(crate) fn running(&self, id: &ExecutionId) -> Option<Option<RunningCommand>> {
        self.entries().by_id.get(id).map(|execution| match execution {
            Execution::Running(command) => Some(command.clone()),
            Execution::Finished(_) => None,
        })
    }

    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
