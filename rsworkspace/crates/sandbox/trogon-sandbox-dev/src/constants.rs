use std::time::Duration;

/// How long the worker has to open intake and heartbeat. A docker worker sweeps containers and probes the daemon
/// first, which takes tens of seconds on a slow rootless engine.
pub(crate) const WORKER_READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Every worker's heartbeat subject. The broker routes a lease only to a worker it has heard a heartbeat from, and a
/// worker starts heartbeating after it has opened intake (the point it logs "worker ready"), so the first message
/// here is the signal that a lease made now has somewhere to go.
pub(crate) const WORKER_HEARTBEAT_SUBJECTS: &str = "sandbox.worker.heartbeat.>";
