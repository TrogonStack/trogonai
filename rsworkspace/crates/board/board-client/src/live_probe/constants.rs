/// Subjects a worker answers live-run probes on. Grant subscribe on
/// `trogonai.board.live_run.v1.probe.>` only to workers, and publish on it
/// only to Board, so a reply comes from a process the deployment trusts.
pub const PROBE_SUBJECT_PREFIX: &str = "trogonai.board.live_run.v1.probe";
