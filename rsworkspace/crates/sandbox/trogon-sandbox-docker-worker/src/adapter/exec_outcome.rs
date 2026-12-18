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
