use std::fmt;

/// Why a lease this worker granted can no longer be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseLoss {
    /// The VMM exited while the lease was still held.
    VmExited { status: String },
    /// A previous run of this worker started the VM, and VMs are not handed over.
    WorkerRestarted,
    /// The worker shut down, taking its VMs with it.
    WorkerStopped,
}

impl fmt::Display for LeaseLoss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VmExited { status } => write!(f, "the microVM stopped unexpectedly ({status})"),
            Self::WorkerRestarted => write!(f, "the worker restarted and reclaimed the microVM"),
            Self::WorkerStopped => write!(f, "the worker shut down and stopped the microVM"),
        }
    }
}
