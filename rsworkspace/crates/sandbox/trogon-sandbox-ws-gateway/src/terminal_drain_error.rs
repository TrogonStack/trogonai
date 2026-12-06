#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TerminalDrainError {
    #[error("terminal output did not finish before the close deadline")]
    TimedOut,
    #[error("terminal output forwarding ended without forwarding an exit frame")]
    ForwarderStopped,
}
