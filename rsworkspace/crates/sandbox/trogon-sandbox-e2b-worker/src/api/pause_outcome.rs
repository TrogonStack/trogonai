/// The provider completed the pause or confirmed that the same sandbox is still running.
pub(crate) enum PauseOutcome {
    Paused,
    StillRunning,
}
