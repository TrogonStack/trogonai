use bollard::models::ExecInspectResponse;

pub(super) enum SignalOutcome {
    Signaled,
    Gone(i32),
    Uncertain(String),
}

pub(super) enum TimeoutCleanup {
    Killed,
    Exited(i32),
    /// The command's future finished before its exec started, so there was
    /// nothing to kill: this is its own result (usually a create or start
    /// error).
    Finished(anyhow::Result<trogon_sandbox_contract::CommandOutput>),
}

/// The exit code of an exec that ended, or `None` while it runs or has not
/// started. An exec that has not started is also not running: Docker then
/// reports no exit code, and Podman reports exit code 0, no pid and an exec it
/// cannot remove yet.
pub(super) fn ended_exit_code(inspect: &ExecInspectResponse) -> Option<i32> {
    if inspect.running != Some(false) {
        return None;
    }
    let had_process = inspect.pid.is_some_and(|pid| pid > 0) || inspect.can_remove == Some(true);
    inspect
        .exit_code
        .filter(|exit_code| *exit_code != 0 || had_process)
        .map(|exit_code| exit_code as i32)
}

#[cfg(test)]
mod tests;
